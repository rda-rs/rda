//! The primitives on `wasm32`, from pure-Rust crates.

use ed25519_dalek::{Signature, VerifyingKey};
use hmac::{Hmac, KeyInit as _, Mac as _};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;

/// Whether `signature` is a valid Ed25519 signature of `message` under
/// the encoded public key `key`.
///
/// Uses the strict check (`verify_strict`): besides an unreduced scalar
/// (RFC 8032, section 5.1.7) and an invalid key encoding, it rejects keys
/// and signature points of small order, so no signature verifies under a
/// degenerate key.
pub(in crate::crypto) fn verify_ed25519(
    key: &[u8; 32],
    message: &[u8],
    signature: &[u8; 64],
) -> bool {
    let Ok(key) = VerifyingKey::from_bytes(key) else {
        return false;
    };
    key.verify_strict(message, &Signature::from_bytes(signature))
        .is_ok()
}

/// The public key of the key pair with the secret `seed`, and the signature
/// of `message` with it.
#[cfg(any(feature = "test-util", test))]
pub(in crate::crypto) fn sign_ed25519(seed: &[u8; 32], message: &[u8]) -> ([u8; 32], [u8; 64]) {
    use ed25519_dalek::{Signer as _, SigningKey};
    let key = SigningKey::from_bytes(seed);
    (key.verifying_key().to_bytes(), key.sign(message).to_bytes())
}

/// Whether `a` and `b` are equal, in time that does not depend on their
/// contents.
pub(in crate::crypto) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && bool::from(a.ct_eq(b))
}

/// The SHA-256 hash of `data`.
pub(in crate::crypto) fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// An HMAC-SHA256 key, ready to tag many messages.
#[derive(Clone)]
pub(in crate::crypto) struct HmacKey(Hmac<Sha256>);

impl HmacKey {
    /// The key for `secret`, of any length.
    pub(in crate::crypto) fn new(secret: &[u8]) -> Self {
        // HMAC takes keys of any length (longer ones are hashed first), so
        // this cannot fail.
        let Ok(mac) = Hmac::<Sha256>::new_from_slice(secret) else {
            unreachable!("HMAC accepts keys of every length")
        };
        Self(mac)
    }

    /// The tag of the concatenation of `parts`.
    pub(in crate::crypto) fn tag(&self, parts: &[&[u8]]) -> [u8; 32] {
        let mut mac = self.0.clone();
        for part in parts {
            mac.update(part);
        }
        mac.finalize().into_bytes().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::hex;

    fn bytes(text: &str) -> Vec<u8> {
        hex::decode_vec(text).unwrap()
    }

    fn array<const N: usize>(text: &str) -> [u8; N] {
        bytes(text).try_into().unwrap()
    }

    #[test]
    fn hashes_are_those_of_the_native_backend() {
        for length in [0, 1, 55, 56, 64, 1000] {
            let data = vec![b'a'; length];
            assert_eq!(sha256(&data), super::super::sha256(&data), "{length}");
        }
    }

    // RFC 8032, section 7.1, tests 1 to 3: (public key, message, signature).
    const RFC_8032: [(&str, &str, &str); 3] = [
        (
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
            "",
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        ),
        (
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
            "72",
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
             085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        ),
        (
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
            "af82",
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
             18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
        ),
    ];

    #[test]
    fn rfc_8032_vectors_verify_like_the_native_backend() {
        for (key, message, signature) in RFC_8032 {
            let key = array::<32>(key);
            let message = bytes(message);
            let signature = array::<64>(signature);
            assert!(verify_ed25519(&key, &message, &signature));
            assert!(super::super::verify_ed25519(&key, &message, &signature));
            let mut altered = message.clone();
            altered.push(0);
            assert!(!verify_ed25519(&key, &altered, &signature));
            let mut flipped = signature;
            flipped[0] ^= 1;
            assert!(!verify_ed25519(&key, &message, &flipped));
        }
    }

    // RFC 8032, section 5.1.7: the malleability case, a signature of "Test"
    // whose S is not reduced.
    #[test]
    fn an_unreduced_scalar_is_rejected() {
        let key = array::<32>("7d4d0e7f6153a69b6242b522abbee685fda4420f8834b108c3bdae369ef549fa");
        let signature = array::<64>(
            "7c38e026f29e14aabd059a0f2db8b0cd783040609a8be684db12f82a27774ab0\
             67654bce3832c2d76f8f6f5dafc08d9339d4eef676573336a5c51eb6f946b31d",
        );
        assert!(!verify_ed25519(&key, b"Test", &signature));
    }

    #[test]
    fn invalid_and_small_order_keys_verify_nothing() {
        // y = p + 1 is not a canonical point encoding (RFC 8032, 5.1.3).
        let mut y_equals_p_plus_one = [0xff; 32];
        y_equals_p_plus_one[0] = 0xee;
        y_equals_p_plus_one[31] = 0x7f;
        // The identity point (y = 1), of order one.
        let mut identity = [0; 32];
        identity[0] = 1;
        for key in [y_equals_p_plus_one, identity] {
            assert!(!verify_ed25519(&key, b"", &[0; 64]));
            assert!(!verify_ed25519(&key, b"", &[0xff; 64]));
        }
        // The identity key with R = identity and S = 0 satisfies the
        // verification equation for every message; the strict check
        // still refuses it.
        let mut forged = [0; 64];
        forged[0] = 1;
        assert!(!verify_ed25519(&identity, b"any message", &forged));
    }

    #[test]
    fn signatures_made_by_aws_lc_verify() {
        use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair as _};
        let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let key: [u8; 32] = pair.public_key().as_ref().try_into().unwrap();
        // A Discord-shaped signed message: the timestamp header's text
        // followed by the raw body.
        let message = br#"1700000000{"type":1}"#;
        let signature: [u8; 64] = pair.sign(message).as_ref().try_into().unwrap();
        assert!(verify_ed25519(&key, message, &signature));
        assert_eq!(sign_ed25519(&[7; 32], message), (key, signature));
        assert!(!verify_ed25519(
            &key,
            br#"1700000001{"type":1}"#,
            &signature
        ));
    }

    // RFC 4231, section 4, test cases 1, 2 and 6.
    #[test]
    fn hmac_matches_rfc_4231_and_the_native_backend() {
        let cases: [(&[u8], &[u8], &str); 3] = [
            (
                &[0x0b; 20],
                b"Hi There",
                "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
            ),
            (
                b"Jefe",
                b"what do ya want for nothing?",
                "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
            ),
            (
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First",
                "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54",
            ),
        ];
        for (key, data, expected) in cases {
            let tag = HmacKey::new(key).tag(&[data]);
            assert_eq!(tag.to_vec(), bytes(expected));
            let (head, tail) = data.split_at(data.len() / 2);
            assert_eq!(HmacKey::new(key).tag(&[head, tail]), tag, "split input");
            assert_eq!(super::super::HmacKey::new(key).tag(&[data]), tag);
        }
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
