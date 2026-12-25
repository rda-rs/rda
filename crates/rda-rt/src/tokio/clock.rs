//! [`RealClock`]: the system clock with tokio timers, and its jump detector.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rda_base::time::{Boot, Clock, ClockEpoch, ClockJumps, JumpKind, Mono, Sleep, SleepImpl, Wall};
use tokio::time::Instant;

use super::boot::BootOrigin;
use super::task::TaskTracker;
use crate::jumps::JumpHub;

/// How often [`RealClock::watch`] compares wall and monotonic time.
const WATCH_INTERVAL: Duration = Duration::from_secs(1);

/// The largest difference between wall and monotonic progress per interval that
/// still counts as normal drift.
const JUMP_TOLERANCE: Duration = Duration::from_millis(250);

/// A detector tick later than this means something blocked the runtime.
const STALL_THRESHOLD: Duration = Duration::from_secs(2);

struct Shared {
    origin: Instant,
    boot_origin: BootOrigin,
    /// The latest [`Clock::boot`] value handed out, in nanoseconds; keeps
    /// `boot` from going backwards.
    boot_last: AtomicU64,
    jumps: Arc<JumpHub>,
    stalls: StallCounter,
}

/// Runtime stalls seen by the detector.
#[derive(Default)]
struct StallCounter {
    count: AtomicU64,
    longest_nanos: AtomicU64,
}

impl StallCounter {
    /// Records a detector tick that fired `late` after its deadline;
    /// whether that is a stall.
    fn observe(&self, late: Duration) -> bool {
        if late <= STALL_THRESHOLD {
            return false;
        }
        self.count.fetch_add(1, Ordering::Relaxed);
        let nanos = u64::try_from(late.as_nanos()).unwrap_or(u64::MAX);
        self.longest_nanos.fetch_max(nanos, Ordering::Relaxed);
        true
    }

    fn get(&self) -> Stalls {
        Stalls {
            count: self.count.load(Ordering::Relaxed),
            longest: Duration::from_nanos(self.longest_nanos.load(Ordering::Relaxed)),
        }
    }
}

/// Runtime stalls seen by [`RealClock::watch`], from [`RealClock::stalls`].
///
/// A stall is a detector tick that fired more than 2 seconds late: something
/// kept the runtime from running timers, almost always a handler doing
/// blocking work (file or database IO without `spawn_blocking`, a long
/// computation, `std::thread::sleep`). While the runtime is stalled,
/// heartbeats are late too, and Discord may drop the connection.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Stalls {
    /// How many stalls were seen since the clock was created.
    pub count: u64,
    /// How late the latest-firing tick was, at most.
    pub longest: Duration,
}

/// The real clock: monotonic time and timers from tokio, wall time from the
/// operating system.
///
/// Monotonic time follows tokio's clock, so a test runtime with paused time
/// (`tokio::time::pause`) moves it too.
///
/// [`boot`](Clock::boot) also counts the time the system spent suspended, on
/// the platforms that offer such a clock:
///
/// - Linux and Android: `CLOCK_BOOTTIME`.
/// - macOS, iOS and the other Apple platforms: `CLOCK_MONOTONIC`, which keeps
///   counting while the system sleeps there.
/// - Windows: `QueryPerformanceCounter`, which counts standby and hibernation.
///
/// On every other target it equals [`mono`](Clock::mono). It is measured from
/// the moment the clock was created, never goes backwards, and is never less
/// than [`mono`](Clock::mono), so a paused test runtime that advances `mono`
/// advances `boot` as well.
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
            boot_origin: BootOrigin::now(),
            boot_last: AtomicU64::new(0),
            jumps: Arc::default(),
            stalls: StallCounter::default(),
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
    /// A tick that fires more than 2 seconds late is counted as a runtime
    /// stall instead (see [`stalls`](Self::stalls)); wall and monotonic time
    /// both moved, so it is not a jump.
    ///
    /// Start it once per clock; a second detector would report every jump twice.
    /// To be told about each stall, start it with
    /// [`watch_with`](Self::watch_with) instead.
    ///
    /// # Panics
    ///
    /// Panics when called outside a tokio runtime.
    pub fn watch(&self, tracker: &TaskTracker) {
        self.watch_with(tracker, |_| {});
    }

    /// Like [`watch`](Self::watch), and calls `on_stall` for every runtime
    /// stall with how late the detector's tick was, to log it or to record
    /// it in a histogram such as `rda_runtime_stall_seconds`
    /// ([`RUNTIME_STALL_SECONDS`](rda_base::metrics::RUNTIME_STALL_SECONDS)).
    ///
    /// The time given is a lower bound: a block may have begun up to one
    /// second before the tick was due. The callback runs once the runtime is
    /// free again, on the detector's task: keep it short, and do not panic
    /// in it, which ends the detector.
    ///
    /// On Windows the monotonic clock goes on while the computer sleeps, so
    /// waking up from standby counts as one stall as long as the sleep.
    ///
    /// Use it instead of [`watch`](Self::watch), not in addition: one
    /// detector per clock.
    ///
    /// # Panics
    ///
    /// Panics when called outside a tokio runtime.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_rt::tokio::{RealClock, TaskTracker};
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let clock = RealClock::new();
    /// let tracker = TaskTracker::new();
    /// clock.watch_with(&tracker, |late| {
    ///     eprintln!("the runtime was blocked for at least {late:?}");
    /// });
    /// # }
    /// ```
    pub fn watch_with(
        &self,
        tracker: &TaskTracker,
        on_stall: impl Fn(Duration) + Send + Sync + 'static,
    ) {
        let clock = self.clone();
        let cancellation = tracker.cancellation().child();
        drop(tracker.spawn(async move {
            cancellation
                .run_until_cancelled(clock.detect_jumps(on_stall))
                .await;
        }));
    }

    /// Runtime stalls seen by [`watch`](Self::watch) so far.
    pub fn stalls(&self) -> Stalls {
        self.0.stalls.get()
    }

    async fn detect_jumps(self, on_stall: impl Fn(Duration) + Send + Sync) {
        let mut sleep = self.sleep(WATCH_INTERVAL);
        let (mut mono, mut wall) = (self.mono(), self.wall());
        loop {
            (&mut sleep).await;
            let (mono_now, wall_now) = (self.mono(), self.wall());
            let late = mono_now.saturating_duration_since(mono + WATCH_INTERVAL);
            if self.0.stalls.observe(late) {
                on_stall(late);
            }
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
        let mono = self.mono().as_nanos();
        let suspend_aware = self.0.boot_origin.elapsed().map_or(0, |elapsed| {
            u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
        });
        // Time that includes suspend can only be longer than time that does
        // not; the maximum also covers paused test runtimes and targets
        // without a suspend-aware clock.
        let candidate = suspend_aware.max(mono);
        let previous = self.0.boot_last.fetch_max(candidate, Ordering::Relaxed);
        Boot::from_nanos(previous.max(candidate))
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
    fn boot_is_never_behind_mono_and_never_goes_backwards() {
        // An actual suspend cannot be produced in a test; this checks the
        // guarantees that hold without one.
        let clock = RealClock::new();
        let mut previous = clock.boot();
        for _ in 0..10_000 {
            let mono = clock.mono();
            let boot = clock.boot();
            assert!(boot >= previous, "{boot:?} < {previous:?}");
            assert!(boot.as_nanos() >= mono.as_nanos(), "{boot:?} < {mono:?}");
            previous = boot;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn boot_follows_a_paused_runtime() {
        let clock = RealClock::new();
        tokio::time::advance(Duration::from_secs(3600)).await;
        assert!(clock.boot().as_nanos() >= clock.mono().as_nanos());
        assert!(clock.boot().as_nanos() >= 3_600_000_000_000);
    }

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

    #[test]
    fn ticks_more_than_two_seconds_late_are_stalls() {
        let stalls = StallCounter::default();
        assert!(!stalls.observe(Duration::from_millis(1999)));
        assert!(!stalls.observe(STALL_THRESHOLD));
        assert_eq!(stalls.get(), Stalls::default());
        assert!(stalls.observe(Duration::from_secs(5)));
        assert!(stalls.observe(Duration::from_secs(3)));
        assert_eq!(
            stalls.get(),
            Stalls {
                count: 2,
                longest: Duration::from_secs(5)
            }
        );
    }
}
