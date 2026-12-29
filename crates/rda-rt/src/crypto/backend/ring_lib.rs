//! The primitives on native targets, from ring.

use ring::signature::{ED25519, UnparsedPublicKey};
use ring::{aead, digest, hmac};
use subtle::ConstantTimeEq as _;

/// Whether `signature` is a valid Ed25519 signature of `message` under
/// the encoded public key `key`.
///
/// ring rejects signatures whose scalar is not reduced (RFC 8032,
/// section 5.1.7) and keys that are not a valid point encoding.
pub(in crate::crypto) fn verify_ed25519(
    key: &[u8; 32],
    message: &[u8],
    signature: &[u8; 64],
) -> bool {
    UnparsedPublicKey::new(&ED25519, key)
        .verify(message, signature)
        .is_ok()
}

/// The public key of the key pair with the secret `seed`, and the signature
/// of `message` with it.
#[cfg(feature = "test-util")]
pub(in crate::crypto) fn sign_ed25519(seed: &[u8; 32], message: &[u8]) -> ([u8; 32], [u8; 64]) {
    use ring::signature::{Ed25519KeyPair, KeyPair as _};
    let pair = Ed25519KeyPair::from_seed_unchecked(seed).expect("a seed is 32 bytes of any value");
    let mut key = [0; 32];
    key.copy_from_slice(pair.public_key().as_ref());
    let mut signature = [0; 64];
    signature.copy_from_slice(pair.sign(message).as_ref());
    (key, signature)
}

/// Whether `a` and `b` are equal, in time that does not depend on their
/// contents.
pub(in crate::crypto) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

/// The SHA-256 hash of `data`.
pub(in crate::crypto) fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0; 32];
    out.copy_from_slice(digest::digest(&digest::SHA256, data).as_ref());
    out
}

/// An HMAC-SHA256 key, ready to tag many messages.
#[derive(Clone)]
pub(in crate::crypto) struct HmacKey(hmac::Key);

impl HmacKey {
    /// The key for `secret`, of any length.
    pub(in crate::crypto) fn new(secret: &[u8]) -> Self {
        Self(hmac::Key::new(hmac::HMAC_SHA256, secret))
    }

    /// The tag of the concatenation of `parts`.
    pub(in crate::crypto) fn tag(&self, parts: &[&[u8]]) -> [u8; 32] {
        let mut context = hmac::Context::with_key(&self.0);
        for part in parts {
            context.update(part);
        }
        let mut out = [0; 32];
        out.copy_from_slice(context.sign().as_ref());
        out
    }
}

/// Fills `dest` from the operating system's secure random source; `false`
/// when the source failed.
pub(in crate::crypto) fn fill_random(dest: &mut [u8]) -> bool {
    use ring::rand::SecureRandom as _;
    ring::rand::SystemRandom::new().fill(dest).is_ok()
}

/// An AES-256-GCM key.
pub(in crate::crypto) struct AesGcmKey(aead::LessSafeKey);

impl AesGcmKey {
    /// The key for 32 key bytes.
    pub(in crate::crypto) fn new(key: &[u8; 32]) -> Self {
        // A 32-byte key is always valid for AES-256-GCM.
        let unbound = aead::UnboundKey::new(&aead::AES_256_GCM, key)
            .unwrap_or_else(|_| unreachable!("AES-256-GCM takes 32-byte keys"));
        Self(aead::LessSafeKey::new(unbound))
    }

    /// Encrypts `buffer` in place and appends the 16-byte tag.
    pub(in crate::crypto) fn seal(
        &self,
        nonce: [u8; 12],
        aad: &[u8],
        buffer: &mut Vec<u8>,
    ) -> bool {
        self.0
            .seal_in_place_append_tag(
                aead::Nonce::assume_unique_for_key(nonce),
                aead::Aad::from(aad),
                buffer,
            )
            .is_ok()
    }

    /// Checks the tag at the end of `buffer` and decrypts it in place,
    /// leaving only the plaintext; `false` when the tag does not match.
    pub(in crate::crypto) fn open(
        &self,
        nonce: [u8; 12],
        aad: &[u8],
        buffer: &mut Vec<u8>,
    ) -> bool {
        let Ok(plain) = self.0.open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(aad),
            buffer,
        ) else {
            return false;
        };
        let len = plain.len();
        buffer.truncate(len);
        true
    }
}
