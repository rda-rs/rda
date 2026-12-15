//! A latency histogram with fixed memory: log-linear buckets with at most
//! 1.6% relative error, so millions of samples cost a few kilobytes.

use std::time::Duration;

/// Sub-buckets per power of two (above 128 ns).
const SUB_BUCKETS: u64 = 64;
/// Values below this have a bucket each.
const LINEAR: u64 = 2 * SUB_BUCKETS;
/// Enough buckets for every `u64`.
const BUCKETS: usize = 58 * SUB_BUCKETS as usize + LINEAR as usize;

/// Counts durations (in nanoseconds) and answers percentiles.
#[derive(Clone, Debug)]
pub struct Histogram {
    counts: Vec<u64>,
    total: u64,
    max: u64,
    sum: u128,
}

impl Default for Histogram {
    fn default() -> Self {
        Self::new()
    }
}

impl Histogram {
    /// An empty histogram.
    pub fn new() -> Self {
        Self {
            counts: vec![0; BUCKETS],
            total: 0,
            max: 0,
            sum: 0,
        }
    }

    /// Adds one sample.
    pub fn record(&mut self, value: Duration) {
        let nanos = u64::try_from(value.as_nanos()).unwrap_or(u64::MAX);
        self.counts[index(nanos)] += 1;
        self.total += 1;
        self.max = self.max.max(nanos);
        self.sum += u128::from(nanos);
    }

    /// How many samples were added.
    pub fn count(&self) -> u64 {
        self.total
    }

    /// The largest sample.
    pub fn max(&self) -> Duration {
        Duration::from_nanos(self.max)
    }

    /// The mean of the samples.
    pub fn mean(&self) -> Duration {
        if self.total == 0 {
            return Duration::ZERO;
        }
        Duration::from_nanos(u64::try_from(self.sum / u128::from(self.total)).unwrap_or(u64::MAX))
    }

    /// The sample at `quantile` (`0.5` is the median, `0.99` the 99th
    /// percentile), within 1.6%; zero when empty.
    pub fn quantile(&self, quantile: f64) -> Duration {
        if self.total == 0 {
            return Duration::ZERO;
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let rank = ((quantile.clamp(0.0, 1.0) * self.total as f64).ceil() as u64).max(1);
        let mut seen = 0;
        for (bucket, &count) in self.counts.iter().enumerate() {
            seen += count;
            if seen >= rank {
                return Duration::from_nanos(upper(bucket).min(self.max));
            }
        }
        self.max()
    }

    /// Median, 99th percentile and maximum as JSON, in microseconds.
    pub fn to_json(&self) -> serde_json::Value {
        let micros = |d: Duration| d.as_secs_f64() * 1e6;
        serde_json::json!({
            "count": self.total,
            "mean_us": micros(self.mean()),
            "p50_us": micros(self.quantile(0.5)),
            "p99_us": micros(self.quantile(0.99)),
            "p999_us": micros(self.quantile(0.999)),
            "max_us": micros(self.max()),
        })
    }
}

fn index(value: u64) -> usize {
    if value < LINEAR {
        return usize::try_from(value).unwrap_or(0);
    }
    let top = 63 - value.leading_zeros();
    let shift = top - 6;
    let mantissa = value >> shift;
    usize::try_from(u64::from(shift) * SUB_BUCKETS + mantissa).unwrap_or(BUCKETS - 1)
}

/// The largest value in `bucket`.
fn upper(bucket: usize) -> u64 {
    let bucket = bucket as u64;
    if bucket < LINEAR {
        return bucket;
    }
    let shift = bucket / SUB_BUCKETS - 1;
    let mantissa = bucket - shift * SUB_BUCKETS;
    let top = (u128::from(mantissa) + 1) << shift;
    u64::try_from(top - 1).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_are_contiguous_and_tight() {
        for value in (0..100_000).chain([u64::MAX / 3, u64::MAX]) {
            let bucket = index(value);
            assert!(upper(bucket) >= value, "{value}");
            if bucket > 0 {
                assert!(upper(bucket - 1) < value, "{value}");
            }
            let error = (upper(bucket) - value) as f64 / value.max(1) as f64;
            assert!(error <= 1.0 / 64.0, "{value}: {error}");
        }
    }

    #[test]
    fn quantiles() {
        let mut histogram = Histogram::new();
        assert_eq!(histogram.quantile(0.5), Duration::ZERO);
        for micros in 1..=1000 {
            histogram.record(Duration::from_micros(micros));
        }
        let near = |d: Duration, micros: u64| {
            let expected = micros as f64;
            ((d.as_nanos() as f64 / 1000.0) - expected).abs() <= expected / 64.0
        };
        assert!(near(histogram.quantile(0.5), 500));
        assert!(near(histogram.quantile(0.99), 990));
        assert_eq!(histogram.quantile(1.0), Duration::from_micros(1000));
        assert_eq!(histogram.max(), Duration::from_micros(1000));
        assert_eq!(histogram.count(), 1000);
        assert!(near(histogram.mean(), 500));
    }
}
