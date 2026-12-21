//! Transport encryption of voice packets: the two "RTP size" AEAD modes.
//!
//! discord: discord-api-docs developers/topics/voice-connections.mdx,
//! "Transport Encryption Modes": `aead_aes256_gcm_rtpsize` (preferred, not
//! always offered) and `aead_xchacha20_poly1305_rtpsize` (always offered,
//! required). Both use a 32-bit incrementing nonce that is appended to the
//! packet; the unencrypted RTP header is the additional data. The legacy
//! `xsalsa20_*` and non-rtpsize modes were discontinued and are not
//! supported.
//!
//! AES-256-GCM and ChaCha20-Poly1305 come from the library of the TLS
//! backend (aws-lc-rs or ring), neither of which has an XChaCha20 variant. XChaCha20-Poly1305 is ChaCha20-Poly1305 under a
//! subkey derived with HChaCha20 from the first 16 nonce bytes, with the
//! last 8 nonce bytes as the ChaCha20 nonce (draft-irtf-cfrg-xchacha-03,
//! sections 2.2 and 2.3); HChaCha20 is implemented here and checked
//! against the draft's test vectors.

use std::fmt;

// The library of the TLS backend (aws-lc-rs or ring), which share this API.
use rda_rt::tls::library::aead::{
    AES_256_GCM, Aad, CHACHA20_POLY1305, LessSafeKey, Nonce, UnboundKey,
};

/// The length of the voice secret key.
pub(crate) const KEY_LEN: usize = 32;
/// The length of the authentication tag both modes append.
#[cfg(any(test, feature = "receive"))]
pub(crate) const TAG_LEN: usize = 16;
/// The length of the nonce appended to every packet.
#[cfg(any(test, feature = "receive"))]
pub(crate) const NONCE_SUFFIX_LEN: usize = 4;

/// A transport encryption mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// `aead_aes256_gcm_rtpsize`.
    Aes256Gcm,
    /// `aead_xchacha20_poly1305_rtpsize`.
    XChaCha20Poly1305,
}

impl Mode {
    /// The mode's name in the voice gateway's payloads.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Aes256Gcm => "aead_aes256_gcm_rtpsize",
            Self::XChaCha20Poly1305 => "aead_xchacha20_poly1305_rtpsize",
        }
    }

    /// Picks the mode to use from the ones the voice server offers in
    /// Ready: AES-256-GCM when offered, XChaCha20-Poly1305 otherwise.
    // discord: voice-connections.mdx, "Transport Encryption Modes": "You
    // should prefer to use `aead_aes256_gcm_rtpsize` when it is available."
    pub(crate) fn choose(offered: &[String]) -> Option<Self> {
        [Self::Aes256Gcm, Self::XChaCha20Poly1305]
            .into_iter()
            .find(|mode| offered.iter().any(|name| name == mode.name()))
    }

    /// The mode called `name`.
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        [Self::Aes256Gcm, Self::XChaCha20Poly1305]
            .into_iter()
            .find(|mode| mode.name() == name)
    }
}

/// The key and mode of a voice session.
pub(crate) struct Cipher {
    mode: Mode,
    /// The AES key, ready to use.
    aes: Option<LessSafeKey>,
    /// The XChaCha20 key; a subkey is derived per packet.
    xchacha: [u8; KEY_LEN],
}

impl fmt::Debug for Cipher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cipher")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

/// Encryption or decryption failed (a wrong key, or a tampered packet).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CryptoError;

impl Cipher {
    /// A cipher for `mode` with the session's `key` (from Session
    /// Description). `None` when the key is not 32 bytes.
    pub(crate) fn new(mode: Mode, key: &[u8]) -> Option<Self> {
        let key: [u8; KEY_LEN] = key.try_into().ok()?;
        Some(match mode {
            Mode::Aes256Gcm => Self {
                mode,
                aes: Some(LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).ok()?)),
                xchacha: [0; KEY_LEN],
            },
            Mode::XChaCha20Poly1305 => Self {
                mode,
                aes: None,
                xchacha: key,
            },
        })
    }

    /// The mode.
    #[cfg(test)]
    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    /// Encrypts `packet[header_len..]` in place with `header` (the first
    /// `header_len` bytes) as additional data, then appends the tag and the
    /// 4-byte nonce.
    pub(crate) fn seal(
        &self,
        packet: &mut Vec<u8>,
        header_len: usize,
        nonce: u32,
    ) -> Result<(), CryptoError> {
        if packet.len() < header_len {
            return Err(CryptoError);
        }
        let (header, payload) = packet.split_at_mut(header_len);
        let (key, nonce12) = self.key_for(nonce)?;
        let tag = key
            .seal_in_place_separate_tag(nonce12, Aad::from(&*header), payload)
            .map_err(|_| CryptoError)?;
        packet.extend_from_slice(tag.as_ref());
        packet.extend_from_slice(&nonce.to_be_bytes());
        Ok(())
    }

    /// Decrypts a packet sealed by [`seal`](Self::seal) in place and
    /// returns the plaintext.
    #[cfg(any(test, feature = "receive"))]
    pub(crate) fn open<'a>(
        &self,
        packet: &'a mut [u8],
        header_len: usize,
    ) -> Result<&'a mut [u8], CryptoError> {
        let body_end = packet
            .len()
            .checked_sub(NONCE_SUFFIX_LEN)
            .filter(|end| *end >= header_len + TAG_LEN)
            .ok_or(CryptoError)?;
        let (rest, suffix) = packet.split_at_mut(body_end);
        let nonce = u32::from_be_bytes(suffix.try_into().map_err(|_| CryptoError)?);
        let (header, body) = rest.split_at_mut(header_len);
        let (key, nonce12) = self.key_for(nonce)?;
        key.open_in_place(nonce12, Aad::from(&*header), body)
            .map_err(|_| CryptoError)
    }

    /// The key and 12-byte AEAD nonce for packet nonce `nonce`.
    fn key_for(&self, nonce: u32) -> Result<(KeyRef<'_>, Nonce), CryptoError> {
        // discord: voice-connections.mdx, "Transport Encryption Modes": a
        // 32-bit incremental integer value; it fills the start of the
        // mode's nonce (12 bytes for AES-GCM, 24 for XChaCha20), the rest
        // is zero.
        let counter = nonce.to_be_bytes();
        match (&self.aes, self.mode) {
            (Some(aes), Mode::Aes256Gcm) => {
                let mut nonce12 = [0; 12];
                nonce12[..4].copy_from_slice(&counter);
                Ok((KeyRef::Borrowed(aes), Nonce::assume_unique_for_key(nonce12)))
            }
            (_, Mode::XChaCha20Poly1305) => {
                let mut nonce24 = [0; 24];
                nonce24[..4].copy_from_slice(&counter);
                let (key, nonce12) = xchacha_parts(&self.xchacha, &nonce24)?;
                Ok((KeyRef::Owned(key), nonce12))
            }
            (None, Mode::Aes256Gcm) => Err(CryptoError),
        }
    }
}

/// A borrowed AES key or a per-packet ChaCha20 subkey.
#[allow(
    clippy::large_enum_variant,
    reason = "lives on the stack for one packet; ring's key is large, and boxing it would \
              allocate per packet"
)]
enum KeyRef<'a> {
    Borrowed(&'a LessSafeKey),
    Owned(LessSafeKey),
}

impl std::ops::Deref for KeyRef<'_> {
    type Target = LessSafeKey;
    fn deref(&self) -> &LessSafeKey {
        match self {
            Self::Borrowed(key) => key,
            Self::Owned(key) => key,
        }
    }
}

/// The ChaCha20-Poly1305 key and nonce that XChaCha20-Poly1305 with `key`
/// and the 24-byte `nonce` reduces to.
fn xchacha_parts(
    key: &[u8; KEY_LEN],
    nonce: &[u8; 24],
) -> Result<(LessSafeKey, Nonce), CryptoError> {
    let mut input = [0; 16];
    input.copy_from_slice(&nonce[..16]);
    let subkey = hchacha20(key, &input);
    let mut nonce12 = [0; 12];
    nonce12[4..].copy_from_slice(&nonce[16..]);
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, &subkey).map_err(|_| CryptoError)?;
    Ok((
        LessSafeKey::new(unbound),
        Nonce::assume_unique_for_key(nonce12),
    ))
}

/// HChaCha20 (draft-irtf-cfrg-xchacha-03, section 2.2): the ChaCha20 block
/// function over the constants, `key` and the 16-byte `input`, without the
/// final addition; the output is state words 0..4 and 12..16.
fn hchacha20(key: &[u8; KEY_LEN], input: &[u8; 16]) -> [u8; KEY_LEN] {
    // "expand 32-byte k", as four little-endian words.
    let mut state = [0u32; 16];
    state[..4].copy_from_slice(&[0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574]);
    let (key_words, _) = key.as_chunks::<4>();
    for (word, bytes) in state[4..12].iter_mut().zip(key_words) {
        *word = u32::from_le_bytes(*bytes);
    }
    let (input_words, _) = input.as_chunks::<4>();
    for (word, bytes) in state[12..].iter_mut().zip(input_words) {
        *word = u32::from_le_bytes(*bytes);
    }
    for _ in 0..10 {
        // A column round, then a diagonal round.
        quarter_round(&mut state, 0, 4, 8, 12);
        quarter_round(&mut state, 1, 5, 9, 13);
        quarter_round(&mut state, 2, 6, 10, 14);
        quarter_round(&mut state, 3, 7, 11, 15);
        quarter_round(&mut state, 0, 5, 10, 15);
        quarter_round(&mut state, 1, 6, 11, 12);
        quarter_round(&mut state, 2, 7, 8, 13);
        quarter_round(&mut state, 3, 4, 9, 14);
    }
    let mut out = [0; KEY_LEN];
    let (out_words, _) = out.as_chunks_mut::<4>();
    for (bytes, word) in out_words
        .iter_mut()
        .zip(state[..4].iter().chain(&state[12..]))
    {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
    out
}

fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(16);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(12);
    state[a] = state[a].wrapping_add(state[b]);
    state[d] = (state[d] ^ state[a]).rotate_left(8);
    state[c] = state[c].wrapping_add(state[d]);
    state[b] = (state[b] ^ state[c]).rotate_left(7);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        let text: String = text.split_whitespace().collect();
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn hchacha20_matches_the_draft_test_vector() {
        // draft-irtf-cfrg-xchacha-03, section 2.2.1.
        let key: [u8; 32] = hex("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f")
            .try_into()
            .unwrap();
        let input: [u8; 16] = hex("000000090000004a0000000031415927").try_into().unwrap();
        assert_eq!(
            hchacha20(&key, &input).to_vec(),
            hex("82413b4227b27bfed30e42508a877d73a0f9e4d58a74a853c12ec41326d3ecdc")
        );
    }

    #[test]
    fn xchacha20_poly1305_matches_the_draft_test_vector() {
        // draft-irtf-cfrg-xchacha-03, appendix A.3.1.
        let plaintext = hex(
            "4c616469657320616e642047656e746c656d656e206f662074686520636c6173
            73206f66202739393a204966204920636f756c64206f6666657220796f75206f
            6e6c79206f6e652074697020666f7220746865206675747572652c2073756e73
            637265656e20776f756c642062652069742e",
        );
        let aad = hex("50515253c0c1c2c3c4c5c6c7");
        let key: [u8; 32] = hex("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f")
            .try_into()
            .unwrap();
        let nonce: [u8; 24] = hex("404142434445464748494a4b4c4d4e4f5051525354555657")
            .try_into()
            .unwrap();
        let expected = hex(
            "bd6d179d3e83d43b9576579493c0e939572a1700252bfaccbed2902c21396cbb
            731c7f1b0b4aa6440bf3a82f4eda7e39ae64c6708c54c216cb96b72e1213b452
            2f8c9ba40db5d945b11b69b982c1bb9e3f3fac2bc369488f76b2383565d3fff9
            21f9664c97637da9768812f615c68b13b52e
            c0875924c1c7987947deafd8780acf49",
        );
        let (sealing, nonce12) = xchacha_parts(&key, &nonce).unwrap();
        let mut buffer = plaintext.clone();
        sealing
            .seal_in_place_append_tag(nonce12, Aad::from(&aad), &mut buffer)
            .unwrap();
        assert_eq!(buffer, expected);
    }

    #[test]
    fn picks_aes_gcm_when_offered() {
        let both = vec![
            "aead_xchacha20_poly1305_rtpsize".to_owned(),
            "aead_aes256_gcm_rtpsize".to_owned(),
        ];
        assert_eq!(Mode::choose(&both), Some(Mode::Aes256Gcm));
        assert_eq!(Mode::choose(&both[..1]), Some(Mode::XChaCha20Poly1305));
        assert_eq!(Mode::choose(&["xsalsa20_poly1305".to_owned()]), None);
        assert_eq!(
            Mode::from_name("aead_aes256_gcm_rtpsize"),
            Some(Mode::Aes256Gcm)
        );
    }

    #[test]
    fn packets_round_trip_in_both_modes() {
        for mode in [Mode::Aes256Gcm, Mode::XChaCha20Poly1305] {
            let cipher = Cipher::new(mode, &[7; 32]).unwrap();
            let mut packet = vec![0x80, 0x78, 0, 1, 0, 0, 0, 2, 0, 0, 0, 3];
            packet.extend_from_slice(b"opus");
            cipher.seal(&mut packet, 12, 0x0102_0304).unwrap();
            assert_eq!(packet.len(), 12 + 4 + TAG_LEN + NONCE_SUFFIX_LEN);
            assert_eq!(&packet[packet.len() - 4..], &[1, 2, 3, 4]);
            assert_ne!(&packet[12..16], b"opus", "{mode:?} encrypts");
            let mut copy = packet.clone();
            assert_eq!(cipher.open(&mut copy, 12).unwrap(), b"opus");
            // The header is authenticated.
            packet[2] ^= 1;
            assert_eq!(cipher.open(&mut packet, 12), Err(CryptoError));
        }
        assert!(Cipher::new(Mode::Aes256Gcm, &[0; 16]).is_none());
        let cipher = Cipher::new(Mode::XChaCha20Poly1305, &[42; 32]).unwrap();
        assert!(
            !format!("{cipher:?}").contains("42"),
            "the key is not shown"
        );
        assert_eq!(cipher.open(&mut [0; 20], 12), Err(CryptoError));
    }
}
