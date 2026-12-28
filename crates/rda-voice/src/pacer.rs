//! The 20 ms frame clock of outgoing audio.
//!
//! Deadlines are absolute (start + n × 20 ms), so waking up a little late
//! does not shift every later frame: there is no accumulated drift. A tick
//! that is more than 40 ms late drops its frame, so a stalled sender
//! catches up with real time instead of delaying the audio for good. After
//! a stall of more than a second (a suspended machine, for example) the
//! clock starts again at the present: making and dropping every frame since
//! would hold up the other calls of the thread.

use std::time::Duration;

use rda_base::time::Mono;

/// The length of one Opus frame.
// discord: discord-api-docs developers/topics/voice-connections.mdx,
// "Transport Encryption and Sending Voice": Opus, 48 kHz stereo; the RTP
// timestamp step of 960 samples is 20 ms.
pub(crate) const FRAME: Duration = Duration::from_millis(20);

/// How late a tick may be before its frame is dropped.
pub(crate) const LATE_LIMIT: Duration = Duration::from_millis(40);

/// The late limit of the calls the crate's own tests run: they play on
/// the real clock, and a shared CI machine can stall a thread for longer
/// than 40 ms, which would drop frames the tests count.
#[cfg(test)]
pub(crate) const TEST_LATE_LIMIT: Duration = Duration::from_secs(2);

/// How late a tick may be before the missed ones are left out altogether.
const STALL: Duration = Duration::from_secs(1);

/// What to do at a tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tick {
    /// Send the next frame.
    Send,
    /// The tick is too late: drop the next frame.
    Late,
    /// So many ticks were missed that they are left out: go on with the next
    /// frame as if there had been none in between.
    Stalled(u64),
}

/// The frame clock of one stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Pacer {
    next: Mono,
    late_limit: Duration,
}

impl Pacer {
    /// A clock whose first tick is due at `now`, dropping the frames of
    /// ticks more than `late_limit` late.
    pub(crate) fn start(now: Mono, late_limit: Duration) -> Self {
        Self {
            next: now,
            late_limit,
        }
    }

    /// When the next tick is due.
    pub(crate) fn deadline(&self) -> Mono {
        self.next
    }

    /// Takes the due tick at `now` and schedules the next one, 20 ms after
    /// the due one (not after `now`).
    pub(crate) fn tick(&mut self, now: Mono) -> Tick {
        let behind = now.saturating_duration_since(self.next);
        if behind > STALL.max(self.late_limit) {
            let missed = u64::try_from(behind.as_nanos() / FRAME.as_nanos()).unwrap_or(u64::MAX);
            self.next = now.saturating_add(FRAME);
            return Tick::Stalled(missed);
        }
        let late = behind > self.late_limit;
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
        let mut pacer = Pacer::start(ms(100), LATE_LIMIT);
        assert_eq!(pacer.deadline(), ms(100));
        // Waking 5 ms late keeps the next deadline on the 20 ms grid.
        assert_eq!(pacer.tick(ms(105)), Tick::Send);
        assert_eq!(pacer.deadline(), ms(120));
        assert_eq!(pacer.tick(ms(120)), Tick::Send);
        assert_eq!(pacer.deadline(), ms(140));
    }

    #[test]
    fn very_late_ticks_drop_frames_until_caught_up() {
        let mut pacer = Pacer::start(ms(0), LATE_LIMIT);
        // A 100 ms stall: the ticks due at 0, 20 and 40 are more than
        // 40 ms late at 100; those at 60 and 80 are not.
        let ticks: Vec<_> = (0..5).map(|_| pacer.tick(ms(100))).collect();
        assert_eq!(
            ticks,
            [Tick::Late, Tick::Late, Tick::Late, Tick::Send, Tick::Send]
        );
        assert_eq!(pacer.deadline(), ms(100));
    }

    #[test]
    fn a_long_stall_starts_the_clock_again() {
        let mut pacer = Pacer::start(ms(0), LATE_LIMIT);
        assert_eq!(pacer.tick(ms(1_000)), Tick::Late);
        // Five minutes later, 14,999 ticks are missing.
        assert_eq!(pacer.tick(ms(300_000)), Tick::Stalled(14_999));
        assert_eq!(pacer.deadline(), ms(300_020));
        assert_eq!(pacer.tick(ms(300_020)), Tick::Send);
    }
}
