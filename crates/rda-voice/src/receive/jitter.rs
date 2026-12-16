//! The jitter buffer of one received stream.
//!
//! UDP delivers packets late, twice or out of order. The buffer holds up
//! to [`DEPTH`] packets (60 ms) and releases them in sequence order, so a
//! packet overtaken by its successor still plays in place. A missing
//! packet whose successors have arrived is released as a gap, which the
//! decoder fills with loss concealment; a long gap is a break in the
//! stream (the sender paused) and is not concealed. Packets older than
//! the last one released are dropped, unless [`RESYNC_AFTER`] of them come
//! in a row: then the sender started counting anew (a client restart on
//! the same SSRC) and the buffer starts over from its packets.
//!
//! When the sender stops (no packet for a while), [`JitterBuffer::flush`]
//! releases what is left.

use std::collections::VecDeque;

/// Packets held back to reorder: 60 ms of 20 ms frames.
pub(crate) const DEPTH: usize = 3;
/// The longest run of missing packets that is concealed; longer gaps are
/// breaks.
pub(crate) const MAX_CONCEALED: u16 = 5;
/// Packets in a row older than the last one released after which the
/// buffer follows the sender's new sequence numbers (200 ms of audio).
pub(crate) const RESYNC_AFTER: u32 = 10;

/// A packet waiting in the buffer.
#[derive(Debug)]
struct Waiting {
    sequence: u16,
    timestamp: u32,
    opus: Vec<u8>,
}

/// What the buffer releases, in playing order.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Released {
    /// A received frame.
    Frame {
        sequence: u16,
        timestamp: u32,
        opus: Vec<u8>,
    },
    /// A lost frame, to be concealed.
    Lost { sequence: u16, timestamp: u32 },
}

/// How far `sequence` is after `base`, or `None` when it is before it
/// (sequence numbers wrap; half the range counts as "after").
fn distance(base: u16, sequence: u16) -> Option<u16> {
    let distance = sequence.wrapping_sub(base);
    (distance < 0x8000).then_some(distance)
}

/// The reorder buffer of one SSRC.
#[derive(Debug, Default)]
pub(crate) struct JitterBuffer {
    /// Sorted by sequence, oldest first.
    waiting: VecDeque<Waiting>,
    /// The sequence number expected next, once something was released.
    next: Option<u16>,
    /// The timestamp of the last frame released, for lost frames.
    last_timestamp: u32,
    /// Packets dropped because they came too late or twice.
    pub(crate) dropped: u64,
    /// Packets in a row older than `next`.
    too_old: u32,
}

impl JitterBuffer {
    /// Adds a packet and releases what is due into `out`.
    pub(crate) fn push(
        &mut self,
        sequence: u16,
        timestamp: u32,
        opus: Vec<u8>,
        out: &mut Vec<Released>,
    ) {
        if self
            .next
            .is_some_and(|next| distance(next, sequence).is_none())
        {
            self.too_old += 1;
            if self.too_old < RESYNC_AFTER {
                self.dropped += 1;
                return;
            }
            // Not late packets but a new count (late ones would not keep
            // coming): release what waits and start over from this one.
            self.release(0, out);
            self.next = None;
        }
        self.too_old = 0;
        // Insert in order, counted from the oldest waiting packet (or the
        // expected one).
        let base = self
            .next
            .or_else(|| self.waiting.front().map(|w| w.sequence))
            .unwrap_or(sequence);
        let Some(position) = distance(base, sequence) else {
            // Before every waiting packet and nothing released yet: it is
            // the new oldest.
            self.waiting.push_front(Waiting {
                sequence,
                timestamp,
                opus,
            });
            self.release(DEPTH, out);
            return;
        };
        let index = self
            .waiting
            .iter()
            .position(|w| distance(base, w.sequence).is_some_and(|d| d >= position))
            .unwrap_or(self.waiting.len());
        if self
            .waiting
            .get(index)
            .is_some_and(|w| w.sequence == sequence)
        {
            self.dropped += 1;
            return;
        }
        self.waiting.insert(
            index,
            Waiting {
                sequence,
                timestamp,
                opus,
            },
        );
        self.release(DEPTH, out);
    }

    /// Releases everything left, in order (the sender stopped).
    pub(crate) fn flush(&mut self, out: &mut Vec<Released>) {
        self.release(0, out);
    }

    /// Whether packets are waiting.
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    /// Releases packets until at most `keep` are waiting.
    fn release(&mut self, keep: usize, out: &mut Vec<Released>) {
        while self.waiting.len() > keep {
            let Some(packet) = self.waiting.pop_front() else {
                return;
            };
            if let Some(next) = self.next {
                let missing = packet.sequence.wrapping_sub(next);
                if (1..=MAX_CONCEALED).contains(&missing) {
                    let step =
                        packet.timestamp.wrapping_sub(self.last_timestamp) / u32::from(missing + 1);
                    for n in 0..missing {
                        out.push(Released::Lost {
                            sequence: next.wrapping_add(n),
                            timestamp: self
                                .last_timestamp
                                .wrapping_add(step.wrapping_mul(u32::from(n + 1))),
                        });
                    }
                }
            }
            self.next = Some(packet.sequence.wrapping_add(1));
            self.last_timestamp = packet.timestamp;
            out.push(Released::Frame {
                sequence: packet.sequence,
                timestamp: packet.timestamp,
                opus: packet.opus,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sequences(out: &[Released]) -> Vec<(u16, bool)> {
        out.iter()
            .map(|released| match released {
                Released::Frame { sequence, .. } => (*sequence, true),
                Released::Lost { sequence, .. } => (*sequence, false),
            })
            .collect()
    }

    fn push(buffer: &mut JitterBuffer, sequence: u16, out: &mut Vec<Released>) {
        let timestamp = u32::from(sequence) * 960;
        buffer.push(
            sequence,
            timestamp,
            vec![u8::try_from(sequence % 256).unwrap()],
            out,
        );
    }

    #[test]
    fn reorders_within_its_depth() {
        let mut buffer = JitterBuffer::default();
        let mut out = Vec::new();
        for sequence in [10, 12, 11, 13] {
            push(&mut buffer, sequence, &mut out);
        }
        // Three are held back; the fourth releases the oldest.
        assert_eq!(sequences(&out), [(10, true)]);
        for sequence in [15, 14, 16] {
            push(&mut buffer, sequence, &mut out);
        }
        buffer.flush(&mut out);
        let played: Vec<u16> = sequences(&out).iter().map(|(s, _)| *s).collect();
        assert_eq!(played, [10, 11, 12, 13, 14, 15, 16]);
        assert!(buffer.is_empty());
    }

    #[test]
    fn conceals_short_gaps_and_drops_late_or_repeated_packets() {
        let mut buffer = JitterBuffer::default();
        let mut out = Vec::new();
        for sequence in [1, 2, 4, 5, 6, 7] {
            push(&mut buffer, sequence, &mut out);
        }
        assert_eq!(
            sequences(&out),
            [(1, true), (2, true), (3, false), (4, true)]
        );
        assert_eq!(
            out[2],
            Released::Lost {
                sequence: 3,
                timestamp: 3 * 960
            }
        );
        // 3 arrives after its place was played; 5 arrives twice.
        push(&mut buffer, 3, &mut out);
        push(&mut buffer, 5, &mut out);
        assert_eq!(buffer.dropped, 2);

        // A long gap is a break: nothing is concealed.
        out.clear();
        buffer.flush(&mut out);
        push(&mut buffer, 100, &mut out);
        buffer.flush(&mut out);
        assert_eq!(
            sequences(&out),
            [(5, true), (6, true), (7, true), (100, true)]
        );
    }

    #[test]
    fn follows_a_sender_that_counts_anew() {
        let mut buffer = JitterBuffer::default();
        let mut out = Vec::new();
        for sequence in 1000..1010 {
            push(&mut buffer, sequence, &mut out);
        }
        // The sender restarts at 10: a few packets are taken for late
        // ones, then the buffer follows.
        out.clear();
        for sequence in 10..10 + u16::try_from(RESYNC_AFTER).unwrap() + 5 {
            push(&mut buffer, sequence, &mut out);
        }
        buffer.flush(&mut out);
        let played: Vec<u16> = sequences(&out).iter().map(|(s, _)| *s).collect();
        let first = 10 + u16::try_from(RESYNC_AFTER).unwrap() - 1;
        let mut expected = vec![1007, 1008, 1009];
        expected.extend(first..first + 6);
        assert_eq!(played, expected);
        assert_eq!(buffer.dropped, u64::from(RESYNC_AFTER) - 1);

        // A late packet now and then is still dropped.
        let mut buffer = JitterBuffer::default();
        let mut out = Vec::new();
        for sequence in [1, 2, 3, 4, 5, 6, 2, 7, 3, 8] {
            push(&mut buffer, sequence, &mut out);
        }
        buffer.flush(&mut out);
        let played: Vec<u16> = sequences(&out).iter().map(|(s, _)| *s).collect();
        assert_eq!(played, [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn sequence_numbers_wrap() {
        let mut buffer = JitterBuffer::default();
        let mut out = Vec::new();
        for sequence in [65_534, 0, 65_535, 1, 2] {
            push(&mut buffer, sequence, &mut out);
        }
        buffer.flush(&mut out);
        let played: Vec<u16> = sequences(&out).iter().map(|(s, _)| *s).collect();
        assert_eq!(played, [65_534, 65_535, 0, 1, 2]);
        // Before anything is released, an older packet goes first.
        let mut buffer = JitterBuffer::default();
        let mut out = Vec::new();
        for sequence in [5, 4] {
            push(&mut buffer, sequence, &mut out);
        }
        buffer.flush(&mut out);
        assert_eq!(sequences(&out), [(4, true), (5, true)]);
    }
}
