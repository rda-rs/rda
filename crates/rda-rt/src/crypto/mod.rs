//! Cryptography for Discord-facing code: request signatures and signed IDs.
//!
//! On native targets every primitive comes from the library of the TLS
//! backend: [aws-lc-rs](https://docs.rs/aws-lc-rs) with the feature
//! `tls-aws-lc` (which wins when both are on), [ring](https://docs.rs/ring)
//! with `tls-ring`; one of them must be on. On `wasm32`, where neither
//! builds, the same operations come from pure-Rust crates: `ed25519-dalek`
//! (strict verification), `hmac` with `sha2`, and `subtle`. Nothing here implements
//! cryptography by hand, and no backend type appears in this API, so the
//! backend can change without breaking callers.
//!
//! - [`RequestVerifier`] checks the Ed25519 signature Discord puts on every
//!   HTTP interaction and every webhook event, together with a replay window
//!   on the signed timestamp. An HTTP endpoint calls it before it parses the
//!   body and answers `401 Unauthorized` when it fails.
//!   With the feature `test-util`, `RequestSigner` signs requests as Discord
//!   does, for the tests of such an endpoint.
//! - [`CustomIdSigner`] signs component custom IDs with HMAC-SHA256 and an
//!   optional expiry, so a click can prove the ID came from the bot and is
//!   still valid. It supports key rotation and fits Discord's 100-character
//!   limit.
//! - [`sha256`], [`hmac_sha256`] and [`constant_time_eq`] are the building
//!   blocks for hashes and message authentication codes (MACs) elsewhere in
//!   RDA.
//! - On native targets, [`fill_random`] draws secure random bytes and
//!   [`AeadKey`] encrypts and authenticates data at rest (AES-256-GCM),
//!   such as stored OAuth2 tokens.
//!
//! The module needs the `crypto` feature. It works the same on every
//! target, so an HTTP interactions endpoint on a serverless `wasm32`
//! platform checks requests exactly like a native server.

#[cfg(not(target_arch = "wasm32"))]
mod aead;
mod backend;
mod ed25519;
mod hex;
#[cfg(feature = "test-util")]
mod request_signer;
mod signed_id;

#[cfg(not(target_arch = "wasm32"))]
pub use aead::{
    AEAD_KEY_LEN, AEAD_NONCE_LEN, AEAD_TAG_LEN, AeadError, AeadKey, RandomError, fill_random,
};
pub use ed25519::{
    DEFAULT_TIMESTAMP_WINDOW, PublicKey, PublicKeyError, RequestVerifier, SIGNATURE_HEADER,
    TIMESTAMP_HEADER, VerifyError,
};
#[cfg(feature = "test-util")]
pub use request_signer::RequestSigner;
pub use signed_id::{
    CustomIdSigner, EXPIRY_LEN, MAX_BODY_LEN, MAX_BODY_LEN_WITH_EXPIRY, MAX_CUSTOM_ID_LEN,
    MIN_SECRET_LEN, SIGNATURE_LEN, SignError, SignedIdError, SigningKey, SigningKeyError,
    VerifiedId,
};

/// The SHA-256 hash of `data`, such as the checksum of a file or of a request
/// that is signed.
///
/// Not for passwords, which need a slow hash with a salt, and not to prove who
/// wrote something, which is what [`hmac_sha256`] does.
///
/// # Examples
///
/// ```
/// let hash = rda_rt::crypto::sha256(b"abc");
/// assert_eq!(hash[..4], [0xba, 0x78, 0x16, 0xbf]);
/// ```
#[must_use]
pub fn sha256(data: &[u8]) -> [u8; 32] {
    backend::sha256(data)
}

/// The HMAC-SHA256 tag of `data` under `key` (RFC 2104 with SHA-256).
///
/// Keys of any length are accepted, as HMAC defines: longer than 64 bytes
/// are hashed first, shorter are padded. For a new secret use at least 32
/// random bytes (the output size).
///
/// To check a tag, compute the expected one and compare with
/// [`constant_time_eq`], never with `==`, which returns early at the first
/// difference and so leaks how much of a forged tag was right.
///
/// # Examples
///
/// ```
/// use rda_rt::crypto::{constant_time_eq, hmac_sha256};
///
/// let tag = hmac_sha256(b"a key of at least thirty-two bytes", b"message");
/// assert!(constant_time_eq(&tag, &hmac_sha256(b"a key of at least thirty-two bytes", b"message")));
/// assert!(!constant_time_eq(&tag, &hmac_sha256(b"another key", b"message")));
/// ```
#[must_use]
pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    backend::HmacKey::new(key).tag(&[data])
}

/// Whether `a` and `b` are equal, in time that does not depend on their
/// contents.
///
/// Use it to compare MACs, tags and other secrets. The time does depend on
/// the lengths, and slices of different length are unequal at once; lengths
/// of MACs are public, so this leaks nothing.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    backend::constant_time_eq(a, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(hex: &str) -> Vec<u8> {
        hex::decode_vec(hex).unwrap()
    }

    // Known answers from RFC 4231, section 4 (HMAC-SHA-256 lines).
    #[test]
    fn hmac_sha256_matches_rfc_4231() {
        let cases: [(&[u8], &[u8], &str); 3] = [
            // Test case 1.
            (
                &[0x0b; 20],
                b"Hi There",
                "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
            ),
            // Test case 2: a key shorter than the output.
            (
                b"Jefe",
                b"what do ya want for nothing?",
                "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
            ),
            // Test case 6: a key longer than the block size.
            (
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First",
                "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
            ),
        ];
        for (key, data, expected) in cases {
            assert_eq!(hmac_sha256(key, data).to_vec(), bytes(expected));
        }
    }

    // RFC 4231 test case 5 publishes the tag truncated to 128 bits; truncation
    // is a prefix of the full tag.
    #[test]
    fn truncated_tag_is_a_prefix_matching_rfc_4231_case_5() {
        let tag = hmac_sha256(&[0x0c; 20], b"Test With Truncation");
        assert_eq!(
            tag[..16].to_vec(),
            bytes("a3b6167473100ee06e0c796c2955552b")
        );
    }

    #[test]
    fn constant_time_eq_compares_contents_and_lengths() {
        assert!(constant_time_eq(b"", b""));
        assert!(constant_time_eq(b"tag", b"tag"));
        assert!(!constant_time_eq(b"tag", b"taG"));
        assert!(!constant_time_eq(b"tag", b"ta"));
        assert!(!constant_time_eq(b"tag", b"tags"));
    }
}
