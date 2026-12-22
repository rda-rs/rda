//! PCM sources: raw samples that the call mixes and encodes.

use std::fmt;
use std::time::Duration;

use super::{InputError, SeekError};

/// Samples per second of the mix.
// discord: discord-api-docs developers/topics/voice-connections.mdx,
// "Transport Encryption and Sending Voice": Opus, two channels, 48 kHz.
pub(super) const SAMPLE_RATE: u32 = 48_000;
/// Channels of the mix.
pub(super) const CHANNELS: usize = 2;

/// A source of raw audio samples, mixed with the call's other tracks and
/// encoded to Opus.
///
/// Samples are `f32`, interleaved stereo (left, right, left, ...), at
/// 48 kHz, nominally in `-1.0..=1.0`; the mix is clipped to that range.
/// Convert other formats before handing them out (an `i16` sample `s` is
/// `f32::from(s) / 32768.0`).
///
/// Like [`OpusSource`](super::OpusSource), a source runs on the call's
/// mixer thread and must answer at once: no blocking I/O, no waiting.
pub trait PcmSource: Send + 'static {
    /// Writes the next samples into the start of `samples` (whose length
    /// is even: whole stereo pairs) and returns how many it wrote: an even
    /// number, at most `samples.len()`, and 0 only at the end of the
    /// source. Writing fewer than asked is fine; the mixer asks again for
    /// the rest of the frame.
    ///
    /// # Errors
    ///
    /// [`InputError`] when the source cannot go on; the track ends with
    /// that error.
    fn read(&mut self, samples: &mut [f32]) -> Result<usize, InputError>;

    /// Moves to `position` from the start. A position past the end ends
    /// the source at its next read.
    ///
    /// The default cannot seek.
    ///
    /// # Errors
    ///
    /// [`SeekError::Unsupported`] when the source cannot seek, or
    /// [`SeekError::Failed`] when seeking failed.
    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        let _ = position;
        Err(SeekError::Unsupported)
    }

    /// How many reads so far found no audio ready and were answered with
    /// silence, for sources that produce their audio elsewhere. The call
    /// adds them up in
    /// [`CallStats::frames_underrun`](crate::CallStats::frames_underrun).
    ///
    /// The default is 0: a source that always has its audio.
    fn underruns(&self) -> u64 {
        0
    }

    /// How long the source plays from its start to its end, if it knows.
    /// A queue needs it to
    /// [blend songs into each other](crate::Queue::set_crossfade).
    ///
    /// The default does not know.
    fn duration(&self) -> Option<Duration> {
        None
    }
}

impl PcmSource for Box<dyn PcmSource> {
    fn read(&mut self, samples: &mut [f32]) -> Result<usize, InputError> {
        (**self).read(samples)
    }

    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        (**self).seek(position)
    }

    fn underruns(&self) -> u64 {
        (**self).underruns()
    }

    fn duration(&self) -> Option<Duration> {
        (**self).duration()
    }
}

/// The interleaved sample index of `position`, in whole stereo pairs.
fn sample_index(position: Duration) -> usize {
    let frames = position.as_nanos() * u128::from(SAMPLE_RATE) / 1_000_000_000;
    usize::try_from(frames)
        .unwrap_or(usize::MAX)
        .saturating_mul(CHANNELS)
}

/// How long `frames` stereo pairs play.
fn length(frames: usize) -> Duration {
    let nanoseconds = frames as u128 * 1_000_000_000 / u128::from(SAMPLE_RATE);
    Duration::from_nanos(u64::try_from(nanoseconds).unwrap_or(u64::MAX))
}

/// Interleaved stereo samples in memory (48 kHz `f32`); seekable.
///
/// # Examples
///
/// ```
/// use rda_voice::input::{Pcm, PcmSource};
///
/// // One second of a quiet 440 Hz tone.
/// let samples: Vec<f32> = (0..48_000)
///     .flat_map(|n| {
///         let value = 0.1 * (n as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin();
///         [value, value]
///     })
///     .collect();
/// let mut source = Pcm::new(samples);
/// let mut frame = [0.0; 1920];
/// assert_eq!(source.read(&mut frame).unwrap(), 1920);
/// ```
#[derive(Clone)]
pub struct Pcm {
    samples: Vec<f32>,
    position: usize,
}

impl fmt::Debug for Pcm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pcm")
            .field("len", &self.samples.len())
            .field("position", &self.position)
            .finish()
    }
}

impl Pcm {
    /// Plays `samples`: interleaved stereo at 48 kHz. A trailing odd
    /// sample (half a pair) is dropped.
    pub fn new(samples: impl Into<Vec<f32>>) -> Self {
        let mut samples = samples.into();
        samples.truncate(samples.len() / CHANNELS * CHANNELS);
        Self {
            samples,
            position: 0,
        }
    }
}

impl PcmSource for Pcm {
    fn read(&mut self, samples: &mut [f32]) -> Result<usize, InputError> {
        let rest = &self.samples[self.position..];
        let count = rest.len().min(samples.len() / CHANNELS * CHANNELS);
        samples[..count].copy_from_slice(&rest[..count]);
        self.position += count;
        Ok(count)
    }

    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        self.position = sample_index(position).min(self.samples.len());
        Ok(())
    }

    fn duration(&self) -> Option<Duration> {
        Some(length(self.samples.len() / CHANNELS))
    }
}

/// How the samples of a WAV file are stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    /// Unsigned 8-bit integers.
    U8,
    /// Signed little-endian integers of 16, 24 or 32 bits.
    Int(u16),
    /// 32-bit IEEE floats.
    F32,
}

/// A WAV file in memory, played as PCM; seekable.
///
/// Reads uncompressed WAV (RIFF `WAVE`): 8-, 16-, 24- or 32-bit integer
/// or 32-bit float samples, mono or stereo, at 48 kHz (mono is played on
/// both channels). Other sample rates are refused rather than played at
/// the wrong speed: play those with `Decoded` (feature `decode`), as
/// [`Input::bytes`](super::Input::bytes) does.
///
/// # Examples
///
/// ```no_run
/// # fn example() -> Result<(), Box<dyn std::error::Error>> {
/// use rda_voice::input::{Input, Wav};
///
/// let input = Input::from(Wav::new(std::fs::read("chime.wav")?)?);
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct Wav {
    data: Vec<u8>,
    /// The sample data: `data[start..end]`.
    start: usize,
    end: usize,
    /// The next byte to read.
    position: usize,
    encoding: Encoding,
    channels: usize,
    /// Bytes per sample frame (all channels).
    block: usize,
}

impl fmt::Debug for Wav {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Wav")
            .field("encoding", &self.encoding)
            .field("channels", &self.channels)
            .field("len", &(self.end - self.start))
            .finish_non_exhaustive()
    }
}

/// Little-endian `u16` at `at`.
fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

/// Little-endian `u32` at `at`.
fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// WAVE format tags (RFC 2361 / Microsoft `mmreg.h`).
const FORMAT_PCM: u16 = 1;
const FORMAT_FLOAT: u16 = 3;
const FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// The encoding, the channels and the bytes per sample frame.
type Format = (Encoding, usize, usize);

impl Wav {
    /// Whether [`new`](Self::new) reads `data`.
    #[cfg(feature = "decode")]
    pub(super) fn is_playable(data: &[u8]) -> bool {
        Self::layout(data).is_ok()
    }

    /// Reads the WAV file `data`.
    ///
    /// # Errors
    ///
    /// [`InputError`] when `data` is not a WAV file, is cut off, or uses a
    /// compressed format, more than two channels, or a sample rate other
    /// than 48 kHz.
    pub fn new(data: impl Into<Vec<u8>>) -> Result<Self, InputError> {
        let data = data.into();
        let (start, end, (encoding, channels, block)) = Self::layout(&data)?;
        Ok(Self {
            data,
            start,
            end,
            position: start,
            encoding,
            channels,
            block,
        })
    }

    /// Where the samples start and end, and how they are stored.
    fn layout(data: &[u8]) -> Result<(usize, usize, Format), InputError> {
        if data.get(..4) != Some(b"RIFF") || data.get(8..12) != Some(b"WAVE") {
            return Err(InputError::new("the data is not a WAV file"));
        }
        let mut format = None;
        let mut at = 12;
        // Chunks: 4-byte ID, 4-byte size, data padded to an even length.
        while let (Some(id), Some(size)) = (data.get(at..at + 4), u32_at(data, at + 4)) {
            let body = at + 8;
            let size = usize::try_from(size).unwrap_or(usize::MAX);
            match id {
                b"fmt " => format = Some(Self::format(data, body, size)?),
                b"data" => {
                    let format @ (_, _, block) = format
                        .ok_or_else(|| InputError::new("the WAV file has no format chunk"))?;
                    // Files written while streaming may carry a size
                    // larger than the file; play what is there.
                    let end = body.saturating_add(size).min(data.len());
                    let end = body + (end - body) / block * block;
                    return Ok((body, end, format));
                }
                _ => {}
            }
            at = body.saturating_add(size).saturating_add(size % 2);
        }
        Err(InputError::new("the WAV file has no sample data"))
    }

    /// Reads a `fmt ` chunk: encoding, channels and block size.
    fn format(data: &[u8], body: usize, size: usize) -> Result<Format, InputError> {
        let cut = || InputError::new("the WAV file is cut off");
        if size < 16 {
            return Err(cut());
        }
        let mut tag = u16_at(data, body).ok_or_else(cut)?;
        let channels = u16_at(data, body + 2).ok_or_else(cut)?;
        let rate = u32_at(data, body + 4).ok_or_else(cut)?;
        let block = u16_at(data, body + 12).ok_or_else(cut)?;
        let bits = u16_at(data, body + 14).ok_or_else(cut)?;
        if tag == FORMAT_EXTENSIBLE {
            // The sub-format GUID starts with the actual format tag.
            tag = u16_at(data, body + 24).ok_or_else(cut)?;
        }
        let encoding = match (tag, bits) {
            (FORMAT_PCM, 8) => Encoding::U8,
            (FORMAT_PCM, 16 | 24 | 32) => Encoding::Int(bits),
            (FORMAT_FLOAT, 32) => Encoding::F32,
            _ => {
                return Err(InputError::new(format!(
                    "WAV format {tag} with {bits}-bit samples is not supported; use \
                     uncompressed 8/16/24/32-bit integer or 32-bit float samples"
                )));
            }
        };
        if !(1..=2).contains(&channels) {
            return Err(InputError::new(format!(
                "the WAV file has {channels} channels; only mono and stereo are supported"
            )));
        }
        if rate != SAMPLE_RATE {
            return Err(InputError::new(format!(
                "the WAV file is sampled at {rate} Hz; convert it to 48000 Hz first"
            )));
        }
        let channels = usize::from(channels);
        let sample_bytes = usize::from(bits / 8);
        let block = usize::from(block).max(channels * sample_bytes);
        Ok((encoding, channels, block))
    }

    /// The sample of the channel starting at `at`, as `f32`.
    fn sample(&self, at: usize) -> f32 {
        let bytes = &self.data[at..];
        match self.encoding {
            Encoding::U8 => (f32::from(bytes[0]) - 128.0) / 128.0,
            Encoding::Int(16) => f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32_768.0,
            Encoding::Int(24) => {
                let value = i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) >> 8;
                value as f32 / 8_388_608.0
            }
            Encoding::Int(_) => {
                let value = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                value as f32 / 2_147_483_648.0
            }
            Encoding::F32 => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        }
    }
}

impl PcmSource for Wav {
    fn read(&mut self, samples: &mut [f32]) -> Result<usize, InputError> {
        let sample_bytes = match self.encoding {
            Encoding::U8 => 1,
            Encoding::Int(bits) => usize::from(bits / 8),
            Encoding::F32 => 4,
        };
        let mut written = 0;
        let (pairs, _) = samples.as_chunks_mut::<CHANNELS>();
        for pair in pairs {
            if self.position + self.block > self.end {
                break;
            }
            let left = self.sample(self.position);
            let right = if self.channels == 2 {
                self.sample(self.position + sample_bytes)
            } else {
                left
            };
            pair[0] = left;
            pair[1] = right;
            self.position += self.block;
            written += CHANNELS;
        }
        Ok(written)
    }

    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        let frames = sample_index(position) / CHANNELS;
        let offset = frames.saturating_mul(self.block);
        self.position = self.start.saturating_add(offset).min(self.end);
        Ok(())
    }

    fn duration(&self) -> Option<Duration> {
        Some(length((self.end - self.start) / self.block))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A WAV file with `channels`, format `tag`, `bits` and `rate`.
    pub(crate) fn wav(tag: u16, channels: u16, bits: u16, rate: u32, samples: &[u8]) -> Vec<u8> {
        let block = channels * bits / 8;
        let mut file = b"RIFF\0\0\0\0WAVE".to_vec();
        // An unknown chunk of odd length (padded) before the format.
        file.extend_from_slice(b"LIST\x03\0\0\0abc\0");
        file.extend_from_slice(b"fmt \x10\0\0\0");
        file.extend_from_slice(&tag.to_le_bytes());
        file.extend_from_slice(&channels.to_le_bytes());
        file.extend_from_slice(&rate.to_le_bytes());
        file.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
        file.extend_from_slice(&block.to_le_bytes());
        file.extend_from_slice(&bits.to_le_bytes());
        file.extend_from_slice(b"data");
        file.extend_from_slice(&u32::try_from(samples.len()).unwrap().to_le_bytes());
        file.extend_from_slice(samples);
        file
    }

    fn read_all(mut source: impl PcmSource) -> Vec<f32> {
        let mut all = Vec::new();
        let mut buffer = [0.0; 6];
        loop {
            let count = source.read(&mut buffer).unwrap();
            if count == 0 {
                return all;
            }
            all.extend_from_slice(&buffer[..count]);
        }
    }

    #[test]
    fn plays_and_seeks_samples_in_memory() {
        let mut pcm = Pcm::new(vec![0.1, 0.2, 0.3, 0.4, 0.5]);
        let mut buffer = [0.0; 3];
        assert_eq!(pcm.read(&mut buffer).unwrap(), 2, "whole pairs only");
        assert_eq!(read_all(pcm.clone()), [0.3, 0.4]);
        pcm.seek(Duration::ZERO).unwrap();
        assert_eq!(read_all(pcm.clone()), [0.1, 0.2, 0.3, 0.4]);
        pcm.seek(Duration::from_secs(1)).unwrap();
        assert!(read_all(pcm).is_empty());
    }

    #[test]
    fn reads_integer_and_float_wav_files() {
        let samples = [0x00, 0x40, 0x00, 0xC0, 0xFF, 0x7F, 0x00, 0x80];
        let stereo = Wav::new(wav(FORMAT_PCM, 2, 16, 48_000, &samples)).unwrap();
        assert_eq!(read_all(stereo), [0.5, -0.5, 32_767.0 / 32_768.0, -1.0]);

        let mono = Wav::new(wav(FORMAT_PCM, 1, 8, 48_000, &[192, 64])).unwrap();
        assert_eq!(read_all(mono), [0.5, 0.5, -0.5, -0.5]);

        let deep = Wav::new(wav(FORMAT_PCM, 1, 24, 48_000, &[0, 0, 0x40])).unwrap();
        assert_eq!(read_all(deep), [0.5, 0.5]);

        let mut float = 0.25f32.to_le_bytes().to_vec();
        float.extend_from_slice(&(-0.75f32).to_le_bytes());
        let float = Wav::new(wav(FORMAT_FLOAT, 2, 32, 48_000, &float)).unwrap();
        assert_eq!(read_all(float), [0.25, -0.75]);
    }

    #[test]
    fn seeks_wav_files_by_time() {
        // 48 kHz mono: 4800 samples are 100 ms.
        let samples: Vec<u8> = (0..4800u16)
            .flat_map(|n| i16::try_from(n).unwrap().to_le_bytes())
            .collect();
        let mut source = Wav::new(wav(FORMAT_PCM, 1, 16, 48_000, &samples)).unwrap();
        source.seek(Duration::from_millis(50)).unwrap();
        let mut pair = [0.0; 2];
        source.read(&mut pair).unwrap();
        assert_eq!(pair[0], 2400.0 / 32_768.0);
        source.seek(Duration::from_secs(5)).unwrap();
        assert_eq!(source.read(&mut pair).unwrap(), 0);
    }

    #[test]
    fn refuses_what_it_cannot_play() {
        let message = |data: Vec<u8>| Wav::new(data).unwrap_err().to_string();
        assert!(message(b"OggS....".to_vec()).contains("not a WAV"));
        assert!(message(wav(FORMAT_PCM, 2, 16, 44_100, &[])).contains("44100 Hz"));
        assert!(message(wav(FORMAT_PCM, 6, 16, 48_000, &[])).contains("6 channels"));
        assert!(message(wav(2, 2, 4, 48_000, &[])).contains("not supported"));
        let mut no_data = wav(FORMAT_PCM, 2, 16, 48_000, &[]);
        no_data.truncate(no_data.len() - 8);
        assert!(message(no_data).contains("no sample data"));
        // A truncated data chunk plays what is there, in whole frames.
        let mut cut = wav(FORMAT_PCM, 2, 16, 48_000, &[0; 400]);
        cut.truncate(cut.len() - 398);
        assert!(read_all(Wav::new(cut).unwrap()).is_empty());
        // Wrapped by `Input::bytes`.
        let input = crate::input::Input::bytes(wav(FORMAT_PCM, 1, 16, 48_000, &[0, 0])).unwrap();
        assert!(!input.is_opus());
    }
}
