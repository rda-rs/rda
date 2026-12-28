//! Ed25519 request verification: RFC 8032 vectors, Discord-shaped requests and
//! the timestamp window.
#![cfg(all(feature = "crypto", feature = "test-util", not(target_arch = "wasm32")))]

use std::sync::Arc;

use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
use rda_base::time::{JumpKind, Wall, secs};
use rda_rt::crypto::{PublicKey, RequestSigner, RequestVerifier, VerifyError};
use rda_rt::test::TestClock;

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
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

fn signature(hex: &str) -> [u8; 64] {
    unhex(hex).try_into().unwrap()
}

#[test]
fn rfc_8032_vectors_verify_and_tampering_fails() {
    for (key, message, sig) in RFC_8032 {
        let key = PublicKey::from_hex(key).unwrap();
        let message = unhex(message);
        let sig = signature(sig);
        assert!(key.verify(&message, &sig));
        let mut altered = message.clone();
        altered.push(0);
        assert!(!key.verify(&altered, &sig));
        let mut flipped = sig;
        flipped[0] ^= 1;
        assert!(!key.verify(&message, &flipped));
    }
}

// RFC 8032, section 5.1.7: S must be below the group order, or a valid
// signature could be turned into a second one by adding the order to S. The
// vector is the malleability case from aws-lc's Ed25519 tests: a signature of
// "Test" whose S is unreduced.
#[test]
fn signature_with_unreduced_scalar_is_rejected() {
    let key =
        PublicKey::from_hex("7d4d0e7f6153a69b6242b522abbee685fda4420f8834b108c3bdae369ef549fa")
            .unwrap();
    let sig = signature(
        "7c38e026f29e14aabd059a0f2db8b0cd783040609a8be684db12f82a27774ab0\
         67654bce3832c2d76f8f6f5dafc08d9339d4eef676573336a5c51eb6f946b31d",
    );
    assert!(!key.verify(b"Test", &sig));
}

const NOW_SECS: i64 = 1_765_000_000;
const BODY: &[u8] = br#"{"type":1,"id":"1","application_id":"2","token":"t","version":1}"#;

struct Fixture {
    pair: Ed25519KeyPair,
    clock: TestClock,
    verifier: RequestVerifier,
}

fn fixture() -> Fixture {
    let pair = Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
    let key = PublicKey::from_bytes(pair.public_key().as_ref().try_into().unwrap());
    let clock = TestClock::new(Wall::from_unix_millis(NOW_SECS * 1000));
    let verifier = RequestVerifier::new(key, Arc::new(clock.clone()));
    Fixture {
        pair,
        clock,
        verifier,
    }
}

impl Fixture {
    /// Signs like Discord: the timestamp text followed by the raw body.
    fn sign(&self, timestamp: &str, body: &[u8]) -> String {
        hex(self
            .pair
            .sign(&[timestamp.as_bytes(), body].concat())
            .as_ref())
    }
}

/// What `RequestSigner` makes is what aws-lc makes, with both of its own keys.
#[test]
fn the_signer_for_tests_signs_like_discord() {
    let f = fixture();
    let signer = RequestSigner::from_seed([7; 32]);
    let now = Wall::from_unix_millis(NOW_SECS * 1000 + 999);
    let ts = NOW_SECS.to_string();
    let [(signature_name, signature), (timestamp_name, timestamp)] = signer.headers(now, BODY);
    assert_eq!((signature, timestamp), (f.sign(&ts, BODY), ts));
    assert_eq!(signature_name, rda_rt::crypto::SIGNATURE_HEADER);
    assert_eq!(timestamp_name, rda_rt::crypto::TIMESTAMP_HEADER);
    assert_eq!(signer.public_key(), *f.verifier.public_key());
    assert_ne!(RequestSigner::new().public_key(), signer.public_key());
}

#[tokio::test(start_paused = true)]
async fn accepts_a_signed_request_and_rejects_altered_ones() {
    let f = fixture();
    let ts = NOW_SECS.to_string();
    let sig = f.sign(&ts, BODY);
    assert_eq!(f.verifier.verify(&sig, &ts, BODY), Ok(()));
    assert_eq!(f.verifier.verify(&sig.to_uppercase(), &ts, BODY), Ok(()));

    // A body that was parsed and serialized again (here: one added space).
    let reserialized = br#"{"type": 1,"id":"1","application_id":"2","token":"t","version":1}"#;
    assert_eq!(
        f.verifier.verify(&sig, &ts, reserialized),
        Err(VerifyError::BadSignature)
    );
    // The timestamp is part of the signed message.
    let other_ts = (NOW_SECS + 1).to_string();
    assert_eq!(
        f.verifier.verify(&sig, &other_ts, BODY),
        Err(VerifyError::BadSignature)
    );
    // A different application's key.
    let other = PublicKey::from_hex(RFC_8032[0].0).unwrap();
    let foreign = RequestVerifier::new(other, Arc::new(f.clock.clone()));
    assert_eq!(
        foreign.verify(&sig, &ts, BODY),
        Err(VerifyError::BadSignature)
    );
}

#[tokio::test(start_paused = true)]
async fn malformed_headers_are_rejected_before_the_signature_check() {
    let f = fixture();
    let ts = NOW_SECS.to_string();
    let sig = f.sign(&ts, BODY);
    for bad in [
        "",
        &sig[..126],
        &format!("{sig}00"),
        &format!("+{}", &sig[1..]),
    ] {
        assert_eq!(
            f.verifier.verify(bad, &ts, BODY),
            Err(VerifyError::MalformedSignature)
        );
    }
    // A signed but non-numeric timestamp is still refused.
    let sig = f.sign("soon", BODY);
    assert_eq!(
        f.verifier.verify(&sig, "soon", BODY),
        Err(VerifyError::MalformedTimestamp)
    );
}

#[tokio::test(start_paused = true)]
async fn timestamp_window_follows_the_clock() {
    let f = fixture();
    let check = |ts: i64| {
        let ts = ts.to_string();
        f.verifier.verify(&f.sign(&ts, BODY), &ts, BODY)
    };
    // The default window is 15 s either way, inclusive.
    assert_eq!(check(NOW_SECS - 15), Ok(()));
    assert_eq!(check(NOW_SECS + 15), Ok(()));
    assert!(matches!(
        check(NOW_SECS - 16),
        Err(VerifyError::OutsideWindow { .. })
    ));
    assert!(matches!(
        check(NOW_SECS + 16),
        Err(VerifyError::OutsideWindow { .. })
    ));

    // Time passes: a request captured now is a replay 20 s later.
    let ts = NOW_SECS.to_string();
    let sig = f.sign(&ts, BODY);
    f.clock.advance(secs(20)).await;
    assert_eq!(
        f.verifier.verify(&sig, &ts, BODY),
        Err(VerifyError::outside_window(
            Wall::from_unix_millis(NOW_SECS * 1000),
            Wall::from_unix_millis((NOW_SECS + 20) * 1000),
        ))
    );
    // An NTP correction back into range makes it fresh again.
    f.clock.jump_wall(JumpKind::Backward, secs(10));
    assert_eq!(f.verifier.verify(&sig, &ts, BODY), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn window_is_configurable() {
    let f = fixture();
    let wide = f.verifier.clone().timestamp_window(secs(60));
    let ts = (NOW_SECS - 45).to_string();
    let sig = f.sign(&ts, BODY);
    assert!(matches!(
        f.verifier.verify(&sig, &ts, BODY),
        Err(VerifyError::OutsideWindow { .. })
    ));
    assert_eq!(wide.verify(&sig, &ts, BODY), Ok(()));
    let at = Wall::from_unix_millis((NOW_SECS - 45) * 1000);
    assert_eq!(f.verifier.verify_at(&sig, &ts, BODY, at), Ok(()));
}
