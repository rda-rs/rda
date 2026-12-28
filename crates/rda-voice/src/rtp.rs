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

    /// Advances the timestamp by `frames` without sending any: frames that
    /// were dropped because they were late leave a gap in time, not in the
    /// sequence.
    pub(crate) fn skip(&mut self, frames: u64) {
        // The timestamp wraps around, so only the low bits matter.
        let frames = frames as u32;
        self.timestamp = (self.timestamp).wrapping_add(frames.wrapping_mul(FRAME_SAMPLES));
    }
}

/// A received voice packet, decrypted.
#[cfg(feature = "receive")]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Received<'a> {
    pub(crate) sequence: u16,
    pub(crate) timestamp: u32,
    pub(crate) ssrc: u32,
    /// The (possibly end-to-end encrypted) Opus frame.
    pub(crate) payload: &'a [u8],
}

/// The SSRC of a packet that looks like voice (RTP version 2, Opus payload
/// type); `None` for anything else, such as RTCP.
#[cfg(feature = "receive")]
pub(crate) fn voice_ssrc(packet: &[u8]) -> Option<u32> {
    // discord: voice-connections.mdx, "Voice Packet Structure": version 2
    // (0x80) and payload type 0x78.
    if packet.len() < HEADER_LEN || packet[0] >> 6 != 2 || packet[1] & 0x7F != 0x78 {
        return None;
    }
    Some(u32::from_be_bytes([
        packet[8], packet[9], packet[10], packet[11],
    ]))
}

/// Decrypts a received voice packet in place.
///
/// With the "RTP size" modes the unencrypted header is the fixed header,
/// the CSRCs and the 4-byte preamble of a header extension (as in SRTP);
/// the extension's body is encrypted with the payload and is skipped
/// after decryption, as is RTP padding.
// discord: voice-connections.mdx, "Transport Encryption Modes"; RFC 3550
// section 5.1 (padding, CSRC count, extension); RFC 3711 section 3.1.
#[cfg(feature = "receive")]
pub(crate) fn open<'a>(cipher: &Cipher, packet: &'a mut [u8]) -> Option<Received<'a>> {
    let ssrc = voice_ssrc(packet)?;
    let first = packet[0];
    let padded = first & 0x20 != 0;
    let extended = first & 0x10 != 0;
    let csrcs = usize::from(first & 0x0F);
    let sequence = u16::from_be_bytes([packet[2], packet[3]]);
    let timestamp = u32::from_be_bytes([packet[4], packet[5], packet[6], packet[7]]);
    let mut header_len = HEADER_LEN + 4 * csrcs;
    let extension_words = if extended {
        let words = packet.get(header_len + 2..header_len + 4)?;
        header_len += 4;
        usize::from(u16::from_be_bytes([words[0], words[1]]))
    } else {
        0
    };
    let mut payload: &[u8] = cipher.open(packet, header_len).ok()?;
    payload = payload.get(4 * extension_words..)?;
    if padded && let Some(&padding) = payload.last() {
        let padding = usize::from(padding);
        if padding <= payload.len() {
            payload = &payload[..payload.len() - padding];
        }
    }
    Some(Received {
        sequence,
        timestamp,
        ssrc,
        payload,
    })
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
        assert_eq!(packet.len(), HEADER_LEN + 5 + 16 + 4);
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
        rtp.skip(1);
        rtp.write(&cipher, b"x", &mut packet).unwrap();
        assert_eq!(&packet[2..4], &[0, 1]);
        assert_eq!(&packet[4..8], &(2 * FRAME_SAMPLES).to_be_bytes());
    }

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&text[at..at + 2], 16).unwrap())
            .collect()
    }

    /// Golden frames: whole packets for a fixed key, SSRC and start
    /// counters, compared byte for byte with packets built by independent
    /// implementations (Python's `cryptography` for AES-256-GCM, libsodium
    /// through PyNaCl for XChaCha20-Poly1305), with the RTP header as
    /// additional data and the 32-bit nonce at the start of the AEAD
    /// nonce, the rest zero.
    #[test]
    fn packets_match_the_golden_frames() {
        let key: Vec<u8> = (0..32).collect();
        let frames: [&[u8]; 2] = [&SILENCE_FRAME, b"opus frame"];
        for (mode, golden) in [
            (
                Mode::Aes256Gcm,
                [
                    "80781234000056780a0b0c0df6434b51759163e274769f6c827993f3f58b5e00000000",
                    "8078123500005a380a0b0c0d2b46b8d92c3c86c932590ef6d12fb03779ab0fa04cf44b84fb7200000001",
                ],
            ),
            (
                Mode::XChaCha20Poly1305,
                [
                    "80781234000056780a0b0c0d6df972558fff5b24909ebb6cd8516393ff86c100000000",
                    "8078123500005a380a0b0c0d66d724534f66e3bea382d464e2bf2880877fcf7fe2aa91c570b000000001",
                ],
            ),
        ] {
            let cipher = Cipher::new(mode, &key).unwrap();
            let mut rtp = RtpState::new(0x0a0b_0c0d, [0x12, 0x34, 0, 0, 0x56, 0x78]);
            let mut packet = Vec::new();
            for (opus, golden) in frames.iter().zip(golden) {
                rtp.write(&cipher, opus, &mut packet).unwrap();
                assert_eq!(packet, hex(golden), "{mode:?}");
            }
        }
    }

    #[cfg(feature = "receive")]
    #[test]
    fn opens_received_packets_with_csrcs_extensions_and_padding() {
        let cipher = Cipher::new(Mode::XChaCha20Poly1305, &[3; 32]).unwrap();
        // Our own packets.
        let mut rtp = RtpState::new(77, [0, 5, 0, 0, 0, 9]);
        let mut packet = Vec::new();
        rtp.write(&cipher, b"opus", &mut packet).unwrap();
        let received = open(&cipher, &mut packet).unwrap();
        assert_eq!(
            received,
            Received {
                sequence: 5,
                timestamp: 9,
                ssrc: 77,
                payload: b"opus"
            }
        );

        // One CSRC, an extension of one word (encrypted with the payload)
        // and two bytes of padding.
        let mut packet = vec![0xB1, 0x78, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3];
        packet.extend_from_slice(&[9, 9, 9, 9]); // CSRC
        packet.extend_from_slice(&[0xBE, 0xDE, 0, 1]); // extension preamble
        packet.extend_from_slice(&[1, 2, 3, 4]); // extension body
        packet.extend_from_slice(b"frame");
        packet.extend_from_slice(&[0, 2]); // padding
        cipher.seal(&mut packet, 20, 7).unwrap();
        let received = open(&cipher, &mut packet).unwrap();
        assert_eq!(received.payload, b"frame");
        assert_eq!(received.ssrc, 3);

        // Not voice, or tampered.
        assert_eq!(
            voice_ssrc(&[0x80, 0xC8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]),
            None
        );
        let mut short = vec![0x80, 0x78, 0, 1];
        assert!(open(&cipher, &mut short).is_none());
        let mut tampered = Vec::new();
        rtp.write(&cipher, b"opus", &mut tampered).unwrap();
        tampered[13] ^= 1;
        assert!(open(&cipher, &mut tampered).is_none());
    }
}
