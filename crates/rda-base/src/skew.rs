//! Clock skew: how far the local wall clock is from Discord's.
//!
//! Every Discord snowflake ID carries its creation time, taken from
//! Discord's clock. Comparing it with the local wall time at which the event
//! carrying it arrived gives `received_wall - created_at`: the local clock's
//! offset from Discord plus the one-way delivery latency. The smallest of
//! these differences over a recent window is the best available estimate of
//! the offset, because delivery latency is never negative: the estimate
//! includes the minimum latency, so ages computed with it are never
//! understated.
//!
//! [`SkewEstimator`] keeps that sliding minimum. It is pure logic: it never
//! reads a clock itself; the caller passes the monotonic receipt instant and
//! the two wall times of every sample, and the current monotonic instant
//! when reading the estimate. That makes it deterministic and testable
//! without a runtime.
//!
//! The rules:
//!
//! - The estimate is the minimum of the samples received in the last
//!   [`SKEW_WINDOW`] (5 minutes), measured back from the newest sample.
//! - It is *fresh* while the newest sample is at most [`SKEW_STALENESS`]
//!   (10 minutes) old, and *valid* when it is fresh and its magnitude is at
//!   most [`SKEW_LIMIT`] (2 seconds). An invalid estimate means "do not
//!   correct with it"; it never means an event should be dropped.
//! - The first time the estimate's magnitude goes over [`SKEW_LIMIT`],
//!   [`SkewEstimator::record`] returns a [`SkewWarning`] to log. Later
//!   crossings return nothing, so the warning appears once per estimator.
//!
//! Only samples from *live* events should be recorded: events Discord
//! replays after a resume are old by design and say nothing about the clock.
//!
//! # Examples
//!
//! ```
//! use rda_base::skew::{ClockSkew, SkewEstimator};
//! use rda_base::time::{Mono, Wall, secs};
//!
//! let mut skew = SkewEstimator::new();
//! let received = Mono::ZERO + secs(1);
//! // An event created at Discord's 10.000 s arrived at local 10.150 s, a
//! // second one created at 11.000 s arrived at local 11.120 s.
//! skew.record(received, Wall::from_unix_millis(10_150), Wall::from_unix_millis(10_000));
//! skew.record(received + secs(1), Wall::from_unix_millis(11_120), Wall::from_unix_millis(11_000));
//! assert_eq!(skew.valid(received + secs(2)), Some(ClockSkew::from_millis(120)));
//! ```

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use crate::time::{Mono, Wall, mins, secs};

/// How far back the sliding minimum reaches, measured from the newest
/// sample: 5 minutes.
pub const SKEW_WINDOW: Duration = mins(5);

/// How long after the newest sample the estimate is still used: 10 minutes.
pub const SKEW_STALENESS: Duration = mins(10);

/// The largest skew magnitude that is still trusted for corrections: 2
/// seconds. A larger skew means the system clock is wrong (no NTP), and
/// [`SkewEstimator::record`] reports it once with a [`SkewWarning`].
pub const SKEW_LIMIT: Duration = secs(2);

/// [`SKEW_LIMIT`] in milliseconds.
const LIMIT_MILLIS: u64 = SKEW_LIMIT.as_secs() * 1000;

/// How far the estimate may stray beyond what an HTTP `Date` reading
/// allows before [`ClockSkew::agrees_with_date`] calls it inconsistent: 1
/// second, room for the travel time of events and responses.
pub const DATE_TOLERANCE: Duration = secs(1);

/// [`DATE_TOLERANCE`] in milliseconds.
const DATE_TOLERANCE_MILLIS: i64 = 1000;

/// The resolution of the HTTP `Date` header, in milliseconds: whole
/// seconds, cut down.
const DATE_RESOLUTION_MILLIS: i64 = 1000;

/// The width of one bucket of the sliding window, in nanoseconds (10 s).
/// Samples are kept as one minimum per bucket, so memory stays bounded
/// however many events arrive; the window's edge is therefore accurate to
/// one bucket.
const BUCKET_NANOS: u64 = 10_000_000_000;

/// How many buckets make up [`SKEW_WINDOW`].
const BUCKETS: u64 = SKEW_WINDOW.as_secs() * 1_000_000_000 / BUCKET_NANOS;

/// A signed clock skew in milliseconds: `received_wall - created_at`.
///
/// Positive when the local clock is ahead of Discord's (or events take that
/// long to arrive), negative when it is behind. It includes the minimum
/// delivery latency, so it slightly overstates a positive offset and
/// understates a negative one.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClockSkew(i64);

impl ClockSkew {
    /// A skew of `millis` milliseconds (positive: the local clock is ahead).
    pub const fn from_millis(millis: i64) -> Self {
        Self(millis)
    }

    /// The skew in milliseconds (positive: the local clock is ahead).
    pub const fn as_millis(self) -> i64 {
        self.0
    }

    /// The skew in seconds, the unit of the `clock_skew_seconds` metric
    /// ([`CLOCK_SKEW_SECONDS`](crate::metrics::CLOCK_SKEW_SECONDS)).
    pub fn as_secs_f64(self) -> f64 {
        // Skews are far below 2^52 ms, so the conversion is exact.
        self.0 as f64 / 1000.0
    }

    /// The skew's magnitude, without its sign.
    pub const fn magnitude(self) -> Duration {
        Duration::from_millis(self.0.unsigned_abs())
    }

    /// Whether the magnitude is at most [`SKEW_LIMIT`], so corrections may
    /// use it.
    pub const fn is_within_limit(self) -> bool {
        self.0.unsigned_abs() <= LIMIT_MILLIS
    }

    /// How long ago, by Discord's clock, something created at `created_at`
    /// was when it arrived at local wall time `received_wall`, corrected
    /// for this skew: `received_wall - created_at - skew`, or zero if that
    /// is negative.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_base::skew::ClockSkew;
    /// use rda_base::time::{Wall, ms};
    ///
    /// let skew = ClockSkew::from_millis(100);
    /// let created = Wall::from_unix_millis(5_000);
    /// assert_eq!(skew.age_at_receipt(Wall::from_unix_millis(6_100), created), ms(1_000));
    /// // Never negative.
    /// assert_eq!(skew.age_at_receipt(Wall::from_unix_millis(5_050), created), ms(0));
    /// ```
    pub fn age_at_receipt(self, received_wall: Wall, created_at: Wall) -> Duration {
        let age = received_wall
            .as_unix_millis()
            .saturating_sub(created_at.as_unix_millis())
            .saturating_sub(self.0);
        Duration::from_millis(u64::try_from(age).unwrap_or(0))
    }

    /// Whether this estimate is consistent with `date_skew`, the smallest
    /// `received_wall - date` over recent responses, where `date` is the
    /// HTTP `Date` header Discord sent.
    ///
    /// The header holds Discord's time cut down to whole seconds, so with
    /// the local clock `offset` ahead of Discord's, `date_skew` lies
    /// between `offset` and `offset` plus one second plus a response's
    /// travel time. The estimate is `offset` plus the shortest event
    /// travel time. The two agree when the estimate is at most
    /// [`DATE_TOLERANCE`] above `date_skew` and at most one second plus
    /// that tolerance below it; outside that range one of the clocks
    /// misled, and the estimate should not correct deadlines.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_base::skew::ClockSkew;
    ///
    /// let date = ClockSkew::from_millis(700); // a Date reading
    /// assert!(ClockSkew::from_millis(150).agrees_with_date(date));
    /// assert!(!ClockSkew::from_millis(-2_000).agrees_with_date(date));
    /// assert!(!ClockSkew::from_millis(2_000).agrees_with_date(date));
    /// ```
    pub fn agrees_with_date(self, date_skew: ClockSkew) -> bool {
        let lowest = date_skew
            .0
            .saturating_sub(DATE_RESOLUTION_MILLIS)
            .saturating_sub(DATE_TOLERANCE_MILLIS);
        let highest = date_skew.0.saturating_add(DATE_TOLERANCE_MILLIS);
        (lowest..=highest).contains(&self.0)
    }
}

impl fmt::Display for ClockSkew {
    /// Formats the skew in seconds with millisecond precision and a sign,
    /// such as `+3.250 s`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { '-' } else { '+' };
        let magnitude = self.0.unsigned_abs();
        write!(f, "{sign}{}.{:03} s", magnitude / 1000, magnitude % 1000)
    }
}

/// The one-time report that the local clock is off from Discord's by more
/// than [`SKEW_LIMIT`], from [`SkewEstimator::record`].
///
/// Its [`Display`](fmt::Display) text is the message to log at WARN level,
/// for example `system clock is off from Discord by +3.250 s; enable NTP`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SkewWarning {
    /// The estimate that crossed the limit.
    pub skew: ClockSkew,
}

impl fmt::Display for SkewWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "system clock is off from Discord by {}; enable NTP",
            self.skew
        )
    }
}

/// The sliding-minimum clock skew estimator. See the [module
/// docs](self) for the rules.
///
/// It is plain data with `&mut self` updates: share it behind a lock.
/// Memory is bounded (one entry per 10 seconds of the window).
#[derive(Clone, Debug, Default)]
pub struct SkewEstimator {
    /// One `(bucket index, minimum skew in ms)` per bucket with samples,
    /// oldest first. The bucket index is the receipt instant divided by
    /// the bucket width (10 s).
    buckets: VecDeque<(u64, i64)>,
    /// When the newest sample was received.
    newest: Option<Mono>,
    /// Whether the over-the-limit warning was already returned.
    warned: bool,
}

impl SkewEstimator {
    /// An estimator with no samples: [`estimate`](Self::estimate) is `None`
    /// until the first [`record`](Self::record).
    pub fn new() -> Self {
        Self::default()
    }

    /// Records one sample: an event that carries a snowflake created at
    /// `created_at` (Discord's clock) was received at monotonic instant
    /// `received` and local wall time `received_wall`.
    ///
    /// Samples received more than [`SKEW_WINDOW`] before the newest one are
    /// forgotten. A sample older than the newest one is still counted in
    /// the bucket it belongs to, if that bucket is still in the window.
    ///
    /// Returns a [`SkewWarning`] the first time the estimate's magnitude
    /// goes over [`SKEW_LIMIT`]; log it at WARN level. Every later call
    /// returns `None`, whatever the estimate does.
    pub fn record(
        &mut self,
        received: Mono,
        received_wall: Wall,
        created_at: Wall,
    ) -> Option<SkewWarning> {
        let skew = received_wall
            .as_unix_millis()
            .saturating_sub(created_at.as_unix_millis());
        let bucket = bucket_of(received);
        let newest = self.newest.map_or(received, |newest| newest.max(received));
        self.newest = Some(newest);
        let oldest_kept = bucket_of(newest).saturating_sub(BUCKETS - 1);
        if bucket >= oldest_kept {
            // Buckets stay sorted; samples nearly always land in the last.
            match self.buckets.iter().rposition(|(index, _)| *index <= bucket) {
                Some(at) if self.buckets[at].0 == bucket => {
                    let slot = &mut self.buckets[at].1;
                    *slot = (*slot).min(skew);
                }
                Some(at) => self.buckets.insert(at + 1, (bucket, skew)),
                None => self.buckets.push_front((bucket, skew)),
            }
        }
        while self
            .buckets
            .front()
            .is_some_and(|(index, _)| *index < oldest_kept)
        {
            self.buckets.pop_front();
        }
        let estimate = self.minimum()?;
        if self.warned || estimate.is_within_limit() {
            return None;
        }
        self.warned = true;
        Some(SkewWarning { skew: estimate })
    }

    /// The current estimate at monotonic instant `now`, whether or not it is
    /// within [`SKEW_LIMIT`]: the value of the `clock_skew_seconds` metric.
    /// `None` before the first sample and once the newest sample is more
    /// than [`SKEW_STALENESS`] old.
    pub fn estimate(&self, now: Mono) -> Option<ClockSkew> {
        let newest = self.newest?;
        if now.saturating_duration_since(newest) > SKEW_STALENESS {
            return None;
        }
        self.minimum()
    }

    /// The estimate at `now` if it may be used for corrections: fresh (see
    /// [`estimate`](Self::estimate)) and at most [`SKEW_LIMIT`] in
    /// magnitude. `None` means "do not correct", never "drop the event".
    pub fn valid(&self, now: Mono) -> Option<ClockSkew> {
        self.estimate(now).filter(|skew| skew.is_within_limit())
    }

    /// Whether [`record`](Self::record) already returned its one
    /// [`SkewWarning`].
    pub fn warned(&self) -> bool {
        self.warned
    }

    /// The minimum over the kept buckets, ignoring staleness.
    fn minimum(&self) -> Option<ClockSkew> {
        self.buckets
            .iter()
            .map(|(_, skew)| *skew)
            .min()
            .map(ClockSkew::from_millis)
    }
}

/// The window bucket an instant falls in.
fn bucket_of(instant: Mono) -> u64 {
    instant.as_nanos() / BUCKET_NANOS
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::ms;

    fn wall(ms: i64) -> Wall {
        Wall::from_unix_millis(ms)
    }

    /// Records a sample received at `at` (from origin) with skew `skew_ms`.
    fn sample(estimator: &mut SkewEstimator, at: Duration, skew_ms: i64) -> Option<SkewWarning> {
        let created = 1_700_000_000_000 + i64::try_from(at.as_millis()).unwrap();
        estimator.record(Mono::ZERO + at, wall(created + skew_ms), wall(created))
    }

    #[test]
    fn empty_estimator_has_no_estimate() {
        let estimator = SkewEstimator::new();
        assert_eq!(estimator.estimate(Mono::ZERO), None);
        assert_eq!(estimator.valid(Mono::ZERO + secs(1)), None);
        assert!(!estimator.warned());
    }

    #[test]
    fn estimate_is_the_minimum_of_the_window() {
        let mut estimator = SkewEstimator::new();
        sample(&mut estimator, secs(1), 300);
        sample(&mut estimator, secs(2), 120);
        sample(&mut estimator, secs(40), 450);
        assert_eq!(
            estimator.valid(Mono::ZERO + secs(41)),
            Some(ClockSkew::from_millis(120))
        );
    }

    #[test]
    fn old_samples_slide_out_of_the_window() {
        let mut estimator = SkewEstimator::new();
        sample(&mut estimator, secs(1), 50);
        sample(&mut estimator, secs(200), 400);
        assert_eq!(
            estimator.estimate(Mono::ZERO + secs(200)),
            Some(ClockSkew::from_millis(50))
        );
        // Five minutes (plus one bucket) after the first sample, a new one
        // pushes it out.
        sample(&mut estimator, secs(320), 600);
        assert_eq!(
            estimator.estimate(Mono::ZERO + secs(320)),
            Some(ClockSkew::from_millis(400))
        );
    }

    #[test]
    fn a_late_sample_lands_in_its_bucket_or_is_dropped() {
        let mut estimator = SkewEstimator::new();
        sample(&mut estimator, secs(100), 500);
        // Received earlier than the newest but within the window.
        sample(&mut estimator, secs(50), 200);
        assert_eq!(
            estimator.estimate(Mono::ZERO + secs(100)),
            Some(ClockSkew::from_millis(200))
        );
        sample(&mut estimator, secs(500), 900);
        // Older than the window measured from the newest: ignored.
        sample(&mut estimator, secs(100), 10);
        assert_eq!(
            estimator.estimate(Mono::ZERO + secs(500)),
            Some(ClockSkew::from_millis(900))
        );
    }

    #[test]
    fn estimate_goes_stale_ten_minutes_after_the_newest_sample() {
        let mut estimator = SkewEstimator::new();
        sample(&mut estimator, secs(10), 80);
        let newest = Mono::ZERO + secs(10);
        assert_eq!(
            estimator.valid(newest + SKEW_STALENESS),
            Some(ClockSkew::from_millis(80))
        );
        assert_eq!(estimator.valid(newest + SKEW_STALENESS + ms(1)), None);
        assert_eq!(estimator.estimate(newest + SKEW_STALENESS + ms(1)), None);
        // A new sample makes it fresh again.
        sample(&mut estimator, secs(1000), 90);
        assert_eq!(
            estimator.valid(Mono::ZERO + secs(1000)),
            Some(ClockSkew::from_millis(90))
        );
    }

    #[test]
    fn validity_bounds_are_inclusive_and_signed() {
        for (skew, valid) in [(2000, true), (-2000, true), (2001, false), (-2001, false)] {
            let mut estimator = SkewEstimator::new();
            sample(&mut estimator, secs(1), skew);
            let now = Mono::ZERO + secs(1);
            assert_eq!(estimator.estimate(now), Some(ClockSkew::from_millis(skew)));
            assert_eq!(estimator.valid(now).is_some(), valid, "skew {skew}");
        }
    }

    #[test]
    fn negative_skew_is_kept_and_corrects_ages_upwards() {
        let mut estimator = SkewEstimator::new();
        // The local clock is 700 ms behind Discord's.
        sample(&mut estimator, secs(1), -700);
        sample(&mut estimator, secs(2), -650);
        let skew = estimator.valid(Mono::ZERO + secs(2)).unwrap();
        assert_eq!(skew, ClockSkew::from_millis(-700));
        // Arrived "200 ms before it was created" by the local clock: really
        // 500 ms old.
        assert_eq!(skew.age_at_receipt(wall(9_800), wall(10_000)), ms(500));
        assert_eq!(skew.to_string(), "-0.700 s");
    }

    #[test]
    fn warns_once_when_the_limit_is_crossed() {
        let mut estimator = SkewEstimator::new();
        assert_eq!(sample(&mut estimator, secs(1), 1500), None);
        // The minimum is still 1.5 s.
        assert_eq!(sample(&mut estimator, secs(2), 3000), None);
        let mut estimator = SkewEstimator::new();
        let warning = sample(&mut estimator, secs(1), 3250).expect("a warning");
        assert_eq!(warning.skew, ClockSkew::from_millis(3250));
        assert_eq!(
            warning.to_string(),
            "system clock is off from Discord by +3.250 s; enable NTP"
        );
        assert!(estimator.warned());
        assert_eq!(sample(&mut estimator, secs(2), 4000), None);
        assert_eq!(sample(&mut estimator, secs(3), -5000), None);
    }

    #[test]
    fn memory_stays_bounded() {
        let mut estimator = SkewEstimator::new();
        for step in 0..100_000u64 {
            sample(&mut estimator, ms(step * 37), 100);
        }
        assert!(estimator.buckets.len() <= usize::try_from(BUCKETS).unwrap());
    }

    #[test]
    fn display_and_conversions() {
        let skew = ClockSkew::from_millis(1234);
        assert_eq!(skew.to_string(), "+1.234 s");
        assert_eq!(skew.magnitude(), ms(1234));
        assert!((skew.as_secs_f64() - 1.234).abs() < 1e-9);
        assert_eq!(ClockSkew::from_millis(-5).magnitude(), ms(5));
    }

    #[test]
    fn a_date_reading_bounds_the_estimate() {
        let date = ClockSkew::from_millis(3_400);
        // Between the date skew minus a second and the tolerance, and the
        // date skew plus the tolerance.
        for agreeing in [1_400, 2_400, 3_400, 4_400] {
            assert!(
                ClockSkew::from_millis(agreeing).agrees_with_date(date),
                "{agreeing}"
            );
        }
        for disagreeing in [1_399, 4_401, -3_400] {
            assert!(
                !ClockSkew::from_millis(disagreeing).agrees_with_date(date),
                "{disagreeing}"
            );
        }
    }
}
