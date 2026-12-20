//! Secure random bytes and authenticated encryption (AES-256-GCM).

use std::fmt;

use super::backend;

/// The length of an [`AeadKey`]: 256 bits.
pub const AEAD_KEY_LEN: usize = 32;

/// The length of the random nonce at the start of every sealed message.
pub const AEAD_NONCE_LEN: usize = 12;

/// The length of the authentication tag at the end of every sealed message.
pub const AEAD_TAG_LEN: usize = 16;

/// Fills `dest` with bytes from the operating system's cryptographically
/// secure random source.
///
/// Use it for anything an attacker must not guess: OAuth2 `state` values,
/// PKCE code verifiers, keys and nonces. It is not a seeded generator; two
/// calls never repeat in practice.
///
/// Only on native targets.
///
/// # Errors
///
/// Returns [`RandomError`] when the operating system's source fails, which
/// on a working system does not happen. Do not fall back to a weaker
/// source: report the error.
///
/// # Examples
///
/// ```
/// let mut state = [0; 16];
/// rda_rt::crypto::fill_random(&mut state)?;
/// # Ok::<(), rda_rt::crypto::RandomError>(())
/// ```
pub fn fill_random(dest: &mut [u8]) -> Result<(), RandomError> {
    if backend::fill_random(dest) {
        Ok(())
    } else {
        Err(RandomError)
    }
}

/// The operating system's secure random source failed (see
/// [`fill_random`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RandomError;

impl fmt::Display for RandomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the operating system's secure random number generator failed")
    }
}

impl std::error::Error for RandomError {}

/// An AES-256-GCM key that encrypts and authenticates messages.
///
/// [`seal`](Self::seal) encrypts a message under a fresh random nonce and
/// returns `nonce || ciphertext || tag`; [`open`](Self::open) checks the
/// tag and returns the message. The *associated data* (`aad`) is
/// authenticated but not encrypted: put there what the message must be
/// bound to, such as the key it is stored under, so that a sealed message
/// copied to another place fails to open.
///
/// Random 96-bit nonces are safe for up to about 2³² messages under one
/// key; rotate the key well before that.
///
/// `Debug` does not show the key. Only on native targets, from the TLS
/// backend's library.
///
/// # Examples
///
/// ```
/// use rda_rt::crypto::AeadKey;
///
/// let key = AeadKey::new(&[7; 32]);
/// let sealed = key.seal(b"user:42", b"a secret")?;
/// assert_eq!(key.open(b"user:42", &sealed)?, b"a secret");
/// // Bound to its associated data.
/// assert!(key.open(b"user:43", &sealed).is_err());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub struct AeadKey(backend::AesGcmKey);

impl AeadKey {
    /// The key made of `key`, which must be secret and random, such as
    /// the output of [`fill_random`] or `openssl rand -base64 32`.
    pub fn new(key: &[u8; AEAD_KEY_LEN]) -> Self {
        Self(backend::AesGcmKey::new(key))
    }

    /// Encrypts `message` and authenticates it together with `aad`.
    ///
    /// Returns the random nonce, the ciphertext and the tag, in that order:
    /// [`AEAD_NONCE_LEN`] + `message.len()` + [`AEAD_TAG_LEN`] bytes.
    ///
    /// # Errors
    ///
    /// [`AeadError::Random`] when no nonce could be drawn (see
    /// [`fill_random`]), [`AeadError::Seal`] when the backend refused the
    /// message (larger than AES-GCM allows, about 64 GiB).
    pub fn seal(&self, aad: &[u8], message: &[u8]) -> Result<Vec<u8>, AeadError> {
        let mut nonce = [0; AEAD_NONCE_LEN];
        fill_random(&mut nonce).map_err(|_| AeadError::Random)?;
        let mut buffer = message.to_vec();
        if !self.0.seal(nonce, aad, &mut buffer) {
            return Err(AeadError::Seal);
        }
        let mut sealed = Vec::with_capacity(AEAD_NONCE_LEN + buffer.len());
        sealed.extend_from_slice(&nonce);
        sealed.append(&mut buffer);
        Ok(sealed)
    }

    /// Checks and decrypts a message made by [`seal`](Self::seal) with the
    /// same key and the same `aad`.
    ///
    /// # Errors
    ///
    /// [`AeadError::Open`] when `sealed` is too short, was changed, was
    /// sealed under another key or with other associated data. The cases
    /// are indistinguishable by design.
    pub fn open(&self, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>, AeadError> {
        if sealed.len() < AEAD_NONCE_LEN + AEAD_TAG_LEN {
            return Err(AeadError::Open);
        }
        let (nonce, rest) = sealed.split_at(AEAD_NONCE_LEN);
        let mut nonce_bytes = [0; AEAD_NONCE_LEN];
        nonce_bytes.copy_from_slice(nonce);
        let mut buffer = rest.to_vec();
        if self.0.open(nonce_bytes, aad, &mut buffer) {
            Ok(buffer)
        } else {
            Err(AeadError::Open)
        }
    }
}

impl fmt::Debug for AeadKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AeadKey(***)")
    }
}

/// Why [`AeadKey::seal`] or [`AeadKey::open`] failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AeadError {
    /// No random nonce could be drawn.
    Random,
    /// The message could not be encrypted.
    Seal,
    /// The sealed message is damaged, forged, or belongs to another key or
    /// other associated data.
    Open,
}

impl fmt::Display for AeadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Random => "no random nonce could be drawn for encryption",
            Self::Seal => "the message could not be encrypted",
            Self::Open => {
                "the encrypted message failed authentication: it was changed, or it belongs \
                 to another key or place"
            }
        })
    }
}

impl std::error::Error for AeadError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_bytes_differ_between_calls() {
        let mut a = [0; 32];
        let mut b = [0; 32];
        fill_random(&mut a).unwrap();
        fill_random(&mut b).unwrap();
        assert_ne!(a, b);
        assert_ne!(a, [0; 32]);
    }

    #[test]
    fn sealed_messages_open_and_carry_nonce_and_tag() {
        let key = AeadKey::new(&[1; 32]);
        let sealed = key.seal(b"aad", b"hello").unwrap();
        assert_eq!(sealed.len(), AEAD_NONCE_LEN + 5 + AEAD_TAG_LEN);
        assert_eq!(key.open(b"aad", &sealed).unwrap(), b"hello");
        // A fresh nonce every time.
        assert_ne!(key.seal(b"aad", b"hello").unwrap(), sealed);
        let empty = key.seal(b"", b"").unwrap();
        assert_eq!(key.open(b"", &empty).unwrap(), b"");
    }

    #[test]
    fn tampering_another_key_or_aad_fails() {
        let key = AeadKey::new(&[1; 32]);
        let sealed = key.seal(b"aad", b"hello").unwrap();
        for index in 0..sealed.len() {
            let mut changed = sealed.clone();
            changed[index] ^= 0x01;
            assert_eq!(key.open(b"aad", &changed), Err(AeadError::Open));
        }
        assert_eq!(
            AeadKey::new(&[2; 32]).open(b"aad", &sealed),
            Err(AeadError::Open)
        );
        assert_eq!(key.open(b"other", &sealed), Err(AeadError::Open));
        assert_eq!(key.open(b"aad", &sealed[..27]), Err(AeadError::Open));
        assert_eq!(format!("{key:?}"), "AeadKey(***)");
    }

    // The output is plain AES-256-GCM with the nonce in front: aws-lc-rs,
    // used directly, opens what the selected backend sealed and the other
    // way round.
    #[test]
    fn interoperates_with_plain_aes_256_gcm() {
        use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};

        let bytes = [9; 32];
        let ours = AeadKey::new(&bytes);
        let theirs = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &bytes).unwrap());

        let sealed = ours.seal(b"aad", b"message").unwrap();
        let (nonce, rest) = sealed.split_at(AEAD_NONCE_LEN);
        let mut buffer = rest.to_vec();
        let nonce = Nonce::try_assume_unique_for_key(nonce).unwrap();
        let plain = theirs
            .open_in_place(nonce, Aad::from(&b"aad"[..]), &mut buffer)
            .unwrap();
        assert_eq!(plain, b"message");

        let mut buffer = b"reply".to_vec();
        let nonce = [3; AEAD_NONCE_LEN];
        theirs
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(&b"aad"[..]),
                &mut buffer,
            )
            .unwrap();
        let mut sealed = nonce.to_vec();
        sealed.extend_from_slice(&buffer);
        assert_eq!(ours.open(b"aad", &sealed).unwrap(), b"reply");
    }
}
