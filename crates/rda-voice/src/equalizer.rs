//! Bass, treble and other bands of a track: [`Equalizer`].

use std::f64::consts::{PI, SQRT_2};

/// The sample rate of the mix.
const RATE: f64 = 48_000.0;
/// The most a band is raised or lowered, in dB.
const GAIN_MAX: f32 = 24.0;
/// Where the shelves of [`Equalizer::bass`] and [`Equalizer::treble`] lie,
/// in Hz.
const BASS: f32 = 120.0;
const TREBLE: f32 = 6_000.0;

/// How a track sounds: raises or lowers parts of what can be heard, for
/// [`TrackHandle::set_equalizer`](crate::TrackHandle::set_equalizer) and
/// [`Queue::set_equalizer`](crate::Queue::set_equalizer).
///
/// Gains are in decibels: +6 doubles the amplitude, -6 halves it, 0 changes
/// nothing. They are limited to 24 either way. Raising a band makes the
/// track louder, and what gets too loud is clipped and sounds distorted; for
/// strong gains, lower the volume a little.
///
/// A track with an equalizer is always decoded and encoded again, also when
/// its input is Opus.
///
/// # Examples
///
/// ```
/// use rda_voice::Equalizer;
///
/// let bass_boost = Equalizer::new().bass(8.0);
/// let voice = Equalizer::new().bass(-6.0).band(2_500.0, 4.0);
/// assert!(!bass_boost.is_flat() && bass_boost != voice);
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Equalizer {
    bands: Vec<Band>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Band {
    kind: Kind,
    frequency: f32,
    gain: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Bass,
    Treble,
    Peak,
}

impl Equalizer {
    /// An equalizer that changes nothing.
    pub fn new() -> Self {
        Self::default()
    }

    /// Raises or lowers everything below about 120 Hz by `gain` dB.
    #[must_use]
    pub fn bass(self, gain: f32) -> Self {
        self.set(Kind::Bass, BASS, gain)
    }

    /// Raises or lowers everything above about 6 kHz by `gain` dB.
    #[must_use]
    pub fn treble(self, gain: f32) -> Self {
        self.set(Kind::Treble, TREBLE, gain)
    }

    /// Raises or lowers about an octave and a half around `frequency` (20 to
    /// 20,000 Hz) by `gain` dB. Call it again for more bands; the same
    /// frequency replaces the band.
    #[must_use]
    pub fn band(self, frequency: f32, gain: f32) -> Self {
        let frequency = if frequency.is_finite() {
            frequency.clamp(20.0, 20_000.0)
        } else {
            return self;
        };
        self.set(Kind::Peak, frequency, gain)
    }

    fn set(mut self, kind: Kind, frequency: f32, gain: f32) -> Self {
        let gain = if gain.is_finite() {
            gain.clamp(-GAIN_MAX, GAIN_MAX)
        } else {
            0.0
        };
        self.bands
            .retain(|band| band.kind != kind || band.frequency != frequency);
        if gain != 0.0 {
            self.bands.push(Band {
                kind,
                frequency,
                gain,
            });
        }
        self
    }

    /// Whether it changes nothing.
    pub fn is_flat(&self) -> bool {
        self.bands.is_empty()
    }

    /// The filters for a track; `None` when flat.
    pub(crate) fn filters(&self) -> Option<Filters> {
        (!self.is_flat()).then(|| Filters {
            filters: self.bands.iter().map(Filter::new).collect(),
        })
    }
}

/// The running filters of one track.
pub(crate) struct Filters {
    filters: Vec<Filter>,
}

/// A second-order filter with the coefficients of the well-known "Audio EQ
/// Cookbook" by Robert Bristow-Johnson, in transposed direct form II.
struct Filter {
    b: [f64; 3],
    a: [f64; 2],
    /// What it remembers of each channel.
    state: [[f64; 2]; 2],
}

impl Filter {
    fn new(band: &Band) -> Self {
        let amplitude = 10f64.powf(f64::from(band.gain) / 40.0);
        let turn = 2.0 * PI * f64::from(band.frequency) / RATE;
        let (sin, cos) = turn.sin_cos();
        let a = amplitude;
        let (b, a0, rest) = match band.kind {
            Kind::Peak => {
                // Q = 1.
                let alpha = sin / 2.0;
                (
                    [1.0 + alpha * a, -2.0 * cos, 1.0 - alpha * a],
                    1.0 + alpha / a,
                    [-2.0 * cos, 1.0 - alpha / a],
                )
            }
            Kind::Bass | Kind::Treble => {
                // Slope S = 1. The two shelves mirror each other.
                let alpha = sin / SQRT_2;
                let root = 2.0 * a.sqrt() * alpha;
                let sign = if band.kind == Kind::Bass { 1.0 } else { -1.0 };
                let (up, down) = (a + 1.0, a - 1.0);
                let cos = sign * cos;
                (
                    [
                        a * (up - down * cos + root),
                        sign * 2.0 * a * (down - up * cos),
                        a * (up - down * cos - root),
                    ],
                    up + down * cos + root,
                    [sign * -2.0 * (down + up * cos), up + down * cos - root],
                )
            }
        };
        Self {
            b: b.map(|value| value / a0),
            a: rest.map(|value| value / a0),
            state: [[0.0; 2]; 2],
        }
    }
}

impl Filters {
    /// Takes over what `old` remembers, so that changing a gain while the
    /// track plays does not click.
    pub(crate) fn continue_from(&mut self, old: &Self) {
        if self.filters.len() == old.filters.len() {
            for (new, old) in self.filters.iter_mut().zip(&old.filters) {
                new.state = old.state;
            }
        }
    }

    /// Filters interleaved stereo samples in place.
    pub(crate) fn run(&mut self, samples: &mut [f32]) {
        for filter in &mut self.filters {
            let ([b0, b1, b2], [a1, a2]) = (filter.b, filter.a);
            for pair in samples.as_chunks_mut::<2>().0 {
                for (sample, state) in pair.iter_mut().zip(&mut filter.state) {
                    let input = f64::from(*sample);
                    let output = b0 * input + state[0];
                    state[0] = b1 * input - a1 * output + state[1];
                    state[1] = b2 * input - a2 * output;
                    #[expect(clippy::cast_possible_truncation, reason = "the mix is in f32")]
                    {
                        *sample = output as f32;
                    }
                }
            }
            // In silence the state shrinks to numbers so small that the
            // processor calculates slowly with them; and a source that
            // hands out a broken sample must not silence the rest.
            for value in filter.state.iter_mut().flatten() {
                if !value.is_finite() || value.abs() < 1e-20 {
                    *value = 0.0;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How much louder, in dB, a tone of `frequency` is afterwards.
    fn gain(equalizer: &Equalizer, frequency: f64) -> f64 {
        let mut samples: Vec<f32> = (0..48_000)
            .flat_map(|at| {
                let value = 0.1 * (f64::from(at) * frequency * 2.0 * PI / RATE).sin();
                [value as f32; 2]
            })
            .collect();
        let loudness = |samples: &[f32]| {
            // Without the first half, in which the filter settles.
            let half = &samples[samples.len() / 2..];
            half.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>()
        };
        let before = loudness(&samples);
        let mut filters = equalizer.filters().unwrap();
        // In frames, like the mixer.
        for frame in samples.chunks_mut(1_920) {
            filters.run(frame);
        }
        10.0 * (loudness(&samples) / before).log10()
    }

    fn close(got: f64, want: f64) {
        assert!((got - want).abs() < 0.6, "{got} dB instead of {want} dB");
    }

    #[test]
    fn each_band_changes_its_part_of_the_sound() {
        let bass = Equalizer::new().bass(9.0);
        close(gain(&bass, 30.0), 9.0);
        close(gain(&bass, 2_000.0), 0.0);
        let treble = Equalizer::new().treble(-12.0);
        close(gain(&treble, 18_000.0), -12.0);
        close(gain(&treble, 300.0), 0.0);
        let band = Equalizer::new().band(1_000.0, 6.0);
        close(gain(&band, 1_000.0), 6.0);
        close(gain(&band, 60.0), 0.0);
        close(gain(&band, 15_000.0), 0.0);
        let both = Equalizer::new().bass(6.0).treble(6.0);
        close(gain(&both, 30.0), 6.0);
        close(gain(&both, 18_000.0), 6.0);
    }

    #[test]
    fn odd_values_are_harmless() {
        assert!(Equalizer::new().bass(0.0).band(f32::NAN, 3.0).is_flat());
        assert!(Equalizer::new().bass(5.0).bass(0.0).is_flat());
        assert!(Equalizer::new().bass(f32::INFINITY).is_flat());
        assert_eq!(Equalizer::new().bass(99.0), Equalizer::new().bass(24.0));
        let edges = Equalizer::new().band(1.0, 24.0).band(1e9, -24.0);
        let mut filters = edges.filters().unwrap();
        let mut samples = vec![1.0; 1_920];
        samples[0] = f32::NAN;
        filters.run(&mut samples);
        // The broken sample is gone with its frame.
        samples.fill(0.5);
        filters.run(&mut samples);
        assert!(samples.iter().all(|sample| sample.is_finite()));
    }
}
