//! Fixed-bucket histograms.

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};

/// The bucket bounds of histograms that measure durations, in seconds.
///
/// They reach from 5 ms to 5 minutes and include the points RDA's alerts
/// look at: 2 and 3 seconds (an interaction must be acknowledged within 3
/// seconds) and 60 seconds (a job that waited a minute past its time).
pub const DURATION_BUCKETS: &[f64] = &[
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 3.0, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0,
];

/// The bucket bounds of histograms that count things, such as queue depths
/// or attempts: powers of two from 1 to 1024.
pub const COUNT_BUCKETS: &[f64] = &[
    1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 256.0, 512.0, 1024.0,
];

/// A distribution of observed values in fixed buckets.
///
/// Each bucket counts the values up to its upper bound; values above the
/// last bound count only in the implicit `+Inf` bucket. No sample is kept,
/// so the memory a histogram uses does not grow with the number of values.
/// Observing is a few relaxed atomic operations and takes `&self`, so one
/// histogram can be shared between threads.
///
/// ```
/// use rda_base::metrics::{DURATION_BUCKETS, Histogram};
///
/// let latency = Histogram::new(DURATION_BUCKETS);
/// latency.observe(0.042);
/// latency.observe(7.0);
/// let snapshot = latency.snapshot();
/// assert_eq!(snapshot.count, 2);
/// assert_eq!(snapshot.cumulative[3], 1, "0.042 s is within the 0.05 s bucket");
/// ```
pub struct Histogram {
    bounds: &'static [f64],
    /// Values per bucket (not cumulative); one more than `bounds` for the
    /// values above the last bound.
    buckets: Box<[AtomicU64]>,
    count: AtomicU64,
    /// The sum of the values, as the bits of an `f64`.
    sum: AtomicU64,
}

impl Histogram {
    /// An empty histogram with the upper bucket bounds `bounds`, which must
    /// be sorted in increasing order (such as [`DURATION_BUCKETS`]).
    pub fn new(bounds: &'static [f64]) -> Self {
        debug_assert!(
            bounds.windows(2).all(|pair| pair[0] < pair[1]),
            "bucket bounds must increase"
        );
        Self {
            bounds,
            buckets: (0..=bounds.len()).map(|_| AtomicU64::new(0)).collect(),
            count: AtomicU64::new(0),
            sum: AtomicU64::new(0f64.to_bits()),
        }
    }

    /// Records `value`. A `NaN` is ignored, as it fits no bucket.
    pub fn observe(&self, value: f64) {
        if value.is_nan() {
            return;
        }
        let index = self.bounds.partition_point(|&bound| bound < value);
        self.buckets[index].fetch_add(1, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
        // Adding to an f64 has no atomic instruction; retry until no other
        // thread changed the sum in between.
        let mut current = self.sum.load(Ordering::Relaxed);
        loop {
            let next = (f64::from_bits(current) + value).to_bits();
            match self.sum.compare_exchange_weak(
                current,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }

    /// The upper bucket bounds.
    pub fn bounds(&self) -> &'static [f64] {
        self.bounds
    }

    /// The current counts and sum.
    ///
    /// Taken while other threads observe, the parts may be a few values
    /// apart (the count may already include a value whose bucket does not
    /// yet), which a scrape tolerates; each part only grows.
    pub fn snapshot(&self) -> HistogramSnapshot {
        let mut total = 0;
        let cumulative = self.buckets[..self.bounds.len()]
            .iter()
            .map(|bucket| {
                total += bucket.load(Ordering::Relaxed);
                total
            })
            .collect();
        HistogramSnapshot {
            bounds: self.bounds,
            cumulative,
            count: self.count.load(Ordering::Relaxed),
            sum: f64::from_bits(self.sum.load(Ordering::Relaxed)),
        }
    }
}

impl fmt::Debug for Histogram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let snapshot = self.snapshot();
        f.debug_struct("Histogram")
            .field("count", &snapshot.count)
            .field("sum", &snapshot.sum)
            .finish_non_exhaustive()
    }
}

/// The state of a [`Histogram`] at one moment, from
/// [`Histogram::snapshot`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct HistogramSnapshot {
    /// The upper bucket bounds.
    pub bounds: &'static [f64],
    /// For each bound, how many values were at or below it (cumulative,
    /// as Prometheus buckets are). The `+Inf` bucket is [`count`](Self::count).
    pub cumulative: Vec<u64>,
    /// How many values were observed.
    pub count: u64,
    /// The sum of the observed values.
    pub sum: f64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_land_in_the_first_bucket_that_holds_them() {
        let histogram = Histogram::new(&[1.0, 2.0, 5.0]);
        for value in [0.5, 1.0, 1.5, 5.0, 9.0, f64::NAN] {
            histogram.observe(value);
        }
        let snapshot = histogram.snapshot();
        assert_eq!(snapshot.cumulative, [2, 3, 4], "a bound is inclusive");
        assert_eq!(snapshot.count, 5, "NaN is ignored");
        assert!((snapshot.sum - 17.0).abs() < 1e-9);
    }

    #[test]
    fn default_buckets_increase() {
        for bounds in [DURATION_BUCKETS, COUNT_BUCKETS] {
            assert!(bounds.windows(2).all(|pair| pair[0] < pair[1]));
        }
    }
}
