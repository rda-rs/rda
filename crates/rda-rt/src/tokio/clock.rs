//! [`RealClock`]: the system clock with tokio timers, and its jump detector.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rda_base::time::{Boot, Clock, ClockEpoch, ClockJumps, JumpKind, Mono, Sleep, SleepImpl, Wall};
use tokio::time::Instant;

use super::task::TaskTracker;
use crate::jumps::JumpHub;

/// How often [`RealClock::watch`] compares wall and monotonic time.
const WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// The largest difference between wall and monotonic progress per interval that
/// still counts as normal drift.
const JUMP_TOLERANCE: Duration = Duration::from_millis(250);

struct Shared {
    origin: Instant,
    jumps: Arc<JumpHub>,
}

/// The real clock: monotonic time and timers from tokio, wall time from the
/// operating system.
///
/// Monotonic time follows tokio's clock, so a test runtime with paused time
/// (`tokio::time::pause`) moves it too. [`boot`](Clock::boot) currently equals
/// [`mono`](Clock::mono) on every platform.
///
/// Jumps of the wall clock (suspend, NTP steps) are detected only while
/// [`watch`](Self::watch) runs. Cloning gives another handle to the same clock.
///
/// Must be used inside a tokio runtime with timers enabled: sleeping panics
/// outside one.
#[derive(Clone)]
pub struct RealClock(Arc<Shared>);

impl RealClock {
    /// A clock whose monotonic origin is now.
    pub fn new() -> Self {
        Self(Arc::new(Shared {
            origin: now(),
            jumps: Arc::default(),
        }))
    }

    /// Starts the jump detector as a task of `tracker`; it stops when the
    /// tracker is cancelled.
    ///
    /// Every second it compares how far wall time and monotonic time moved.
    /// A difference over 250 ms is a jump: forward when wall time ran ahead (the
    /// system was suspended, or the clock was stepped forward), backward when it
    /// fell behind. Each jump increments [`epoch`](Clock::epoch) and reaches
    /// every [`subscribe_jumps`](Clock::subscribe_jumps) subscriber.
    ///
    /// Start it once per clock; a second detector would report every jump twice.
    ///
    /// # Panics
    ///
    /// Panics when called outside a tokio runtime.
    pub fn watch(&self, tracker: &TaskTracker) {
        let clock = self.clone();
        let cancellation = tracker.cancellation().child();
        drop(tracker.spawn(async move {
            cancellation.run_until_cancelled(clock.detect_jumps()).await;
        }));
    }

    async fn detect_jumps(self) {
        let mut sleep = self.sleep(WATCH_INTERVAL);
        let (mut mono, mut wall) = (self.mono(), self.wall());
        loop {
            (&mut sleep).await;
            let (mono_now, wall_now) = (self.mono(), self.wall());
            let mono_delta = i128::from(mono_now.as_nanos()) - i128::from(mono.as_nanos());
            let wall_delta = (i128::from(wall_now.as_unix_millis())
                - i128::from(wall.as_unix_millis()))
                * 1_000_000;
            if let Some((kind, by)) = classify(wall_delta - mono_delta) {
                self.0.jumps.record(kind, by);
            }
            (mono, wall) = (mono_now, wall_now);
            sleep.reset(mono_now + WATCH_INTERVAL);
        }
    }
}

/// Classifies `wall progress - mono progress` in nanoseconds.
fn classify(difference: i128) -> Option<(JumpKind, Duration)> {
    let by = Duration::from_nanos(u64::try_from(difference.unsigned_abs()).unwrap_or(u64::MAX));
    if by < JUMP_TOLERANCE {
        None
    } else if difference > 0 {
        Some((JumpKind::Forward, by))
    } else {
        Some((JumpKind::Backward, by))
    }
}

impl Default for RealClock {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for RealClock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealClock")
            .field("mono", &self.mono())
            .field("epoch", &self.epoch())
            .finish()
    }
}

// The one place that reads the system clocks and creates tokio timers.
#[allow(clippy::disallowed_methods, reason = "the real clock implementation")]
pub(crate) fn now() -> Instant {
    Instant::now()
}

#[allow(clippy::disallowed_methods, reason = "the real clock implementation")]
fn system_now() -> SystemTime {
    SystemTime::now()
}

#[allow(clippy::disallowed_methods, reason = "the real clock implementation")]
fn timer(deadline: Instant) -> tokio::time::Sleep {
    tokio::time::sleep_until(deadline)
}

impl Clock for RealClock {
    fn mono(&self) -> Mono {
        let elapsed = now().saturating_duration_since(self.0.origin);
        Mono::from_nanos(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX))
    }

    fn wall(&self) -> Wall {
        let millis = match system_now().duration_since(UNIX_EPOCH) {
            Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
            Err(before) => i64::try_from(before.duration().as_millis()).map_or(i64::MIN, |m| -m),
        };
        Wall::from_unix_millis(millis)
    }

    fn boot(&self) -> Boot {
        Boot::from_nanos(self.mono().as_nanos())
    }

    fn sleep_until(&self, deadline: Mono) -> Sleep {
        Sleep::new(TokioSleep::new(self.0.origin, deadline))
    }

    fn epoch(&self) -> ClockEpoch {
        self.0.jumps.epoch()
    }

    fn subscribe_jumps(&self) -> ClockJumps {
        self.0.jumps.subscribe()
    }
}

/// The tokio instant of `deadline`, saturating far in the future.
pub(crate) fn instant(origin: Instant, deadline: Mono) -> Instant {
    origin
        .checked_add(Duration::from_nanos(deadline.as_nanos()))
        .unwrap_or_else(|| origin + Duration::from_secs(86_400 * 365 * 30))
}

pin_project_lite::pin_project! {
    /// A tokio timer measured from a clock's origin.
    pub(crate) struct TokioSleep {
        #[pin]
        timer: tokio::time::Sleep,
        origin: Instant,
        deadline: Mono,
    }
}

impl TokioSleep {
    /// A timer for `deadline` on the clock that started at `origin`.
    pub(crate) fn new(origin: Instant, deadline: Mono) -> Self {
        Self {
            timer: timer(instant(origin, deadline)),
            origin,
            deadline,
        }
    }
}

impl SleepImpl for TokioSleep {
    fn poll_sleep(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.project().timer.poll(cx)
    }

    fn reset(self: Pin<&mut Self>, deadline: Mono) {
        let this = self.project();
        *this.deadline = deadline;
        this.timer.reset(instant(*this.origin, deadline));
    }

    fn deadline(&self) -> Mono {
        self.deadline
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_differences_are_drift() {
        assert_eq!(classify(249_000_000), None);
        assert_eq!(classify(-249_000_000), None);
        assert_eq!(
            classify(2_000_000_000),
            Some((JumpKind::Forward, Duration::from_secs(2)))
        );
        assert_eq!(
            classify(-300_000_000),
            Some((JumpKind::Backward, Duration::from_millis(300)))
        );
    }
}
