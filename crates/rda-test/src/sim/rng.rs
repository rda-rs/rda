//! [`SimRng`]: a small seeded pseudo-random number generator.

use std::time::Duration;

/// A seeded pseudo-random number generator for reproducible tests.
///
/// It is SplitMix64: a 64-bit state that moves by a fixed odd constant on
/// every call, followed by a mixing function. The same seed always gives
/// the same sequence, on every platform and in every release of this
/// crate, so a seed printed by a failing test reproduces the run.
///
/// **Not cryptographic.** The output is easy to predict from a few values;
/// never use it for tokens, keys, nonces or anything secret.
///
/// [`Sim`](super::Sim) owns one and draws its fault decisions from it; use
/// a standalone `SimRng` to generate test data of your own (random event
/// orders, payload sizes) from the same seed.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use rda_test::sim::SimRng;
///
/// let mut a = SimRng::new(42);
/// let mut b = SimRng::new(42);
/// assert_eq!(a.next_u64(), b.next_u64());
///
/// let roll = a.below(6);
/// assert!(roll < 6);
///
/// let wait = a.duration_between(Duration::from_millis(10), Duration::from_millis(20));
/// assert!((10..=20).contains(&wait.as_millis()));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimRng {
    state: u64,
}

impl SimRng {
    /// A generator whose sequence is fixed by `seed`. Every `u64` is a
    /// valid seed, including `0`.
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    /// The next 64 random bits.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..bound`, every value equally likely.
    ///
    /// Values from the top of the 64-bit range that would make small
    /// results more likely are drawn again, so this may use more than one
    /// value of the sequence.
    ///
    /// # Panics
    ///
    /// When `bound` is `0`.
    pub fn below(&mut self, bound: u64) -> u64 {
        assert!(bound > 0, "SimRng::below needs a bound above 0");
        // The largest multiple of `bound` that fits; values at or above it
        // would favour the low remainders.
        let zone = u64::MAX - (u64::MAX - bound + 1) % bound;
        loop {
            let value = self.next_u64();
            if value <= zone {
                return value % bound;
            }
        }
    }

    /// `true` with a probability of `per_mille / 1000`: never for `0`,
    /// always for `1000` or more.
    ///
    /// It draws one value even when the answer is certain, so changing a
    /// probability does not shift the rest of the sequence.
    pub fn chance(&mut self, per_mille: u16) -> bool {
        self.below(1000) < u64::from(per_mille)
    }

    /// A duration from `min` to `max` inclusive, in whole milliseconds.
    ///
    /// `max` below `min` is treated as `min`. Durations above about 584
    /// million years are cut to that.
    pub fn duration_between(&mut self, min: Duration, max: Duration) -> Duration {
        let min = millis(min);
        let max = millis(max).max(min);
        let span = max - min;
        let offset = if span == u64::MAX {
            self.next_u64()
        } else {
            self.below(span + 1)
        };
        Duration::from_millis(min + offset)
    }
}

/// `duration` in whole milliseconds, saturating.
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_reference_splitmix64_sequence() {
        // Published SplitMix64 outputs for seed 0.
        let mut rng = SimRng::new(0);
        assert_eq!(rng.next_u64(), 0xE220_A839_7B1D_CDAF);
        assert_eq!(rng.next_u64(), 0x6E78_9E6A_A1B9_65F4);
        assert_eq!(rng.next_u64(), 0x06C4_5D18_8009_454F);
    }

    #[test]
    fn below_stays_in_range_and_covers_it() {
        let mut rng = SimRng::new(7);
        let mut seen = [false; 6];
        for _ in 0..1000 {
            let value = rng.below(6);
            seen[usize::try_from(value).unwrap()] = true;
        }
        assert!(seen.iter().all(|seen| *seen));
        assert_eq!(rng.below(1), 0);
        let _ = rng.below(u64::MAX);
    }

    #[test]
    fn chance_extremes_are_certain() {
        let mut rng = SimRng::new(3);
        for _ in 0..100 {
            assert!(!rng.chance(0));
            assert!(rng.chance(1000));
        }
    }

    #[test]
    fn duration_between_handles_equal_and_reversed_bounds() {
        let mut rng = SimRng::new(9);
        let ten = Duration::from_millis(10);
        assert_eq!(rng.duration_between(ten, ten), ten);
        assert_eq!(rng.duration_between(ten, Duration::ZERO), ten);
        let _ = rng.duration_between(Duration::ZERO, Duration::MAX);
    }
}
