//! The primitives on native targets, from aws-lc-rs.

use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};
use aws_lc_rs::{constant_time, hmac};

/// Whether `signature` is a valid Ed25519 signature of `message` under
/// the encoded public key `key`.
///
/// aws-lc rejects signatures whose scalar is not reduced (RFC 8032,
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

/// Whether `a` and `b` are equal, in time that does not depend on their
/// contents.
pub(in crate::crypto) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    constant_time::verify_slices_are_equal(a, b).is_ok()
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
