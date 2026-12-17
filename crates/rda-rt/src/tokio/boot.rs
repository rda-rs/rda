//! The suspend-aware system clock behind [`RealClock::boot`](super::RealClock).
//!
//! | Platform        | Source                                                    |
//! |-----------------|-----------------------------------------------------------|
//! | Linux, Android  | `clock_gettime(CLOCK_BOOTTIME)`                           |
//! | Apple platforms | `clock_gettime(CLOCK_MONOTONIC)`, which counts sleep there |
//! | Windows         | `QueryPerformanceCounter` (through `std::time::Instant`)  |
//! | everything else | none: the caller falls back to the monotonic clock        |
//!
//! `std::time::Instant` is not enough on its own: it uses `CLOCK_MONOTONIC` on
//! Linux and `CLOCK_UPTIME_RAW` on Apple platforms, and both stop while the
//! system is suspended. On Windows it reads `QueryPerformanceCounter`, which
//! Microsoft documents as counting the time spent in standby, hibernate and
//! connected standby, so it is already the right clock there.

use std::time::Duration;

/// The first reading of the suspend-aware clock; later readings are measured
/// from it.
#[derive(Copy, Clone, Debug)]
pub(crate) struct BootOrigin(Reading);

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
type Reading = Duration;

#[cfg(windows)]
type Reading = std::time::Instant;

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    windows
)))]
type Reading = ();

impl BootOrigin {
    /// Reads the clock now.
    pub(crate) fn now() -> Self {
        Self(read())
    }

    /// The time since [`now`](Self::now) was called, including the time the
    /// system spent suspended, or `None` on platforms without such a clock.
    pub(crate) fn elapsed(&self) -> Option<Duration> {
        elapsed_since(self.0)
    }
}

/// The clock that counts suspend on this platform.
#[cfg(any(target_os = "linux", target_os = "android"))]
const CLOCK: rustix::time::ClockId = rustix::time::ClockId::Boottime;

/// The clock that counts suspend on this platform. On Apple platforms
/// `CLOCK_MONOTONIC` keeps counting while the system is asleep; it is
/// `CLOCK_UPTIME_RAW` that stops.
#[cfg(target_vendor = "apple")]
const CLOCK: rustix::time::ClockId = rustix::time::ClockId::Monotonic;

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
#[allow(clippy::disallowed_methods, reason = "the real clock implementation")]
fn read() -> Reading {
    let now = rustix::time::clock_gettime(CLOCK);
    // Both fields are non-negative for these clocks; clamp anyway rather than
    // trust a conversion.
    let seconds = u64::try_from(now.tv_sec).unwrap_or(0);
    let nanos = u32::try_from(now.tv_nsec).unwrap_or(0).min(999_999_999);
    Duration::new(seconds, nanos)
}

#[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
fn elapsed_since(origin: Reading) -> Option<Duration> {
    Some(read().saturating_sub(origin))
}

#[cfg(windows)]
#[allow(clippy::disallowed_methods, reason = "the real clock implementation")]
fn read() -> Reading {
    std::time::Instant::now()
}

#[cfg(windows)]
fn elapsed_since(origin: Reading) -> Option<Duration> {
    Some(read().saturating_duration_since(origin))
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    windows
)))]
fn read() -> Reading {}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_vendor = "apple",
    windows
)))]
fn elapsed_since((): Reading) -> Option<Duration> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        windows
    ))]
    fn the_platform_clock_is_available_and_never_goes_backwards() {
        let origin = BootOrigin::now();
        let mut previous = Duration::ZERO;
        for _ in 0..10_000 {
            let elapsed = origin
                .elapsed()
                .expect("a suspend-aware clock on this platform");
            assert!(elapsed >= previous, "{elapsed:?} < {previous:?}");
            previous = elapsed;
        }
    }
}
