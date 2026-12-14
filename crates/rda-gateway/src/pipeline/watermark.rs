//! The watermark: up to which sequence number every event of a shard's
//! session has been processed.
//!
//! Each dispatch gets a [`SeqToken`]. Dropping the token, wherever and
//! whenever that happens (the handler finished, the event was filtered,
//! dropped or abandoned, the task panicked), completes its sequence number
//! exactly once. The shard's [`Watermark`] advances lazily over completed
//! numbers: the watermark `W` means every sequence number up to `W` is done.
//! It is what a restart may resume from, and `last_seq − W` is how far
//! processing lags behind the socket.
//!
//! Completions go into a fixed ring of slots with one atomic operation and
//! no lock or message. Each slot stores the highest `(epoch, seq)` completed
//! in it, so a late token from an older session (sequence numbers restart at
//! 1 after a new IDENTIFY) or from an abandoned event can never mark a newer
//! event done.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rda_base::time::Mono;

/// How many events may be outstanding before the oldest is abandoned.
pub const DEFAULT_RING_SLOTS: usize = 4096;

/// Missing sequence numbers count as done after this long.
const GAP_TIMEOUT: Duration = Duration::from_secs(2);

/// Bits of a slot value holding the sequence number; the rest hold the
/// session epoch.
const SEQ_BITS: u32 = 40;
const SEQ_MASK: u64 = (1 << SEQ_BITS) - 1;

fn encode(epoch: u64, seq: u64) -> u64 {
    (epoch << SEQ_BITS) | (seq & SEQ_MASK)
}

#[derive(Debug)]
struct Ring {
    slots: Box<[AtomicU64]>,
}

impl Ring {
    fn slot(&self, seq: u64) -> &AtomicU64 {
        // The slot count is a power of two.
        &self.slots[(seq as usize) & (self.slots.len() - 1)]
    }
}

/// Completes one sequence number when dropped.
#[must_use = "dropping a SeqToken marks its event as processed"]
pub struct SeqToken {
    ring: Arc<Ring>,
    /// The encoded `(epoch, seq)`; 0 (sequence numbers start at 1) once
    /// the token was left unfinished.
    value: u64,
}

impl SeqToken {
    /// The sequence number this token completes.
    pub fn seq(&self) -> u64 {
        self.value & SEQ_MASK
    }

    /// The session epoch the sequence number belongs to (see
    /// [`Watermark::epoch`]).
    pub fn epoch(&self) -> u64 {
        self.value >> SEQ_BITS
    }

    /// Drops the token *without* completing its sequence number: the event
    /// stays unfinished, the watermark stops before it, and a session
    /// resumed from the watermark (after a restart) gets it replayed.
    ///
    /// For events a shutdown drops before they were handled. Every other
    /// way of dropping the token, including abandoning an event on
    /// overload, completes it.
    pub fn leave_unfinished(mut self) {
        self.value = 0;
    }
}

impl Drop for SeqToken {
    fn drop(&mut self) {
        if self.value == 0 {
            return;
        }
        self.ring
            .slot(self.value & SEQ_MASK)
            .fetch_max(self.value, Ordering::Release);
    }
}

impl std::fmt::Debug for SeqToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SeqToken({})", self.seq())
    }
}

/// A run of sequence numbers that never arrived.
#[derive(Clone, Copy, Debug)]
struct Gap {
    first: u64,
    last: u64,
    noticed: Mono,
}

/// The watermark of one shard; owned by the task that issues tokens.
#[derive(Debug)]
pub struct Watermark {
    ring: Arc<Ring>,
    epoch: u64,
    /// Every sequence number up to this one is done.
    done: u64,
    /// The highest sequence number issued.
    issued: u64,
    gaps: std::collections::VecDeque<Gap>,
    abandoned: u64,
}

impl Watermark {
    /// A watermark with `slots` ring slots (rounded up to a power of two,
    /// at least 64).
    pub fn new(slots: usize) -> Self {
        let slots = slots.max(64).next_power_of_two();
        Self {
            ring: Arc::new(Ring {
                slots: (0..slots).map(|_| AtomicU64::new(0)).collect(),
            }),
            epoch: 0,
            done: 0,
            issued: 0,
            gaps: std::collections::VecDeque::new(),
            abandoned: 0,
        }
    }

    /// Starts a new session (after READY): sequence numbers restart, and
    /// tokens of the old session no longer count.
    pub fn new_session(&mut self) {
        self.epoch += 1;
        self.done = 0;
        self.issued = 0;
        self.gaps.clear();
    }

    /// Continues a session from an earlier process: the session epoch
    /// becomes `epoch` and every sequence number up to `seq` counts as done,
    /// so the events Discord replays after `seq` are issued as usual.
    ///
    /// Call it before issuing any token. Restoring the epoch keeps event
    /// positions comparable with the ones the earlier process recorded (for
    /// example in a cache snapshot), so a replayed event the snapshot
    /// already contains is recognized as a repeat.
    pub fn resume_at(&mut self, epoch: u64, seq: u64) {
        self.epoch = epoch;
        self.done = seq.min(SEQ_MASK);
        self.issued = self.done;
        self.gaps.clear();
    }

    /// The highest sequence number issued in the current session.
    pub fn issued(&self) -> u64 {
        self.issued
    }

    /// The current session epoch.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Every sequence number up to this one is done.
    pub fn watermark(&self) -> u64 {
        self.done
    }

    /// How many events were abandoned because the ring was full.
    pub fn abandoned(&self) -> u64 {
        self.abandoned
    }

    /// Issues the token for dispatch `seq`, received at `now`. Sequence
    /// numbers must be issued in increasing order (the session drops
    /// duplicates before this); skipped numbers become a gap. Returns `None`
    /// for a number that is not higher than the last one issued.
    pub fn issue(&mut self, seq: u64, now: Mono) -> Option<SeqToken> {
        if seq <= self.issued || seq > SEQ_MASK {
            return None;
        }
        if seq > self.issued + 1 {
            self.gaps.push_back(Gap {
                first: self.issued + 1,
                last: seq - 1,
                noticed: now,
            });
        }
        self.issued = seq;
        self.advance(now);
        // Keep the ring from wrapping onto an unfinished event: abandon the
        // oldest outstanding numbers (their late tokens are ignored).
        let capacity = self.ring.slots.len() as u64;
        while seq - self.done > capacity {
            self.done += 1;
            self.abandoned += 1;
            self.advance(now);
        }
        Some(SeqToken {
            ring: Arc::clone(&self.ring),
            value: encode(self.epoch, seq),
        })
    }

    /// Moves the watermark over completed numbers and expired gaps; returns
    /// the new watermark.
    pub fn advance(&mut self, now: Mono) -> u64 {
        while self.done < self.issued {
            let next = self.done + 1;
            if let Some(gap) = self.gaps.front().copied()
                && gap.first <= next
            {
                // A gap is done once it is old, or once the event after it is.
                if now.saturating_duration_since(gap.noticed) >= GAP_TIMEOUT
                    || self.is_complete(gap.last + 1)
                {
                    self.done = gap.last;
                    self.gaps.pop_front();
                    continue;
                }
                break;
            }
            if !self.is_complete(next) {
                break;
            }
            self.done = next;
        }
        self.done
    }

    fn is_complete(&self, seq: u64) -> bool {
        seq <= self.issued && self.ring.slot(seq).load(Ordering::Acquire) == encode(self.epoch, seq)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Mono {
        Mono::from_nanos(ms * 1_000_000)
    }

    #[test]
    fn the_watermark_waits_for_the_oldest_unfinished_event() {
        let mut watermark = Watermark::new(64);
        let tokens: Vec<_> = (1..=4)
            .map(|seq| watermark.issue(seq, at(0)).unwrap())
            .collect();
        let mut tokens = tokens.into_iter();
        let (one, two, three, four) = (tokens.next(), tokens.next(), tokens.next(), tokens.next());
        drop(three);
        assert_eq!(watermark.advance(at(1)), 0);
        drop(one);
        assert_eq!(watermark.advance(at(1)), 1);
        drop(two);
        assert_eq!(watermark.advance(at(1)), 3);
        drop(four);
        assert_eq!(watermark.advance(at(1)), 4);
        assert!(
            watermark.issue(4, at(1)).is_none(),
            "duplicates get no token"
        );
    }

    #[test]
    fn an_event_left_unfinished_holds_the_watermark() {
        let mut watermark = Watermark::new(64);
        let one = watermark.issue(1, at(0)).unwrap();
        let two = watermark.issue(2, at(0)).unwrap();
        one.leave_unfinished();
        drop(two);
        assert_eq!(
            watermark.advance(at(10_000)),
            0,
            "1 is replayed after a resume"
        );
    }

    #[test]
    fn a_resumed_session_continues_after_its_watermark() {
        let mut watermark = Watermark::new(64);
        watermark.resume_at(3, 40);
        assert_eq!((watermark.epoch(), watermark.watermark()), (3, 40));
        assert!(watermark.issue(40, at(0)).is_none(), "already done");
        let next = watermark.issue(41, at(0)).unwrap();
        assert_eq!((next.epoch(), next.seq()), (3, 41));
        drop(next);
        assert_eq!(watermark.advance(at(0)), 41, "no gap before 41");
    }

    #[test]
    fn gaps_complete_after_the_next_event_or_a_timeout() {
        let mut watermark = Watermark::new(64);
        drop(watermark.issue(1, at(0)));
        let five = watermark.issue(5, at(0)).unwrap();
        assert_eq!(watermark.advance(at(0)), 1);
        drop(five);
        assert_eq!(watermark.advance(at(0)), 5, "2-4 never came and 5 is done");

        let seven = watermark.issue(7, at(0)).unwrap();
        assert_eq!(watermark.advance(at(1999)), 5);
        assert_eq!(
            watermark.advance(at(2000)),
            6,
            "the gap timed out; 7 is still running"
        );
        drop(seven);
    }

    #[test]
    fn old_sessions_and_abandoned_events_cannot_complete_new_ones() {
        let mut watermark = Watermark::new(64);
        let stale = watermark.issue(1, at(0)).unwrap();
        watermark.new_session();
        let fresh = watermark.issue(1, at(0)).unwrap();
        assert_eq!((stale.epoch(), fresh.epoch()), (0, 1));
        assert_eq!((stale.seq(), fresh.seq()), (1, 1));
        drop(stale);
        assert_eq!(
            watermark.advance(at(0)),
            0,
            "the old session's seq 1 is not this one"
        );
        drop(fresh);
        assert_eq!(watermark.advance(at(0)), 1);

        // A stuck event is abandoned when the ring would wrap onto it.
        let stuck = watermark.issue(2, at(0)).unwrap();
        for seq in 3..=66 {
            drop(watermark.issue(seq, at(0)));
        }
        assert_eq!(watermark.abandoned(), 1);
        assert_eq!(watermark.advance(at(0)), 66);
        let newest = watermark.issue(67, at(0)).unwrap();
        drop(stuck);
        assert_eq!(
            watermark.advance(at(0)),
            66,
            "the late token of seq 2 does not complete 66 or 67"
        );
        drop(newest);
        assert_eq!(watermark.advance(at(0)), 67);
    }
}
