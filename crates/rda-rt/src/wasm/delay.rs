//! How long one `setTimeout` may wait.

use std::time::Duration;

/// The longest delay of one timer, in milliseconds.
///
/// The delay has to fit a signed 32-bit number. Node.js turns a longer
/// one into 1 ms, so a sleep that should last for months would wake its task
/// all the time and keep the process from ending.
// Seen in Node.js 24: `setTimeout` with a longer delay prints
// "TimeoutOverflowWarning ... Timeout duration was set to 1" and fires at once.
const MAX_MILLIS: f64 = 2_147_483_647.0;

/// The delay to give `setTimeout` for a sleep that has `remaining` left:
/// rounded up, so the timer never fires before the deadline, and at most
/// [`MAX_MILLIS`]. The sleep arms another timer when one ends early.
pub(super) fn timer_millis(remaining: Duration) -> f64 {
    (remaining.as_secs_f64() * 1000.0).ceil().min(MAX_MILLIS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_are_rounded_up_and_fit_a_timer() {
        assert_eq!(timer_millis(Duration::ZERO), 0.0);
        assert_eq!(timer_millis(Duration::from_micros(1)), 1.0);
        assert_eq!(timer_millis(Duration::from_millis(1500)), 1500.0);
        let month = Duration::from_secs(30 * 24 * 3600);
        assert_eq!(timer_millis(month), MAX_MILLIS);
        // The rate limiter sleeps this long while it has nothing to do.
        assert_eq!(timer_millis(Duration::from_nanos(u64::MAX)), MAX_MILLIS);
        assert_eq!(timer_millis(Duration::MAX), f64::from(i32::MAX));
    }
}
