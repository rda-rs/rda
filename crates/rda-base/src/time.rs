//! Time: the [`Clock`] abstraction and the instant types it produces.
//!
//! RDA never reads the system clock directly. All time comes from a [`Clock`], so
//! tests can run with a paused, controllable clock and WebAssembly builds can use the
//! browser's timers. There are three kinds of instant, each with one purpose:
//!
//! | Type | Meaning | Use it for |
//! |---|---|---|
//! | [`Mono`] | monotonic, process-local | durations, timeouts, rate limits, heartbeats, cooldowns |
//! | [`Wall`] | Unix time in milliseconds (UTC) | anything stored or compared across processes |
//! | [`Boot`] | monotonic, keeps counting during system suspend | lease ages |
//!
//! A short timeout is never computed as the difference of two [`Wall`] values: the
//! system clock can be stepped by NTP or by an administrator at any moment, while
//! [`Mono`] only moves forward.
//!
//! The functions [`ms`], [`secs`], [`mins`] and [`hours`] build
//! [`Duration`] values tersely.

use std::fmt;
use std::future::Future;
use std::ops::{Add, Sub};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use crate::rt::{MaybeSend, MaybeSync};

/// Saturating conversion of a duration to whole nanoseconds.
fn nanos(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Saturating conversion of a duration to whole milliseconds.
fn whole_millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

macro_rules! monotonic_instant {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
        pub struct $name(u64);

        impl $name {
            /// The clock's origin (zero nanoseconds).
            pub const ZERO: Self = Self(0);

            /// Creates an instant from nanoseconds since the clock's origin. Used by
            /// [`Clock`] implementations; the origin itself has no meaning.
            pub const fn from_nanos(nanos: u64) -> Self {
                Self(nanos)
            }

            /// The nanoseconds since the clock's origin.
            pub const fn as_nanos(self) -> u64 {
                self.0
            }

            /// The time elapsed from `earlier` to `self`, or zero if `earlier` is
            /// later than `self`.
            pub const fn saturating_duration_since(self, earlier: Self) -> Duration {
                Duration::from_nanos(self.0.saturating_sub(earlier.0))
            }

            /// The time elapsed from `earlier` to `self`, or `None` if `earlier` is
            /// later than `self`.
            pub fn checked_duration_since(self, earlier: Self) -> Option<Duration> {
                self.0.checked_sub(earlier.0).map(Duration::from_nanos)
            }

            /// `self + duration`, or `None` on overflow (after about 584 years).
            pub fn checked_add(self, duration: Duration) -> Option<Self> {
                u64::try_from(duration.as_nanos())
                    .ok()
                    .and_then(|n| self.0.checked_add(n))
                    .map(Self)
            }

            /// `self - duration`, or `None` if the result would be before the origin.
            pub fn checked_sub(self, duration: Duration) -> Option<Self> {
                u64::try_from(duration.as_nanos())
                    .ok()
                    .and_then(|n| self.0.checked_sub(n))
                    .map(Self)
            }

            /// `self + duration`, clamped to the largest representable instant.
            pub fn saturating_add(self, duration: Duration) -> Self {
                Self(self.0.saturating_add(nanos(duration)))
            }
        }

        /// Adds a duration, saturating at the largest representable instant.
        impl Add<Duration> for $name {
            type Output = Self;

            fn add(self, duration: Duration) -> Self {
                self.saturating_add(duration)
            }
        }

        /// The time between two instants, zero if the right side is later (like
        /// [`saturating_duration_since`](Self::saturating_duration_since)).
        impl Sub for $name {
            type Output = Duration;

            fn sub(self, earlier: Self) -> Duration {
                self.saturating_duration_since(earlier)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({:?})"), Duration::from_nanos(self.0))
            }
        }
    };
}

monotonic_instant! {
    /// A monotonic instant: nanoseconds since the clock's own origin.
    ///
    /// `Mono` only moves forward and is unaffected by changes to the system clock,
    /// which makes it the right type for durations, timeouts, rate limits,
    /// heartbeats and cooldowns. Get the current value from [`Clock::mono`].
    ///
    /// A `Mono` is meaningful only together with the clock that produced it: never
    /// compare values from different clocks or processes, and never store one. Use
    /// [`Wall`] for that. On Linux and Apple platforms it does not advance while
    /// the system is suspended (on Windows it does); see [`Boot`].
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_base::time::{Mono, secs};
    ///
    /// let start = Mono::from_nanos(1_000);
    /// let deadline = start + secs(5);
    /// assert_eq!(deadline - start, secs(5));
    /// // Subtraction saturates instead of panicking.
    /// assert_eq!(start - deadline, secs(0));
    /// ```
    Mono
}

monotonic_instant! {
    /// A monotonic instant that keeps counting while the system is suspended.
    ///
    /// Lease code uses it to measure how long a lease has really been held, so
    /// that a process resuming from suspend does not believe an expired lease is
    /// still valid. Get the current value from [`Clock::boot`].
    ///
    /// Whether suspend is counted depends on the [`Clock`] and the platform. The
    /// real clock of `rda-rt` reads:
    ///
    /// - Linux and Android: `CLOCK_BOOTTIME`.
    /// - macOS, iOS and the other Apple platforms: `CLOCK_MONOTONIC`, which keeps
    ///   counting while the system sleeps there.
    /// - Windows: `QueryPerformanceCounter`, which counts standby and hibernation.
    ///
    /// On every other target (wasm32 included) it has no such clock and `Boot`
    /// advances exactly like [`Mono`]. On every platform it never goes backwards
    /// and is never behind [`Mono`] of the same clock.
    ///
    /// Like [`Mono`], it is process-local and never stored.
    Boot
}

/// A point in civil time: milliseconds since the Unix epoch (1970-01-01T00:00:00Z).
///
/// `Wall` is what gets stored and compared across processes: job run times, cache
/// expiry recorded in a database, the creation time of a snowflake ID. It follows
/// the system clock, which can jump backwards or forwards, so never use the
/// difference of two `Wall`s as a timeout; use [`Mono`] for that. Get the current
/// value from [`Clock::wall`].
///
/// Negative values are times before 1970. Serialization uses the plain integer
/// number of milliseconds.
///
/// # Examples
///
/// ```
/// use rda_base::time::{Wall, secs};
///
/// // Discord's epoch, the first second of 2015.
/// let discord_epoch = Wall::from_unix_millis(1_420_070_400_000);
/// let later = discord_epoch.saturating_add(secs(1));
/// assert_eq!(later.as_unix_millis(), 1_420_070_401_000);
/// assert_eq!(later.checked_duration_since(discord_epoch), Some(secs(1)));
/// ```
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Wall(i64);

impl Wall {
    /// The Unix epoch, 1970-01-01T00:00:00Z.
    pub const UNIX_EPOCH: Self = Self(0);

    /// Creates a `Wall` from milliseconds since the Unix epoch.
    pub const fn from_unix_millis(millis: i64) -> Self {
        Self(millis)
    }

    /// The milliseconds since the Unix epoch (negative before 1970).
    pub const fn as_unix_millis(self) -> i64 {
        self.0
    }

    /// The time from `earlier` to `self`, or `None` if `earlier` is later.
    pub fn checked_duration_since(self, earlier: Self) -> Option<Duration> {
        let diff = self.0.checked_sub(earlier.0)?;
        u64::try_from(diff).ok().map(Duration::from_millis)
    }

    /// `self + duration` (whole milliseconds), clamped to the representable range.
    pub fn saturating_add(self, duration: Duration) -> Self {
        Self(self.0.saturating_add(whole_millis(duration)))
    }

    /// `self - duration` (whole milliseconds), clamped to the representable range.
    pub fn saturating_sub(self, duration: Duration) -> Self {
        Self(self.0.saturating_sub(whole_millis(duration)))
    }
}

impl fmt::Debug for Wall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Wall({}ms)", self.0)
    }
}

impl serde_core::Serialize for Wall {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_i64(self.0)
    }
}

impl<'de> serde_core::Deserialize<'de> for Wall {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        i64::deserialize(deserializer).map(Self)
    }
}

/// A [`Duration`] of `n` milliseconds: `ms(250)`.
pub const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// A [`Duration`] of `n` seconds.
pub const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A [`Duration`] of `n` minutes, saturating at [`Duration::MAX`].
pub const fn mins(n: u64) -> Duration {
    match n.checked_mul(60) {
        Some(s) => Duration::from_secs(s),
        None => Duration::MAX,
    }
}

/// A [`Duration`] of `n` hours, saturating at [`Duration::MAX`].
pub const fn hours(n: u64) -> Duration {
    match n.checked_mul(3600) {
        Some(s) => Duration::from_secs(s),
        None => Duration::MAX,
    }
}

/// A [`Duration`] of `n` days of 24 hours, saturating at
/// [`Duration::MAX`]. Calendar days can be longer or shorter (daylight
/// saving time); this is always 86 400 seconds.
pub const fn days(n: u64) -> Duration {
    match n.checked_mul(86_400) {
        Some(s) => Duration::from_secs(s),
        None => Duration::MAX,
    }
}

/// The timer behind a [`Sleep`], provided by a [`Clock`] implementation.
///
/// Implementations wrap their executor's timer (tokio's `Sleep`, a browser
/// `setTimeout`, a test clock's queue).
pub trait SleepImpl: MaybeSend + 'static {
    /// Polls the timer: `Ready` once the clock has reached the deadline. After that it
    /// keeps returning `Ready` until [`reset`](Self::reset) moves the deadline.
    fn poll_sleep(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()>;

    /// Moves the deadline, re-arming the timer if it already fired. Must register the
    /// current waker again on the next poll.
    fn reset(self: Pin<&mut Self>, deadline: Mono);

    /// The current deadline.
    fn deadline(&self) -> Mono;
}

/// A future that completes when its clock reaches a deadline.
///
/// Created by [`Clock::sleep_until`]. One sleep costs one allocation. It can be
/// re-armed with [`reset`](Self::reset) instead of creating a new one, which is how
/// heartbeat and rate-limit loops reuse a single timer.
///
/// `Sleep` is `Unpin`, so it can be polled through `&mut` without pinning.
pub struct Sleep(Pin<Box<dyn SleepImpl>>);

impl Sleep {
    /// Wraps a clock implementation's timer. Used by [`Clock`] implementations.
    pub fn new(timer: impl SleepImpl) -> Self {
        Self(Box::pin(timer))
    }

    /// Moves the deadline. A sleep that already completed becomes pending again if
    /// the new deadline is in the future.
    pub fn reset(&mut self, deadline: Mono) {
        self.0.as_mut().reset(deadline);
    }

    /// The instant at which this sleep completes.
    pub fn deadline(&self) -> Mono {
        self.0.deadline()
    }
}

impl Future for Sleep {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        self.0.as_mut().poll_sleep(cx)
    }
}

impl fmt::Debug for Sleep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sleep")
            .field("deadline", &self.deadline())
            .finish()
    }
}

/// A counter that a [`Clock`] increments every time it detects a jump of the wall
/// clock or a system suspend.
///
/// Code that caches wall-clock-derived state (a lease estimate, a scheduled wall
/// deadline) records the epoch and re-validates when it changes.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ClockEpoch(u64);

impl ClockEpoch {
    /// Creates an epoch with the given value. Used by [`Clock`] implementations.
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    /// The epoch's value; starts at zero and only grows.
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The next epoch (saturating).
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

/// The direction of a detected clock jump.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum JumpKind {
    /// Wall time advanced much more than monotonic time: the system was suspended,
    /// or the wall clock was stepped forward.
    Forward,
    /// Wall time went backwards relative to monotonic time: the wall clock was
    /// stepped back.
    Backward,
}

/// A clock jump reported by [`ClockJumps`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ClockJump {
    /// The direction of the jump.
    pub kind: JumpKind,
    /// How far wall time moved relative to monotonic time.
    pub by: Duration,
    /// The clock's epoch after the jump.
    pub epoch: ClockEpoch,
}

impl ClockJump {
    /// A jump of `kind` by `by`, after which the clock is in `epoch`. For
    /// [`Clock`] implementations, which report it through their
    /// [`JumpSource`].
    pub const fn new(kind: JumpKind, by: Duration, epoch: ClockEpoch) -> Self {
        Self { kind, by, epoch }
    }
}

/// The source behind [`ClockJumps`], provided by a [`Clock`] implementation.
pub trait JumpSource: MaybeSend + 'static {
    /// Polls for the next jump: `Ready(Some(_))` for a jump, `Ready(None)` when the
    /// clock will never report jumps again, `Pending` otherwise.
    fn poll_jump(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<ClockJump>>;
}

/// A stream of clock jump notifications, from [`Clock::subscribe_jumps`].
///
/// Each subscriber receives every jump detected after it subscribed.
pub struct ClockJumps(Option<Pin<Box<dyn JumpSource>>>);

impl ClockJumps {
    /// Wraps a clock implementation's jump source.
    pub fn new(source: impl JumpSource) -> Self {
        Self(Some(Box::pin(source)))
    }

    /// A subscription that never reports a jump, for clocks that cannot jump.
    pub const fn never() -> Self {
        Self(None)
    }

    /// Polls for the next jump (see [`JumpSource::poll_jump`]).
    pub fn poll_jump(&mut self, cx: &mut Context<'_>) -> Poll<Option<ClockJump>> {
        match &mut self.0 {
            Some(source) => source.as_mut().poll_jump(cx),
            None => Poll::Ready(None),
        }
    }

    /// Waits for the next jump; `None` once the clock stops reporting jumps.
    pub async fn next(&mut self) -> Option<ClockJump> {
        std::future::poll_fn(|cx| self.poll_jump(cx)).await
    }
}

impl fmt::Debug for ClockJumps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClockJumps")
            .field("never", &self.0.is_none())
            .finish()
    }
}

/// The source of time for all of RDA.
///
/// Library code takes a `Clock` (usually `Arc<dyn Clock>`) and never reads the
/// system clock itself. Real implementations live in `rda-rt`: the system clock
/// with tokio timers on native targets, the browser clock on `wasm32`, and a
/// controllable `TestClock` for tests.
///
/// The trait is object-safe.
///
/// # Implementing
///
/// - [`mono`](Self::mono) and [`boot`](Self::boot) never go backwards.
/// - [`sleep_until`](Self::sleep_until) with a deadline in the past completes on
///   the first poll.
/// - [`epoch`](Self::epoch) is incremented for every jump sent to subscribers.
pub trait Clock: MaybeSend + MaybeSync + 'static {
    /// The current monotonic instant.
    fn mono(&self) -> Mono;

    /// The current wall-clock time.
    fn wall(&self) -> Wall;

    /// The current boot-time instant (counts system suspend where possible).
    fn boot(&self) -> Boot;

    /// A future that completes when [`mono`](Self::mono) reaches `deadline`.
    fn sleep_until(&self, deadline: Mono) -> Sleep;

    /// The current jump epoch.
    fn epoch(&self) -> ClockEpoch;

    /// Subscribes to jump notifications.
    fn subscribe_jumps(&self) -> ClockJumps;

    /// A future that completes after `duration` (from now, by [`mono`](Self::mono)).
    fn sleep(&self, duration: Duration) -> Sleep {
        self.sleep_until(self.mono() + duration)
    }
}

impl<C: Clock + ?Sized> Clock for Arc<C> {
    fn mono(&self) -> Mono {
        (**self).mono()
    }
    fn wall(&self) -> Wall {
        (**self).wall()
    }
    fn boot(&self) -> Boot {
        (**self).boot()
    }
    fn sleep_until(&self, deadline: Mono) -> Sleep {
        (**self).sleep_until(deadline)
    }
    fn epoch(&self) -> ClockEpoch {
        (**self).epoch()
    }
    fn subscribe_jumps(&self) -> ClockJumps {
        (**self).subscribe_jumps()
    }
    fn sleep(&self, duration: Duration) -> Sleep {
        (**self).sleep(duration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_helpers_saturate() {
        assert_eq!(days(2), Duration::from_secs(172_800));
        assert_eq!(ms(5), Duration::from_millis(5));
        assert_eq!(days(u64::MAX), Duration::MAX);
        assert_eq!(hours(u64::MAX), Duration::MAX);
    }
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::task::Waker;

    /// A clock whose time only moves when the test says so.
    #[derive(Default)]
    struct Manual(Arc<AtomicU64>);

    struct ManualSleep {
        now: Arc<AtomicU64>,
        deadline: Mono,
    }

    impl SleepImpl for ManualSleep {
        fn poll_sleep(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
            if self.now.load(Ordering::SeqCst) >= self.deadline.as_nanos() {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }
        fn reset(mut self: Pin<&mut Self>, deadline: Mono) {
            self.deadline = deadline;
        }
        fn deadline(&self) -> Mono {
            self.deadline
        }
    }

    impl Clock for Manual {
        fn mono(&self) -> Mono {
            Mono::from_nanos(self.0.load(Ordering::SeqCst))
        }
        fn wall(&self) -> Wall {
            Wall::from_unix_millis(0)
        }
        fn boot(&self) -> Boot {
            Boot::from_nanos(self.0.load(Ordering::SeqCst))
        }
        fn sleep_until(&self, deadline: Mono) -> Sleep {
            Sleep::new(ManualSleep {
                now: self.0.clone(),
                deadline,
            })
        }
        fn epoch(&self) -> ClockEpoch {
            ClockEpoch::default()
        }
        fn subscribe_jumps(&self) -> ClockJumps {
            ClockJumps::never()
        }
    }

    fn poll<F: Future + Unpin>(future: &mut F) -> Poll<F::Output> {
        Pin::new(future).poll(&mut Context::from_waker(Waker::noop()))
    }

    #[test]
    fn sleep_completes_at_deadline_and_can_be_reset() {
        let clock: Arc<dyn Clock> = Arc::new(Manual::default());
        let now = Manual::default();
        let mut sleep = clock.sleep(secs(1));
        assert_eq!(sleep.deadline(), Mono::ZERO + secs(1));
        assert!(poll(&mut sleep).is_pending());

        let mut own = now.sleep(ms(10));
        now.0.store(nanos(ms(10)), Ordering::SeqCst);
        assert!(poll(&mut own).is_ready());
        own.reset(Mono::ZERO + secs(1));
        assert!(
            poll(&mut own).is_pending(),
            "reset re-arms a completed sleep"
        );
    }

    #[test]
    fn mono_arithmetic_saturates() {
        let a = Mono::from_nanos(10);
        assert_eq!(a - Mono::from_nanos(20), Duration::ZERO);
        assert_eq!(a.checked_sub(Duration::from_nanos(11)), None);
        assert_eq!(
            Mono::from_nanos(u64::MAX) + secs(1),
            Mono::from_nanos(u64::MAX)
        );
        assert_eq!(
            a.checked_duration_since(Mono::from_nanos(4)),
            Some(Duration::from_nanos(6))
        );
        assert_eq!(format!("{a:?}"), "Mono(10ns)");
    }

    #[test]
    fn wall_arithmetic() {
        let w = Wall::from_unix_millis(1_000);
        assert_eq!(w.saturating_sub(secs(2)).as_unix_millis(), -1_000);
        assert_eq!(Wall::UNIX_EPOCH.checked_duration_since(w), None);
        assert_eq!(
            Wall::from_unix_millis(i64::MAX)
                .saturating_add(secs(1))
                .as_unix_millis(),
            i64::MAX
        );
    }

    #[test]
    fn wall_serializes_as_integer_millis() {
        let w = Wall::from_unix_millis(-5);
        assert_eq!(serde_json::to_string(&w).unwrap(), "-5");
        assert_eq!(
            serde_json::from_str::<Wall>("1420070400000").unwrap(),
            Wall::from_unix_millis(1_420_070_400_000)
        );
    }

    #[test]
    fn duration_helpers() {
        assert_eq!(mins(2), secs(120));
        assert_eq!(hours(1), mins(60));
        assert_eq!(hours(u64::MAX), Duration::MAX);
    }

    #[test]
    fn never_jumps_ends_immediately() {
        let mut jumps = ClockJumps::never();
        assert_eq!(
            jumps.poll_jump(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(None)
        );
        assert_eq!(ClockEpoch::new(1).next().get(), 2);
    }
}
