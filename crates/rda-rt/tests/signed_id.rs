//! Signed custom IDs: round trips, budget, tampering, expiry and rotation.
#![cfg(all(feature = "crypto", feature = "test-util", not(target_arch = "wasm32")))]

use std::sync::Arc;

use rda_base::time::{Wall, mins, secs};
use rda_rt::crypto::{
    CustomIdSigner, MAX_BODY_LEN, MAX_BODY_LEN_WITH_EXPIRY, MAX_CUSTOM_ID_LEN, SignError,
    SignedIdError, SigningKey, SigningKeyError,
};
use rda_rt::test::TestClock;

/// 2026-01-01T00:00:00Z.
const START: i64 = 1_767_225_600_000;
const SECRET_A: &[u8; 32] = b"first secret, thirty-two bytes!!";
const SECRET_B: &[u8; 32] = b"second secret, also 32 bytes....";
const CONTEXT: &[u8] = b"app 1, guild 2";

fn key(id: char, secret: &[u8]) -> SigningKey {
    SigningKey::new(id, secret).unwrap()
}

fn signer(clock: &TestClock) -> CustomIdSigner {
    CustomIdSigner::new(key('A', SECRET_A), Arc::new(clock.clone()))
}

fn clock() -> TestClock {
    TestClock::new(Wall::from_unix_millis(START))
}

#[tokio::test(start_paused = true)]
async fn round_trips_with_and_without_expiry() {
    let clock = clock();
    let signer = signer(&clock);

    let id = signer.sign("vote:7:yes", CONTEXT, None).unwrap();
    assert_eq!(id.len(), "vote:7:yes".len() + 13);
    assert!(id.starts_with("vote:7:yes~A"));
    let verified = signer.verify(&id, CONTEXT).unwrap();
    assert_eq!(
        (verified.body, verified.expires_at, verified.key_id),
        ("vote:7:yes", None, 'A')
    );

    let id = signer.sign("vote:7:yes", CONTEXT, Some(mins(10))).unwrap();
    assert_eq!(id.len(), "vote:7:yes".len() + 18);
    let verified = signer.verify(&id, CONTEXT).unwrap();
    assert_eq!(
        verified.expires_at,
        Some(Wall::from_unix_millis(START + 600_000))
    );

    // Bodies may contain the separator and any text.
    let id = signer.sign("a~b~Straße", CONTEXT, Some(mins(1))).unwrap();
    assert_eq!(signer.verify(&id, CONTEXT).unwrap().body, "a~b~Straße");
    let id = signer.sign("", CONTEXT, None).unwrap();
    assert_eq!(signer.verify(&id, CONTEXT).unwrap().body, "");
}

#[tokio::test(start_paused = true)]
async fn longest_bodies_fit_discords_limit_exactly() {
    let clock = clock();
    let signer = signer(&clock);
    let body = "x".repeat(MAX_BODY_LEN);
    assert_eq!(
        signer.sign(&body, CONTEXT, None).unwrap().len(),
        MAX_CUSTOM_ID_LEN
    );
    let body = "x".repeat(MAX_BODY_LEN_WITH_EXPIRY);
    assert_eq!(
        signer.sign(&body, CONTEXT, Some(mins(5))).unwrap().len(),
        MAX_CUSTOM_ID_LEN
    );

    let too_long = "x".repeat(MAX_BODY_LEN_WITH_EXPIRY + 1);
    assert!(matches!(
        signer.sign(&too_long, CONTEXT, Some(mins(5))),
        Err(SignError::TooLong {
            len: 83,
            max: 82,
            ..
        })
    ));
    // Characters outside the BMP count as two UTF-16 units.
    let wide = "\u{1F600}".repeat(44);
    assert!(matches!(
        signer.sign(&wide, CONTEXT, None),
        Err(SignError::TooLong {
            len: 88,
            max: 87,
            ..
        })
    ));
}

#[tokio::test(start_paused = true)]
async fn any_change_breaks_the_signature() {
    let clock = clock();
    let signer = signer(&clock);
    let id = signer.sign("ban:42", CONTEXT, Some(mins(10))).unwrap();

    assert_eq!(
        signer.verify(&id, b"app 1, guild 3"),
        Err(SignedIdError::BadSignature)
    );
    assert_eq!(
        signer.verify(&id.replacen("ban:42", "ban:43", 1), CONTEXT),
        Err(SignedIdError::BadSignature)
    );
    // Flip every suffix character after the key ID in turn, including the
    // expiry: a later expiry must not be forgeable.
    let tail = id.len() - 16;
    for at in tail..id.len() {
        let mut bytes = id.clone().into_bytes();
        bytes[at] = if bytes[at] == b'Q' { b'R' } else { b'Q' };
        let altered = String::from_utf8(bytes).unwrap();
        assert_eq!(
            signer.verify(&altered, CONTEXT),
            Err(SignedIdError::BadSignature),
            "{at}"
        );
    }
    // Dropping the expiry is a different message, not a longer-lived ID.
    assert_eq!(
        signer.verify(&id[..id.len() - 5], CONTEXT),
        Err(SignedIdError::BadSignature)
    );
}

#[tokio::test(start_paused = true)]
async fn non_canonical_tag_encoding_is_rejected() {
    let clock = clock();
    let signer = signer(&clock);
    let id = signer.sign("ping", CONTEXT, None).unwrap();
    // The last tag character carries two always-zero bits; setting one of
    // them decodes to the same 64 bits but is not the canonical text.
    let last = id.as_bytes()[id.len() - 1];
    let position = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"
        .iter()
        .position(|&c| c == last)
        .unwrap();
    assert_eq!(position % 4, 0);
    let twin = char::from(
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_"[position + 1],
    );
    let altered = format!("{}{twin}", &id[..id.len() - 1]);
    assert_eq!(
        signer.verify(&altered, CONTEXT),
        Err(SignedIdError::BadSignature)
    );
}

#[tokio::test(start_paused = true)]
async fn malformed_ids_are_reported_as_such() {
    let clock = clock();
    let signer = signer(&clock);
    let id = signer.sign("ping", CONTEXT, None).unwrap();
    for bad in [
        "ping",
        "ping~",
        &id[..id.len() - 1],
        &format!("{id}A"),
        &format!("{}=", &id[..id.len() - 1]),
        &id.replacen("~A", "~*", 1),
    ] {
        assert_eq!(
            signer.verify(bad, CONTEXT),
            Err(SignedIdError::Malformed),
            "{bad}"
        );
    }
    assert_eq!(
        signer.verify(&id.replacen("~A", "~Z", 1), CONTEXT),
        Err(SignedIdError::UnknownKey)
    );
}

#[tokio::test(start_paused = true)]
async fn expiry_follows_the_clock_with_minute_resolution() {
    let clock = clock();
    let signer = signer(&clock);
    // 90 s rounds up to two minutes.
    let id = signer.sign("ping", CONTEXT, Some(secs(90))).unwrap();
    let expires = Wall::from_unix_millis(START + 120_000);
    assert_eq!(
        signer.verify(&id, CONTEXT).unwrap().expires_at,
        Some(expires)
    );
    clock.advance(secs(119)).await;
    assert!(signer.verify(&id, CONTEXT).is_ok());
    clock.advance(secs(1)).await;
    assert!(matches!(
        signer.verify(&id, CONTEXT),
        Err(SignedIdError::Expired { at, .. }) if at == expires
    ));
    assert!(
        signer
            .verify_at(&id, CONTEXT, Wall::from_unix_millis(START))
            .is_ok()
    );

    let before_2015 = Wall::from_unix_millis(0);
    assert_eq!(
        signer.sign_until("ping", CONTEXT, Some(before_2015)),
        Err(SignError::ExpiryOutOfRange)
    );
}

#[tokio::test(start_paused = true)]
async fn rotation_verifies_old_ids_until_retirement() {
    let clock = clock();
    let old = signer(&clock);
    let old_id = old.sign("ping", CONTEXT, None).unwrap();

    let retire_at = Wall::from_unix_millis(START + 3_600_000);
    let rotated = CustomIdSigner::new(key('B', SECRET_B), Arc::new(clock.clone()))
        .with_previous(key('A', SECRET_A), Some(retire_at))
        .unwrap();
    let new_id = rotated.sign("ping", CONTEXT, None).unwrap();
    assert!(new_id.starts_with("ping~B"));
    assert_eq!(rotated.verify(&old_id, CONTEXT).unwrap().key_id, 'A');
    assert_eq!(rotated.verify(&new_id, CONTEXT).unwrap().key_id, 'B');
    // The old signer does not know the new key.
    assert_eq!(old.verify(&new_id, CONTEXT), Err(SignedIdError::UnknownKey));

    clock.advance(mins(60)).await;
    assert_eq!(
        rotated.verify(&old_id, CONTEXT),
        Err(SignedIdError::UnknownKey)
    );
    assert!(rotated.verify(&new_id, CONTEXT).is_ok());

    // A key ID reused with another secret does not verify the old IDs.
    let reused = CustomIdSigner::new(key('A', SECRET_B), Arc::new(clock.clone()));
    assert_eq!(
        reused.verify(&old_id, CONTEXT),
        Err(SignedIdError::BadSignature)
    );
}

#[test]
fn keys_are_validated() {
    assert_eq!(
        SigningKey::new('~', SECRET_A).unwrap_err(),
        SigningKeyError::InvalidId('~')
    );
    assert_eq!(
        SigningKey::new('\u{e9}', SECRET_A).unwrap_err(),
        SigningKeyError::InvalidId('\u{e9}')
    );
    assert!(matches!(
        SigningKey::new('A', &SECRET_A[..31]).unwrap_err(),
        SigningKeyError::SecretTooShort { len: 31, .. }
    ));
    let debug = format!("{:?}", key('-', SECRET_A));
    assert_eq!(debug, "SigningKey { id: '-', .. }");
}

#[tokio::test(start_paused = true)]
async fn previous_key_needs_its_own_id() {
    let clock = clock();
    let result = signer(&clock).with_previous(key('A', SECRET_B), None);
    assert_eq!(result.unwrap_err(), SigningKeyError::DuplicateId('A'));
}

#[tokio::test(start_paused = true)]
async fn ids_signed_by_the_released_version_are_accepted() {
    // What RDA 0.1.1 signed at this time. Messages keep their buttons for
    // years, so when the form changes, these must still be accepted.
    const RELEASED: &str = "vote:7:yes~APTs6P87K1e0";
    const RELEASED_EXPIRING: &str = "vote:7:yes~AQkOw55Pi81cAWElK";
    let clock = clock();
    let signer = signer(&clock);
    for (ttl, released) in [(None, RELEASED), (Some(mins(10)), RELEASED_EXPIRING)] {
        assert_eq!(signer.verify(released, CONTEXT).unwrap().body, "vote:7:yes");
        assert_eq!(signer.sign("vote:7:yes", CONTEXT, ttl).unwrap(), released);
    }
}
