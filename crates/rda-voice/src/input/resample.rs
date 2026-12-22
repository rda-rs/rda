//! Changes the sample rate of decoded audio to the 48 kHz of the mix.

/// Samples per second of the mix.
// discord: discord-api-docs developers/topics/voice-connections.mdx,
// "Transport Encryption and Sending Voice": Opus, two channels, 48 kHz.
const TARGET: u32 = 48_000;
/// Input frames on each side of an output frame that shape it, at rates up
/// to 48 kHz. Higher rates use proportionally more.
const REACH: usize = 24;
/// Kernels kept for the positions between two input frames. Common rates
/// need fewer (44.1 kHz: 160) and are exact; others round to the nearest.
const MAX_PHASES: u64 = 2048;
/// The pass band, as a part of the lower of the two rates' bands. The rest
/// is the filter's slope: frequencies above it would fold back.
const PASS_BAND: f64 = 0.92;

/// A windowed-sinc resampler for interleaved stereo.
///
/// An output frame lies between two input frames; its value is the sum of
/// the input frames around it, weighted by a kernel made for that position.
/// The positions repeat, so the kernels are computed once.
pub(super) struct Resampler {
    /// The rates' ratio in lowest terms: `up` output frames per `down`
    /// input frames.
    up: u64,
    down: u64,
    phases: u64,
    /// Input frames per kernel.
    taps: usize,
    /// `phases` kernels of `taps` weights.
    kernels: Vec<f32>,
    /// Input still needed, interleaved.
    input: Vec<f32>,
    /// The next output frame's place in `input`, in `1 / up` input frames.
    at: u64,
}

fn greatest_common_divisor(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

impl Resampler {
    /// A resampler from `rate` (not 0) to 48 kHz.
    pub(super) fn new(rate: u32) -> Self {
        let divisor = greatest_common_divisor(TARGET, rate);
        let up = u64::from(TARGET / divisor);
        let phases = up.min(MAX_PHASES);
        // Going down, the kernel is stretched, so that it also removes what
        // 48 kHz cannot hold.
        let stretch = (f64::from(rate) / f64::from(TARGET)).max(1.0);
        let reach = (REACH as f64 * stretch).ceil() as usize;
        let taps = 2 * reach;
        let band = PASS_BAND / stretch;
        let mut kernels = Vec::with_capacity(taps * phases as usize);
        for phase in 0..phases {
            let offset = phase as f64 / phases as f64;
            let kernel: Vec<f64> = (0..taps)
                .map(|tap| {
                    let x = tap as f64 - (reach - 1) as f64 - offset;
                    sinc(x * band) * window(x / reach as f64)
                })
                .collect();
            // Every kernel passes a constant signal unchanged.
            let sum: f64 = kernel.iter().sum();
            kernels.extend(kernel.iter().map(|weight| (weight / sum) as f32));
        }
        let mut resampler = Self {
            up,
            down: u64::from(rate / divisor),
            phases,
            taps,
            kernels,
            input: Vec::new(),
            at: 0,
        };
        resampler.reset();
        resampler
    }

    /// Forgets the input so far, for a jump in the audio.
    pub(super) fn reset(&mut self) {
        // Silence before the first frame centers the first kernel on it.
        self.input.clear();
        self.input.resize((self.taps / 2 - 1) * 2, 0.0);
        self.at = 0;
    }

    /// Takes `input` and appends the output it completes to `output`.
    pub(super) fn push(&mut self, input: &[f32], output: &mut Vec<f32>) {
        self.input.extend_from_slice(input);
        loop {
            let first = (self.at / self.up) as usize * 2;
            let Some(frames) = self.input.get(first..first + self.taps * 2) else {
                break;
            };
            let phase = (self.at % self.up) * self.phases / self.up;
            let kernel = &self.kernels[phase as usize * self.taps..][..self.taps];
            let (mut left, mut right) = (0.0, 0.0);
            let (pairs, _) = frames.as_chunks::<2>();
            for (pair, weight) in pairs.iter().zip(kernel) {
                left += pair[0] * weight;
                right += pair[1] * weight;
            }
            output.extend_from_slice(&[left, right]);
            self.at += self.down;
        }
        let used = ((self.at / self.up) as usize).min(self.input.len() / 2);
        self.input.drain(..used * 2);
        self.at -= used as u64 * self.up;
    }

    /// Appends the output that was waiting for input after the end.
    pub(super) fn finish(&mut self, output: &mut Vec<f32>) {
        self.push(&vec![0.0; self.taps], output);
        self.reset();
    }
}

fn sinc(x: f64) -> f64 {
    let x = x * std::f64::consts::PI;
    if x.abs() < 1e-9 { 1.0 } else { x.sin() / x }
}

/// The Blackman window over `-1.0..=1.0`.
fn window(x: f64) -> f64 {
    if x.abs() >= 1.0 {
        return 0.0;
    }
    let x = x * std::f64::consts::PI;
    0.42 + 0.5 * x.cos() + 0.08 * (2.0 * x).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `seconds` of a tone, left at full and right at half volume.
    fn tone(rate: u32, frequency: f64, seconds: f64) -> Vec<f32> {
        (0..(f64::from(rate) * seconds) as usize)
            .flat_map(|frame| {
                let time = frame as f64 / f64::from(rate);
                let value = (time * frequency * std::f64::consts::TAU).sin() as f32;
                [value, value / 2.0]
            })
            .collect()
    }

    fn resample(rate: u32, input: &[f32], block: usize) -> Vec<f32> {
        let mut resampler = Resampler::new(rate);
        let mut output = Vec::new();
        for block in input.chunks(block * 2) {
            resampler.push(block, &mut output);
        }
        resampler.finish(&mut output);
        output
    }

    #[test]
    fn a_tone_keeps_its_pitch_volume_and_length() {
        for rate in [8_000, 22_050, 32_000, 44_100, 44_101, 96_000, 192_000] {
            let output = resample(rate, &tone(rate, 1_000.0, 0.25), 1_152);
            let expected = tone(TARGET, 1_000.0, 0.25);
            assert!(output.len().abs_diff(expected.len()) <= 4, "{rate} Hz");
            // The first and last milliseconds blend with the silence around.
            let inner = 2 * 480..expected.len() - 2 * 480;
            let error = inner
                .map(|at| (output[at] - expected[at]).abs())
                .fold(0.0, f32::max);
            assert!(error < 0.005, "{rate} Hz: off by {error}");
        }
    }

    #[test]
    fn what_48_khz_cannot_hold_is_removed_not_folded_back() {
        // 30 kHz would come back as 18 kHz.
        let output = resample(96_000, &tone(96_000, 30_000.0, 0.1), 960);
        let loudest = output[2 * 480..output.len() - 2 * 480]
            .iter()
            .fold(0.0, |max: f32, sample| max.max(sample.abs()));
        assert!(loudest < 0.001, "{loudest}");
    }

    #[test]
    fn the_size_of_the_blocks_does_not_matter() {
        let input = tone(44_100, 440.0, 0.05);
        let whole = resample(44_100, &input, usize::MAX / 2);
        for block in [1, 7, 1_152] {
            assert_eq!(resample(44_100, &input, block), whole);
        }
    }
}
