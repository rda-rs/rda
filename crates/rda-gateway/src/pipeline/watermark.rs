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
//!
//! When more events are outstanding than the ring has slots, the ring moves
//! past the oldest unfinished ones so it can keep issuing tokens. Those
//! events are not forgotten: they are kept in a side set until their tokens
//! are dropped, and the watermark stays below the oldest of them, so a
//! session resumed from it still gets them replayed. The set holds one
//! number per event that is still in memory somewhere, so it is bounded by
//! the same byte budget that bounds the events.

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
#[cfg(not(all(test, rda_loom)))]
use std::sync::{Arc, Mutex, atomic::AtomicU64};
use std::time::Duration;

#[cfg(all(test, rda_loom))]
use loom::sync::{Arc, Mutex, atomic::AtomicU64};

use rda_base::time::Mono;
use rda_model::gateway::SessionHash;

/// How many events may be outstanding before the ring moves past the
/// oldest; events beyond that are tracked one by one (see the module docs).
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

/// Where a token's completion goes: a shard's ring of slots, or the
/// acknowledgement of one event from an external source.
enum Ring {
    Slots {
        slots: Box<[AtomicU64]>,
        /// The highest encoded `(epoch, seq)` the ring moved past while it
        /// was unfinished; 0 while it never did. A token at or below it
        /// reports its completion in `late` as well.
        horizon: AtomicU64,
        /// Encoded completions of tokens the ring moved past, collected by
        /// [`Watermark::advance`].
        late: Mutex<Vec<u64>>,
        /// The last sequence number issued, encoded; for [`Progress`].
        issued: AtomicU64,
    },
    External {
        epoch: u64,
        seq: u64,
        /// The position that orders the event among its guild's events,
        /// if the source knows one (see [`SeqToken::ordered_at`]).
        order: Option<(u64, u64)>,
        /// Runs once when the token is dropped; taken out when the token
        /// was left unfinished.
        complete: Mutex<Option<Completion>>,
    },
}

type Completion = Box<dyn FnOnce() + Send>;

impl Ring {
    fn slot(&self, seq: u64) -> Option<&AtomicU64> {
        match self {
            // The slot count is a power of two.
            Self::Slots { slots, .. } => Some(&slots[(seq as usize) & (slots.len() - 1)]),
            Self::External { .. } => None,
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Slots { slots, .. } => slots.len(),
            Self::External { .. } => 0,
        }
    }
}

impl std::fmt::Debug for Ring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ring({})", self.len())
    }
}

/// Completes one sequence number when dropped.
///
/// A shard issues its tokens from its [`Watermark`]. An external
/// event source (the `source` module, feature `unstable-event-source`)
/// issues its own with
/// [`external`](Self::external): dropping one of those runs the source's
/// acknowledgement (for a broker: acknowledging the message), so the same
/// rule holds for both. The event is done when its token is dropped, and
/// never before.
#[must_use = "dropping a SeqToken marks its event as processed"]
pub struct SeqToken {
    ring: Arc<Ring>,
    /// The encoded `(epoch, seq)` of a ring token, or 1 for an external
    /// one; 0 (sequence numbers start at 1) once the token was left
    /// unfinished.
    value: u64,
    /// The gateway session the event belongs to, if it is known.
    session: Option<SessionHash>,
    /// Whether the event may have been handled before.
    replay: bool,
}

/// The key session IDs are hashed with: it only separates these hashes from
/// other uses of the function. Changing it would change every key bots
/// stored.
const SESSION_HASH_KEY: &[u8] = b"rda gateway session hash v1";

/// The hash that names the gateway session `session_id` in deduplication
/// keys.
pub(crate) fn session_hash(session_id: &str) -> SessionHash {
    let tag = rda_rt::crypto::hmac_sha256(SESSION_HASH_KEY, session_id.as_bytes());
    let mut first = [0; 8];
    first.copy_from_slice(&tag[..8]);
    SessionHash::new(u64::from_be_bytes(first))
}

impl SeqToken {
    /// A token for an event from an external source: dropping it runs
    /// `complete` exactly once, wherever and whenever that happens (the
    /// handlers finished, the event was filtered, dropped or abandoned, a
    /// task panicked), unless the token was
    /// [left unfinished](Self::leave_unfinished).
    ///
    /// `epoch` and `seq` are the event's position in the session of the
    /// shard that received it; they are reported by [`epoch`](Self::epoch)
    /// and [`seq`](Self::seq) but, unlike a shard's own tokens, not used to
    /// recognize repeated events in the cache (see
    /// [`is_watermarked`](Self::is_watermarked)) unless the source gives an
    /// order of its own with [`ordered_at`](Self::ordered_at). `complete` runs on the
    /// thread that drops the token, so keep it short and non-blocking: send
    /// a message, do not wait for one.
    pub fn external(epoch: u64, seq: u64, complete: impl FnOnce() + Send + 'static) -> Self {
        Self {
            ring: Arc::new(Ring::External {
                epoch,
                seq,
                order: None,
                complete: Mutex::new(Some(Box::new(complete))),
            }),
            value: 1,
            session: None,
            replay: false,
        }
    }

    /// Names the session an [external](Self::external) token's event
    /// belongs to and says whether the source handed it out before.
    #[cfg(feature = "unstable-event-source")]
    pub(crate) fn delivered(mut self, session: SessionHash, again: bool) -> Self {
        self.session = Some(session);
        self.replay = again;
        self
    }

    /// The gateway session the event belongs to; `None` only for a token
    /// issued outside a session.
    ///
    /// With the shard and [`seq`](Self::seq) it makes the event's
    /// [`DedupKey`](rda_model::gateway::DedupKey).
    pub fn session(&self) -> Option<SessionHash> {
        self.session
    }

    /// Whether the event may have been handled before: it had been received
    /// by the process that saved the session this shard resumed after a
    /// restart, or, for an event from a broker, it was handed to a worker
    /// before.
    ///
    /// `true` does not mean that a handler finished it: the events that
    /// were still running or waiting at the shutdown are the reason for the
    /// replay, and Discord repeats everything after the oldest of them. A
    /// resume within one process repeats nothing, since the shard drops
    /// numbers it already has.
    pub fn is_replay(&self) -> bool {
        self.replay
    }

    /// Gives an [external](Self::external) token the position that orders
    /// its event among the other events of the same guild, `(major,
    /// minor)`, compared major first. The cache then applies the event only
    /// if its guild has not applied one at that position or later
    /// ([`cache_position`](Self::cache_position)).
    ///
    /// A source may set it only when the position grows with every event
    /// of a guild, across every process that ever published or consumed
    /// them, and when the publisher's cache snapshots record the same
    /// positions. A broker's stream entry ID (milliseconds, counter) is
    /// such a position: Redis makes it grow within a stream, and a guild's
    /// events all go to one stream. Does nothing on a shard's own token,
    /// whose position orders it already.
    #[must_use = "the token is returned with its position"]
    pub fn ordered_at(mut self, major: u64, minor: u64) -> Self {
        if let Some(Ring::External { order, .. }) = Arc::get_mut(&mut self.ring) {
            *order = Some((major, minor));
        }
        self
    }

    /// The position that orders the event among its guild's events for
    /// the cache, as `(major, minor)`: `(epoch, seq)` for a shard's own
    /// token, the position given with [`ordered_at`](Self::ordered_at) for
    /// an external one, and `None` for an external token without one (the
    /// cache then applies the event without checking for a repeat).
    pub fn cache_position(&self) -> Option<(u64, u64)> {
        match &*self.ring {
            Ring::Slots { .. } => Some((self.epoch(), self.seq())),
            Ring::External { order, .. } => *order,
        }
    }

    /// The sequence number this token completes.
    pub fn seq(&self) -> u64 {
        match &*self.ring {
            Ring::Slots { .. } => self.value & SEQ_MASK,
            Ring::External { seq, .. } => *seq,
        }
    }

    /// The session epoch the sequence number belongs to (see
    /// [`Watermark::epoch`]).
    pub fn epoch(&self) -> u64 {
        match &*self.ring {
            Ring::Slots { .. } => self.value >> SEQ_BITS,
            Ring::External { epoch, .. } => *epoch,
        }
    }

    /// Whether the token comes from a shard's [`Watermark`] in this
    /// process, so that its `(epoch, seq)` orders it against every other
    /// event of the shard that this process saw. Tokens of an
    /// [external](Self::external) source are not: their sessions were
    /// counted by another process, which may have restarted, so the cache
    /// does not use their position to drop repeats.
    pub fn is_watermarked(&self) -> bool {
        matches!(*self.ring, Ring::Slots { .. })
    }

    /// Drops the token *without* completing its sequence number: the event
    /// stays unfinished, the watermark stops before it, and a session
    /// resumed from the watermark (after a restart) gets it replayed. An
    /// external token does not run its completion, so the source delivers
    /// the event again.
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
        match &*self.ring {
            Ring::Slots { horizon, late, .. } => {
                if let Some(slot) = self.ring.slot(self.value & SEQ_MASK) {
                    // Together with `Watermark::pass`: either that sees this
                    // completion in the slot, or this token sees the raised
                    // horizon and reports in `late`.
                    slot.fetch_max(self.value, Ordering::SeqCst);
                }
                if self.value <= horizon.load(Ordering::SeqCst) {
                    late.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(self.value);
                }
            }
            Ring::External { complete, .. } => {
                let complete = complete
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(complete) = complete {
                    complete();
                }
            }
        }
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

/// Which events of a shard are done, seen from outside its task.
#[derive(Clone, Debug)]
pub(crate) struct Progress(Arc<Ring>);

impl Progress {
    /// Whether event `seq` of the current session is done; `None` while the
    /// shard has not received it. Only right for the last few thousand
    /// events, whose slots nothing has reused.
    pub(crate) fn is_done(&self, seq: u64) -> Option<bool> {
        let Ring::Slots { issued, .. } = &*self.0 else {
            return None;
        };
        let issued = issued.load(Ordering::SeqCst);
        if seq > issued & SEQ_MASK {
            return None;
        }
        let slot = self.0.slot(seq)?;
        Some(slot.load(Ordering::SeqCst) == encode(issued >> SEQ_BITS, seq))
    }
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
    /// Events of the current epoch the ring moved past while they were
    /// unfinished; the watermark stays below the oldest.
    stuck: BTreeSet<u64>,
    /// The current session, for the tokens.
    session: Option<SessionHash>,
    /// Events up to this sequence number were received by the process that
    /// saved the session; 0 for a session of this process.
    replayed_until: u64,
}

impl Watermark {
    /// A watermark with `slots` ring slots (rounded up to a power of two,
    /// at least 64).
    pub fn new(slots: usize) -> Self {
        Self::with_ring(slots.max(64).next_power_of_two())
    }

    /// A watermark with a ring of `slots`, a power of two.
    fn with_ring(slots: usize) -> Self {
        Self {
            ring: Arc::new(Ring::Slots {
                slots: (0..slots).map(|_| AtomicU64::new(0)).collect(),
                horizon: AtomicU64::new(0),
                late: Mutex::new(Vec::new()),
                issued: AtomicU64::new(0),
            }),
            epoch: 0,
            done: 0,
            issued: 0,
            gaps: std::collections::VecDeque::new(),
            abandoned: 0,
            stuck: BTreeSet::new(),
            session: None,
            replayed_until: 0,
        }
    }

    /// Starts a new session (after READY): sequence numbers restart, and
    /// tokens of the old session no longer count.
    pub fn new_session(&mut self) {
        self.epoch += 1;
        self.done = 0;
        self.issued = 0;
        self.gaps.clear();
        self.stuck.clear();
        self.session = None;
        self.replayed_until = 0;
    }

    /// Names the current session for the tokens issued from now on, whose
    /// events up to `received` an earlier process received already (0 for a
    /// session that started here). Call it after
    /// [`new_session`](Self::new_session) or [`resume_at`](Self::resume_at),
    /// which forget both.
    pub(crate) fn name_session(&mut self, session_id: &str, received: u64) {
        self.session = Some(session_hash(session_id));
        self.replayed_until = received;
    }

    /// The last sequence number of the current session that an earlier
    /// process received, 0 for a session that started here.
    pub(crate) fn received_before(&self) -> u64 {
        self.replayed_until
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
        self.stuck.clear();
        self.session = None;
        self.replayed_until = 0;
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
    ///
    /// It never passes an event that is still unfinished, not even one the
    /// ring had to move past because too many events were outstanding.
    pub fn watermark(&self) -> u64 {
        match self.stuck.first() {
            Some(&oldest) => self.done.min(oldest - 1),
            None => self.done,
        }
    }

    /// How many sequence numbers the ring moved past before they were
    /// done, because more events were outstanding than it has slots. Their
    /// events are still tracked: the watermark waits for them.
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
        // Keep the ring from wrapping onto an unfinished event: move past
        // the oldest outstanding numbers, keeping the events among them in
        // `stuck` until their tokens report in `late`.
        let capacity = self.ring.len() as u64;
        while seq - self.done > capacity {
            let next = self.done + 1;
            let gap = self
                .gaps
                .front()
                .copied()
                .filter(|gap| gap.first <= next && next <= gap.last);
            if let Some(gap) = gap {
                // A gap has no events: step over it at once, not one number
                // at a time, so a sequence number that jumps far ahead
                // costs no more than a small one.
                let to = gap.last.min(seq - capacity);
                self.abandoned += to - self.done;
                self.done = to;
            } else {
                if !self.pass(next) {
                    self.stuck.insert(next);
                }
                self.done = next;
                self.abandoned += 1;
            }
            while self.gaps.front().is_some_and(|gap| gap.last <= self.done) {
                self.gaps.pop_front();
            }
            self.advance(now);
        }
        if let Ring::Slots { issued, .. } = &*self.ring {
            issued.store(encode(self.epoch, seq), Ordering::SeqCst);
        }
        Some(SeqToken {
            ring: Arc::clone(&self.ring),
            value: encode(self.epoch, seq),
            session: self.session,
            replay: seq <= self.replayed_until,
        })
    }

    /// A view of which events are done, for code outside the shard task.
    pub(crate) fn progress(&self) -> Progress {
        Progress(Arc::clone(&self.ring))
    }

    /// Moves the watermark over completed numbers and expired gaps; returns
    /// the new [watermark](Self::watermark).
    pub fn advance(&mut self, now: Mono) -> u64 {
        self.collect_late();
        while self.done < self.issued {
            let next = self.done + 1;
            if let Some(gap) = self.gaps.front().copied()
                && gap.first <= next
            {
                // A gap is done once it is old, or once the event after it is.
                if now.saturating_duration_since(gap.noticed) >= GAP_TIMEOUT
                    || self.is_complete(gap.last + 1)
                {
                    self.done = self.done.max(gap.last);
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
        self.watermark()
    }

    /// Takes the late completions of events the ring moved past out of
    /// `stuck`.
    fn collect_late(&mut self) {
        let Ring::Slots { horizon, late, .. } = &*self.ring else {
            return;
        };
        // Nothing reports late before the ring first moved past an event.
        if horizon.load(Ordering::Relaxed) == 0 {
            return;
        }
        let late = std::mem::take(
            &mut *late
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for value in late {
            if value >> SEQ_BITS == self.epoch {
                self.stuck.remove(&(value & SEQ_MASK));
            }
        }
    }

    /// Raises the horizon over the event `seq`, so its token reports late,
    /// and returns whether the event is done already.
    fn pass(&self, seq: u64) -> bool {
        let value = encode(self.epoch, seq);
        if let Ring::Slots { horizon, .. } = &*self.ring {
            horizon.fetch_max(value, Ordering::SeqCst);
        }
        // A read that also writes (nothing new) takes its turn with the one
        // of the token: whichever comes second sees what the first one's
        // thread did before, so a completion is never missed by both.
        self.ring
            .slot(seq)
            .is_some_and(|slot| slot.fetch_max(0, Ordering::SeqCst) == value)
    }

    fn is_complete(&self, seq: u64) -> bool {
        seq <= self.issued
            && self
                .ring
                .slot(seq)
                .is_some_and(|slot| slot.load(Ordering::SeqCst) == encode(self.epoch, seq))
    }
}

#[cfg(all(test, not(rda_loom)))]
mod tests {
    use super::*;

    fn at(ms: u64) -> Mono {
        Mono::from_nanos(ms * 1_000_000)
    }

    #[test]
    fn a_far_jump_in_the_sequence_is_stepped_over_at_once() {
        let mut watermark = Watermark::new(64);
        let one = watermark.issue(1, at(0)).unwrap();
        // One iteration per skipped number would take minutes here.
        let far = watermark.issue(100_000_000_000, at(0)).unwrap();
        assert_eq!(watermark.issued(), 100_000_000_000);
        assert_eq!(watermark.watermark(), 0, "event 1 is still unfinished");
        drop(one);
        drop(far);
        assert_eq!(watermark.advance(at(1)), 100_000_000_000);
    }

    #[test]
    fn a_resumed_session_marks_what_was_received_before_as_a_replay() {
        let mut watermark = Watermark::new(64);
        let before = {
            watermark.new_session();
            watermark.name_session("abc", 0);
            watermark.issue(1, at(0)).unwrap()
        };
        assert!(!before.is_replay());

        // Another process resumes the session after 3 and had received 5.
        let mut watermark = Watermark::new(64);
        watermark.resume_at(1, 3);
        watermark.name_session("abc", 5);
        let tokens: Vec<_> = (4..=6)
            .map(|seq| watermark.issue(seq, at(0)).unwrap())
            .collect();
        let replays: Vec<_> = tokens.iter().map(SeqToken::is_replay).collect();
        assert_eq!(replays, [true, true, false]);
        assert!(
            tokens
                .iter()
                .all(|token| token.session() == before.session())
        );

        // A new session starts over at 1, which is no replay.
        watermark.new_session();
        watermark.name_session("def", 0);
        let new = watermark.issue(1, at(0)).unwrap();
        assert!(!new.is_replay());
        assert_ne!(new.session(), before.session());
        assert!(new.session().is_some());
    }

    #[test]
    fn the_session_hash_is_fixed() {
        // Bots store keys made from it: it must be the same in every
        // version.
        assert_eq!(session_hash("abc").to_string(), "2e58da803e610d8e");
    }

    #[test]
    fn the_progress_tells_which_events_are_done() {
        let mut watermark = Watermark::new(64);
        let progress = watermark.progress();
        assert_eq!(progress.is_done(1), None);
        let one = watermark.issue(1, at(0));
        assert_eq!(progress.is_done(1), Some(false));
        drop(one);
        assert_eq!(progress.is_done(1), Some(true));
        watermark.new_session();
        let one = watermark.issue(1, at(0));
        assert_eq!(progress.is_done(1), Some(false), "the new session's");
        drop(one);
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
        assert_eq!(watermark.advance(at(0)), 1, "2 is still running");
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

    #[test]
    fn more_outstanding_events_than_slots_never_pass_the_oldest_unfinished() {
        let mut watermark = Watermark::new(64);
        let first = watermark.issue(1, at(0)).unwrap();
        let mut held = Vec::new();
        for seq in 2..=300 {
            let token = watermark.issue(seq, at(0)).unwrap();
            if seq == 150 {
                held.push(token);
            } else {
                drop(token);
            }
        }
        assert!(watermark.abandoned() > 0, "the ring moved past 1 and 150");
        assert_eq!(watermark.advance(at(10_000)), 0, "1 is unfinished");
        drop(first);
        assert_eq!(watermark.advance(at(10_000)), 149, "150 is unfinished");
        held.pop().unwrap().leave_unfinished();
        assert_eq!(
            watermark.advance(at(10_000)),
            149,
            "an event left unfinished is replayed after a resume"
        );
        watermark.new_session();
        drop(watermark.issue(1, at(0)));
        assert_eq!(watermark.advance(at(0)), 1, "a new session starts clean");
    }

    #[test]
    fn a_gap_the_ring_moved_past_does_not_move_the_watermark_back() {
        let mut watermark = Watermark::new(64);
        drop(watermark.issue(1, at(0)));
        let stuck = watermark.issue(2, at(0)).unwrap();
        // 3 and 4 never arrive.
        for seq in 5..=80 {
            drop(watermark.issue(seq, at(0)));
        }
        assert_eq!(watermark.advance(at(10_000)), 1);
        drop(stuck);
        assert_eq!(watermark.advance(at(10_000)), 80);
    }

    #[test]
    fn external_tokens_complete_once_unless_left_unfinished() {
        let done = Arc::new(AtomicU64::new(0));
        let token = |seq| {
            let done = Arc::clone(&done);
            SeqToken::external(7, seq, move || {
                done.fetch_add(seq, Ordering::Relaxed);
            })
        };
        let first = token(1);
        assert_eq!((first.epoch(), first.seq()), (7, 1));
        assert!(!first.is_watermarked());
        assert_eq!(first.cache_position(), None);
        let first = first.ordered_at(1_700_000_000_000, 3);
        assert_eq!(first.cache_position(), Some((1_700_000_000_000, 3)));
        assert_eq!((first.epoch(), first.seq()), (7, 1), "reported as before");
        drop(first);
        token(10).leave_unfinished();
        assert_eq!(done.load(Ordering::Relaxed), 1);
        let mut watermark = Watermark::new(64);
        let own = watermark.issue(1, at(0)).unwrap();
        assert!(own.is_watermarked());
        let epoch = own.epoch();
        assert_eq!(own.cache_position(), Some((epoch, 1)));
        assert_eq!(own.ordered_at(9, 9).cache_position(), Some((epoch, 1)));
    }
}

/// Tries every order in which the threads can run.
#[cfg(all(test, rda_loom))]
mod loom_tests {
    use loom::sync::atomic::AtomicBool;
    use loom::thread;

    use super::*;

    const NOW: Mono = Mono::ZERO;

    /// Drops `token` on another thread, which says so first.
    fn finish(token: SeqToken) -> (Arc<AtomicBool>, thread::JoinHandle<()>) {
        let finishing = Arc::new(AtomicBool::new(false));
        let said = Arc::clone(&finishing);
        let thread = thread::spawn(move || {
            said.store(true, Ordering::SeqCst);
            drop(token);
        });
        (finishing, thread)
    }

    #[test]
    fn an_event_finished_while_the_ring_moves_past_it_is_neither_lost_nor_early() {
        loom::model(|| {
            let mut watermark = Watermark::with_ring(2);
            let first = watermark.issue(1, NOW).unwrap();
            let second = watermark.issue(2, NOW).unwrap();
            let (finishing, thread) = finish(first);
            // More events than slots: the ring moves past the first one.
            let third = watermark.issue(3, NOW).unwrap();
            if watermark.advance(NOW) >= 1 {
                assert!(finishing.load(Ordering::SeqCst), "passed unfinished work");
            }
            thread.join().unwrap();
            assert_eq!(watermark.advance(NOW), 1);
            drop((second, third));
            assert_eq!(watermark.advance(NOW), 3);
        });
    }

    #[test]
    fn events_finished_out_of_order_are_all_counted() {
        loom::model(|| {
            let mut watermark = Watermark::with_ring(4);
            let first = watermark.issue(1, NOW).unwrap();
            let second = watermark.issue(2, NOW).unwrap();
            let (finishing, one) = finish(first);
            let (_, two) = finish(second);
            if watermark.advance(NOW) >= 1 {
                assert!(finishing.load(Ordering::SeqCst), "passed unfinished work");
            }
            one.join().unwrap();
            two.join().unwrap();
            assert_eq!(watermark.advance(NOW), 2);
        });
    }

    #[test]
    fn an_event_of_an_old_session_does_not_finish_a_new_one() {
        loom::model(|| {
            let mut watermark = Watermark::with_ring(2);
            let old = watermark.issue(1, NOW).unwrap();
            watermark.new_session();
            let new = watermark.issue(1, NOW).unwrap();
            let (_, thread) = finish(old);
            assert_eq!(watermark.advance(NOW), 0);
            thread.join().unwrap();
            assert_eq!(watermark.advance(NOW), 0);
            drop(new);
            assert_eq!(watermark.advance(NOW), 1);
        });
    }
}
