//! RTP packets of outgoing voice: header, sequence, timestamp and nonce.
//!
//! discord: discord-api-docs developers/topics/voice-connections.mdx,
//! "Voice Packet Structure": version and flags `0x80`, payload type
//! `0x78`, then big-endian sequence (2 bytes), timestamp (4) and SSRC (4),
//! followed by the encrypted Opus data.

use crate::crypto::{Cipher, CryptoError};

/// The length of the RTP header this crate sends (no CSRCs, no
/// extension).
pub(crate) const HEADER_LEN: usize = 12;

/// Samples per 20 ms frame at 48 kHz: the RTP timestamp step.
pub(crate) const FRAME_SAMPLES: u32 = 960;

/// One Opus frame of silence.
// discord: voice-connections.mdx, "Voice Data Interpolation": send five
// frames of silence (0xF8, 0xFF, 0xFE) when a break in the data begins.
pub(crate) const SILENCE_FRAME: [u8; 3] = [0xF8, 0xFF, 0xFE];

/// How many silence frames end a stretch of audio.
pub(crate) const SILENCE_FRAMES: u8 = 5;

/// The largest packet [`RtpState::write`] produces for an Opus frame of
/// `opus_len` bytes.
pub(crate) const fn packet_len(opus_len: usize) -> usize {
    HEADER_LEN + opus_len + crate::crypto::TAG_LEN + crate::crypto::NONCE_SUFFIX_LEN
}

/// The counters of one voice session's outgoing stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RtpState {
    ssrc: u32,
    sequence: u16,
    timestamp: u32,
    nonce: u32,
}

impl RtpState {
    /// A stream for `ssrc` (from Ready). Sequence number and timestamp
    /// start at the random values in `seed`, as RTP recommends; the nonce
    /// starts at 0 (a new session has a new key).
    pub(crate) fn new(ssrc: u32, seed: [u8; 6]) -> Self {
        Self {
            ssrc,
            sequence: u16::from_be_bytes([seed[0], seed[1]]),
            timestamp: u32::from_be_bytes([seed[2], seed[3], seed[4], seed[5]]),
            nonce: 0,
        }
    }

    /// The SSRC.
    pub(crate) fn ssrc(&self) -> u32 {
        self.ssrc
    }

    /// Writes the encrypted packet for `opus` into `out` (cleared first)
    /// and advances sequence, timestamp and nonce. All counters wrap.
    pub(crate) fn write(
        &mut self,
        cipher: &Cipher,
        opus: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), CryptoError> {
        out.clear();
        out.extend_from_slice(&[0x80, 0x78]);
        out.extend_from_slice(&self.sequence.to_be_bytes());
        out.extend_from_slice(&self.timestamp.to_be_bytes());
        out.extend_from_slice(&self.ssrc.to_be_bytes());
        out.extend_from_slice(opus);
        cipher.seal(out, HEADER_LEN, self.nonce)?;
        self.sequence = self.sequence.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add(FRAME_SAMPLES);
        self.nonce = self.nonce.wrapping_add(1);
        Ok(())
    }

    /// Advances the timestamp by one frame without sending one: a frame
    /// that was dropped because it was late leaves a gap in time, not in
    /// the sequence.
    pub(crate) fn skip(&mut self) {
        self.timestamp = self.timestamp.wrapping_add(FRAME_SAMPLES);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Mode;

    #[test]
    fn writes_header_and_encrypted_payload() {
        let cipher = Cipher::new(Mode::Aes256Gcm, &[1; 32]).unwrap();
        let mut rtp = RtpState::new(0x0a0b_0c0d, [0xff, 0xff, 0xff, 0xff, 0xfc, 0x40]);
        let mut packet = Vec::new();
        rtp.write(&cipher, b"frame", &mut packet).unwrap();
        assert_eq!(packet.len(), packet_len(5));
        assert_eq!(
            &packet[..HEADER_LEN],
            &[
                0x80, 0x78, 0xff, 0xff, 0xff, 0xff, 0xfc, 0x40, 0x0a, 0x0b, 0x0c, 0x0d
            ]
        );
        assert_eq!(&packet[packet.len() - 4..], &[0, 0, 0, 0]);
        assert_eq!(
            cipher.open(&mut packet.clone(), HEADER_LEN).unwrap(),
            b"frame"
        );

        // Sequence and timestamp wrap; the nonce counts up.
        rtp.write(&cipher, &SILENCE_FRAME, &mut packet).unwrap();
        assert_eq!(&packet[2..8], &[0, 0, 0, 0, 0, 0]);
        assert_eq!(&packet[packet.len() - 4..], &[0, 0, 0, 1]);
        rtp.skip();
        rtp.write(&cipher, b"x", &mut packet).unwrap();
        assert_eq!(&packet[2..4], &[0, 1]);
        assert_eq!(&packet[4..8], &(2 * FRAME_SAMPLES).to_be_bytes());
        assert_eq!(rtp.ssrc(), 0x0a0b_0c0d);
    }
}
