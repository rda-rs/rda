//! The 20 ms frame clock of outgoing audio.
//!
//! Deadlines are absolute (start + n × 20 ms), so waking up a little late
//! does not shift every later frame: there is no accumulated drift. A tick
//! that is more than 40 ms late drops its frame, so a stalled sender
//! catches up with real time instead of delaying the audio for good.

use std::time::Duration;

use rda_base::time::Mono;

/// The length of one Opus frame.
// discord: discord-api-docs developers/topics/voice-connections.mdx,
// "Transport Encryption and Sending Voice": Opus, 48 kHz stereo; the RTP
// timestamp step of 960 samples is 20 ms.
pub(crate) const FRAME: Duration = Duration::from_millis(20);

/// How late a tick may be before its frame is dropped.
pub(crate) const LATE_LIMIT: Duration = Duration::from_millis(40);

/// What to do at a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tick {
    /// Send the next frame.
    Send,
    /// The tick is too late: drop the next frame.
    Late,
}

/// The frame clock of one stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pacer {
    next: Mono,
}

impl Pacer {
    /// A clock whose first tick is due at `now`.
    pub(crate) fn start(now: Mono) -> Self {
        Self { next: now }
    }

    /// When the next tick is due.
    pub(crate) fn deadline(&self) -> Mono {
        self.next
    }

    /// Takes the due tick at `now` and schedules the next one, 20 ms after
    /// the due one (not after `now`).
    pub(crate) fn tick(&mut self, now: Mono) -> Tick {
        let late = now.saturating_duration_since(self.next) > LATE_LIMIT;
        self.next = self.next.saturating_add(FRAME);
        if late { Tick::Late } else { Tick::Send }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Mono {
        Mono::from_nanos(n * 1_000_000)
    }

    #[test]
    fn deadlines_do_not_drift() {
        let mut pacer = Pacer::start(ms(100));
        assert_eq!(pacer.deadline(), ms(100));
        // Waking 5 ms late keeps the next deadline on the 20 ms grid.
        assert_eq!(pacer.tick(ms(105)), Tick::Send);
        assert_eq!(pacer.deadline(), ms(120));
        assert_eq!(pacer.tick(ms(120)), Tick::Send);
        assert_eq!(pacer.deadline(), ms(140));
    }

    #[test]
    fn very_late_ticks_drop_frames_until_caught_up() {
        let mut pacer = Pacer::start(ms(0));
        // A 100 ms stall: the ticks due at 0, 20 and 40 are more than
        // 40 ms late at 100; those at 60 and 80 are not.
        let ticks: Vec<_> = (0..5).map(|_| pacer.tick(ms(100))).collect();
        assert_eq!(
            ticks,
            [Tick::Late, Tick::Late, Tick::Late, Tick::Send, Tick::Send]
        );
        assert_eq!(pacer.deadline(), ms(100));
    }
}
