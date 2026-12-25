//! Heartbeat timing, zombie detection and the sequence number: the parts of
//! the session that only need a clock.

use std::time::Duration;

use rda_base::time::Mono;

/// What the heartbeat timer asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Beat {
    /// Not due yet.
    Wait,
    /// Send a heartbeat now.
    Send,
    /// Nothing at all arrived since the previous heartbeat: the connection
    /// is a zombie. Close it (code 4000) and resume.
    Zombie,
}

/// The heartbeat schedule of one connection.
///
/// The first heartbeat is due after a random fraction of the interval, the
/// rest every interval after the previous one was sent. Any frame received
/// counts as proof that the connection is alive: on a slow link the
/// heartbeat ACK can queue behind large payloads, so a missing ACK alone only
/// counts as late. Discord's docs call a connection without an ACK since
/// the last heartbeat a zombie; this is deliberately more lenient, as a
/// connection still delivering events is not dead, and a truly silent
/// one is still closed one interval later. A heartbeat Discord asks for
/// (opcode 1) is sent at once and does not affect zombie detection.
// discord: developers/events/gateway.mdx, "Sending Heartbeats": no
// Heartbeat ACK between heartbeats means a failed or zombied connection.
#[derive(Clone, Debug)]
pub struct Heartbeat {
    interval: Duration,
    next: Mono,
    /// A scheduled heartbeat was sent and no frame has arrived since.
    silent: bool,
    /// When the last scheduled heartbeat was sent, until its ACK arrives.
    awaiting_ack: Option<Mono>,
    latency: Option<Duration>,
    late_acks: u64,
}

impl Heartbeat {
    /// The schedule after HELLO with `interval`, received at `now`. `jitter`
    /// in `[0, 1)` places the first heartbeat (pass a random value).
    pub fn new(interval: Duration, now: Mono, jitter: f64) -> Self {
        let jitter = if jitter.is_finite() {
            jitter.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Self {
            interval,
            next: now.saturating_add(interval.mul_f64(jitter)),
            silent: false,
            awaiting_ack: None,
            latency: None,
            late_acks: 0,
        }
    }

    /// The time between two heartbeats.
    pub(crate) fn interval(&self) -> Duration {
        self.interval
    }

    /// When the next heartbeat is due.
    pub fn due(&self) -> Mono {
        self.next
    }

    /// Checks the schedule at `now`. On [`Beat::Send`] the caller sends a
    /// heartbeat; the next one is scheduled one interval from `now`.
    pub fn poll(&mut self, now: Mono) -> Beat {
        if now < self.next {
            return Beat::Wait;
        }
        if self.silent {
            return Beat::Zombie;
        }
        if self.awaiting_ack.is_some() {
            self.late_acks += 1;
        }
        self.silent = true;
        self.awaiting_ack = Some(now);
        self.next = now.saturating_add(self.interval);
        Beat::Send
    }

    /// Records that a frame arrived.
    pub fn on_frame(&mut self) {
        self.silent = false;
    }

    /// Records a heartbeat ACK (opcode 11) at `now`.
    pub fn on_ack(&mut self, now: Mono) {
        self.on_frame();
        if let Some(sent) = self.awaiting_ack.take() {
            self.latency = Some(now.saturating_duration_since(sent));
        }
    }

    /// The round trip of the last acknowledged heartbeat.
    pub fn latency(&self) -> Option<Duration> {
        self.latency
    }

    /// How many scheduled heartbeats went unacknowledged until the next one
    /// (while other frames kept arriving).
    pub fn late_acks(&self) -> u64 {
        self.late_acks
    }

    /// The interval Discord asked for.
    pub fn interval(&self) -> Duration {
        self.interval
    }
}

/// How a dispatch's sequence number relates to the last one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SeqCheck {
    /// The next number, or the first of the session.
    Next,
    /// Higher than expected: `missing` numbers were skipped.
    Gap {
        /// How many sequence numbers were skipped.
        missing: u64,
    },
    /// Not higher than the last one: a duplicate, to be dropped.
    Duplicate,
}

/// The session's last received sequence number.
///
/// It is `None` after IDENTIFY until the first dispatch, and only grows: a
/// number that is not higher than the last is reported as a duplicate and
/// leaves it unchanged. It is what heartbeats and RESUME send.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sequence {
    last: Option<u64>,
}

impl Sequence {
    /// The last received sequence number.
    pub fn last(&self) -> Option<u64> {
        self.last
    }

    /// Records the sequence number of a dispatch.
    pub fn observe(&mut self, seq: u64) -> SeqCheck {
        match self.last {
            Some(last) if seq <= last => SeqCheck::Duplicate,
            Some(last) => {
                self.last = Some(seq);
                match seq - last - 1 {
                    0 => SeqCheck::Next,
                    missing => SeqCheck::Gap { missing },
                }
            }
            None => {
                self.last = Some(seq);
                SeqCheck::Next
            }
        }
    }

    /// Forgets the number, for a new session.
    pub fn reset(&mut self) {
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Mono {
        Mono::from_nanos(ms * 1_000_000)
    }

    #[test]
    fn first_beat_is_jittered_then_regular() {
        let mut beat = Heartbeat::new(Duration::from_millis(1000), at(0), 0.25);
        assert_eq!(beat.due(), at(250));
        assert_eq!(beat.poll(at(249)), Beat::Wait);
        assert_eq!(beat.poll(at(260)), Beat::Send);
        assert_eq!(
            beat.due(),
            at(1260),
            "the next beat counts from when this one was sent"
        );
    }

    #[test]
    fn any_frame_keeps_the_connection_alive_but_silence_is_a_zombie() {
        let mut beat = Heartbeat::new(Duration::from_millis(1000), at(0), 0.0);
        assert_eq!(beat.poll(at(0)), Beat::Send);
        beat.on_frame(); // a dispatch, no ACK
        assert_eq!(beat.poll(at(1000)), Beat::Send);
        assert_eq!(beat.late_acks(), 1);
        assert_eq!(
            beat.poll(at(2000)),
            Beat::Zombie,
            "nothing arrived since the last beat"
        );
    }

    #[test]
    fn acks_measure_latency() {
        let mut beat = Heartbeat::new(Duration::from_millis(1000), at(0), 0.0);
        beat.poll(at(0));
        beat.on_ack(at(42));
        assert_eq!(beat.latency(), Some(Duration::from_millis(42)));
        assert_eq!(beat.poll(at(1000)), Beat::Send);
        assert_eq!(beat.late_acks(), 0);
    }

    #[test]
    fn sequence_numbers_only_grow() {
        let mut seq = Sequence::default();
        assert_eq!(seq.last(), None);
        assert_eq!(seq.observe(1), SeqCheck::Next);
        assert_eq!(seq.observe(2), SeqCheck::Next);
        assert_eq!(seq.observe(2), SeqCheck::Duplicate);
        assert_eq!(seq.observe(5), SeqCheck::Gap { missing: 2 });
        assert_eq!(seq.observe(3), SeqCheck::Duplicate);
        assert_eq!(seq.last(), Some(5));
        seq.reset();
        assert_eq!(seq.last(), None);
    }
}
