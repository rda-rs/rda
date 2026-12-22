//! Opus encoding and decoding of 20 ms frames.
//!
//! Discord voice is Opus at 48 kHz with two channels, one 20 ms frame per
//! RTP packet. [`Encoder`] turns a frame of mixed PCM into a packet;
//! [`Decoder`] turns a received or played packet back into PCM and
//! conceals lost packets. The codec is the reference libopus (through
//! `opus2`, built from source and linked statically); its types stay
//! inside this module. Neither encoding nor decoding allocates.
//!
//! PCM is interleaved stereo `f32` in `-1.0..=1.0` throughout the crate.
//!
//! discord: discord-api-docs developers/topics/voice-connections.mdx,
//! "Transport Encryption and Sending Voice": Opus, two channels, 48 kHz.

use std::fmt;

use opus2::Channels;
#[cfg(any(feature = "mixer", test))]
use opus2::{Application, Bitrate};

/// Samples per second.
pub(crate) const SAMPLE_RATE: u32 = 48_000;
/// Channels per frame.
pub(crate) const CHANNELS: usize = 2;
/// Samples per channel in one 20 ms frame.
pub(crate) const FRAME_SAMPLES: usize = 960;
/// Interleaved samples in one 20 ms frame.
pub(crate) const FRAME_LEN: usize = FRAME_SAMPLES * CHANNELS;
/// Interleaved samples of the longest Opus packet (120 ms).
pub(crate) const MAX_PACKET_LEN: usize = 6 * FRAME_LEN;
/// The largest Opus packet in bytes (RFC 6716, section 3.2.1: 1275 bytes
/// per frame, three frames of 20 ms at most).
#[cfg(any(feature = "mixer", test))]
pub(crate) const MAX_PACKET_BYTES: usize = 3 * 1275;
/// The bitrates Opus is made for (RFC 6716, section 2.1.1).
#[cfg(any(feature = "mixer", test))]
const BITRATES: std::ops::RangeInclusive<u32> = 6_000..=510_000;
/// The bitrate of encoded audio unless the call sets another one. Discord
/// does not re-encode, so audio keeps this quality.
#[cfg(any(feature = "mixer", test))]
const BITRATE: u32 = 128_000;

/// The codec failed; it says which step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CodecError(String);

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn error(step: &str, error: impl fmt::Display) -> CodecError {
    CodecError(format!("Opus {step} failed: {error}"))
}

/// An Opus encoder of 20 ms stereo frames.
#[cfg(any(feature = "mixer", test))]
pub(crate) struct Encoder(opus2::Encoder);

#[cfg(any(feature = "mixer", test))]
impl fmt::Debug for Encoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Encoder").finish_non_exhaustive()
    }
}

#[cfg(any(feature = "mixer", test))]
impl Encoder {
    /// An encoder for music and speech at the crate's bitrate.
    pub(crate) fn new() -> Result<Self, CodecError> {
        let encoder = opus2::Encoder::new(SAMPLE_RATE, Channels::Stereo, Application::Audio)
            .map_err(|e| error("encoder setup", e))?;
        let mut encoder = Self(encoder);
        encoder.set_bitrate(BITRATE)?;
        Ok(encoder)
    }

    /// Encodes from the next frame on with `bits` per second, or the
    /// nearest bitrate Opus has.
    pub(crate) fn set_bitrate(&mut self, bits: u32) -> Result<(), CodecError> {
        let bits = bits.clamp(*BITRATES.start(), *BITRATES.end()).cast_signed();
        self.0
            .set_bitrate(Bitrate::Bits(bits))
            .map_err(|e| error("encoder setup", e))
    }

    /// Encodes one frame into `packet`, which is cleared first. Does not
    /// allocate when `packet` has room for [`MAX_PACKET_BYTES`].
    pub(crate) fn encode(
        &mut self,
        pcm: &[f32; FRAME_LEN],
        packet: &mut Vec<u8>,
    ) -> Result<(), CodecError> {
        packet.clear();
        packet.resize(MAX_PACKET_BYTES, 0);
        match self.0.encode_float(pcm, packet) {
            Ok(len) => {
                packet.truncate(len);
                Ok(())
            }
            Err(e) => {
                packet.clear();
                Err(error("encoding", e))
            }
        }
    }
}

/// An Opus decoder to 48 kHz stereo.
pub(crate) struct Decoder(opus2::Decoder);

impl fmt::Debug for Decoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Decoder").finish_non_exhaustive()
    }
}

impl Decoder {
    /// A decoder in its initial state.
    pub(crate) fn new() -> Result<Self, CodecError> {
        opus2::Decoder::new(SAMPLE_RATE, Channels::Stereo)
            .map(Self)
            .map_err(|e| error("decoder setup", e))
    }

    /// Decodes `packet` into the start of `pcm` and returns the number of
    /// interleaved samples written. `pcm` must hold the packet's duration;
    /// [`MAX_PACKET_LEN`] holds any packet.
    pub(crate) fn decode(&mut self, packet: &[u8], pcm: &mut [f32]) -> Result<usize, CodecError> {
        if packet.is_empty() {
            return Err(CodecError(
                "an empty Opus packet cannot be decoded".to_owned(),
            ));
        }
        self.0
            .decode_float(packet, pcm, false)
            .map(|samples| samples * CHANNELS)
            .map_err(|e| error("decoding", e))
    }

    /// Fills one frame with packet loss concealment: an estimate of the
    /// missing audio from what the decoder heard last.
    pub(crate) fn conceal(&mut self, pcm: &mut [f32; FRAME_LEN]) -> Result<(), CodecError> {
        self.0
            .decode_float(&[], pcm, false)
            .map(|_| ())
            .map_err(|e| error("loss concealment", e))
    }

    /// Forgets the decoder's history, for a jump in the stream (a seek).
    #[cfg(any(feature = "mixer", test))]
    pub(crate) fn reset(&mut self) {
        // Resetting a valid decoder cannot fail; keep the old state if it
        // does.
        let _ = self.0.reset_state();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A frame of a 440 Hz sine at `amplitude`, starting at sample
    /// `offset` (per channel).
    pub(crate) fn sine(amplitude: f32, offset: usize) -> [f32; FRAME_LEN] {
        let mut frame = [0.0; FRAME_LEN];
        let (pairs, _) = frame.as_chunks_mut::<CHANNELS>();
        for (index, pair) in pairs.iter_mut().enumerate() {
            let t = (offset + index) as f32 / SAMPLE_RATE as f32;
            let value = amplitude * (t * 440.0 * std::f32::consts::TAU).sin();
            pair.fill(value);
        }
        frame
    }

    fn energy(samples: &[f32]) -> f32 {
        samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32
    }

    #[test]
    fn encodes_and_decodes_frames() {
        let mut encoder = Encoder::new().unwrap();
        let mut decoder = Decoder::new().unwrap();
        let mut packet = Vec::with_capacity(MAX_PACKET_BYTES);
        let mut pcm = vec![0.0; MAX_PACKET_LEN];
        let mut decoded = 0;
        for n in 0..10 {
            encoder
                .encode(&sine(0.5, n * FRAME_SAMPLES), &mut packet)
                .unwrap();
            assert!(!packet.is_empty() && packet.len() <= MAX_PACKET_BYTES);
            decoded = decoder.decode(&packet, &mut pcm).unwrap();
        }
        assert_eq!(decoded, FRAME_LEN);
        // A sine of amplitude 0.5 has a mean square of 0.125; the codec
        // keeps it within a few percent.
        let decoded_energy = energy(&pcm[..FRAME_LEN]);
        assert!((0.1..0.15).contains(&decoded_energy), "{decoded_energy}");
    }

    #[test]
    fn the_bitrate_decides_the_size() {
        let size = |bits| {
            let mut encoder = Encoder::new().unwrap();
            encoder.set_bitrate(bits).unwrap();
            let mut packet = Vec::new();
            let mut total = 0;
            for n in 0..50 {
                let mut frame = sine(0.5, n * FRAME_SAMPLES);
                for (at, sample) in frame.iter_mut().enumerate() {
                    *sample += (at * 7919 % 1000) as f32 / 5000.0;
                }
                encoder.encode(&frame, &mut packet).unwrap();
                total += packet.len();
            }
            // Bits per second.
            total * 8
        };
        let (low, usual, high) = (size(24_000), size(128_000), size(256_000));
        assert!(
            low < 40_000 && usual > 80_000 && high > 160_000,
            "{low} {usual} {high}"
        );
        assert!(size(1) <= low && size(u32::MAX) >= high, "clamped");
    }

    #[test]
    fn conceals_lost_packets_and_refuses_empty_ones() {
        let mut encoder = Encoder::new().unwrap();
        let mut decoder = Decoder::new().unwrap();
        let mut packet = Vec::with_capacity(MAX_PACKET_BYTES);
        let mut pcm = vec![0.0; MAX_PACKET_LEN];
        for n in 0..5 {
            encoder
                .encode(&sine(0.5, n * FRAME_SAMPLES), &mut packet)
                .unwrap();
            decoder.decode(&packet, &mut pcm).unwrap();
        }
        let mut concealed = [0.0; FRAME_LEN];
        decoder.conceal(&mut concealed).unwrap();
        assert!(
            energy(&concealed) > 0.01,
            "the concealment continues the tone"
        );
        assert!(decoder.decode(&[], &mut pcm).is_err());
        decoder.reset();
        assert!(decoder.decode(&packet, &mut pcm).is_ok());
    }
}
