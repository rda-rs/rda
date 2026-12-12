//! The `extra` field: unknown keys are kept only with `retain-unknown`.

#[cfg(feature = "retain-unknown")]
use rda_model::channel::Channel;
use rda_model::json::FromJson;
#[cfg(feature = "retain-unknown")]
use rda_model::raw::RawValue;
use rda_model::user::User;

const USER: &[u8] = br#"{"id": "80351110224678912", "username": "nelly", "discriminator": "1337",
    "avatar": null, "global_name": null, "public_flags": 0, "flags": 0,
    "brand_new_field": {"nested": [1, 2]}, "another_one": true}"#;

#[cfg(feature = "retain-unknown")]
#[test]
fn unknown_keys_are_kept_and_written_back() {
    let user = User::from_json(&mut USER.to_vec()).unwrap();
    let extra = user.extra.as_deref().expect("unknown keys are kept");
    let keys: Vec<&str> = extra.iter().map(|(key, _)| key).collect();
    assert_eq!(keys, ["brand_new_field", "another_one"]);
    assert_eq!(extra.get("another_one"), Some(&RawValue::Bool(true)));

    let written: serde_json::Value = serde_json::to_value(&user).unwrap();
    assert_eq!(written["brand_new_field"]["nested"][1], 2);
    assert_eq!(written["another_one"], true);
}

#[cfg(feature = "retain-unknown")]
#[test]
fn known_union_variants_keep_unknown_keys() {
    let mut json = br#"{"id": "1", "guild_id": "2", "type": 0, "name": "general",
        "position": 0, "flags": 0, "future": 5}"#
        .to_vec();
    let Channel::Guild(channel) = Channel::from_json(&mut json).unwrap() else {
        panic!("expected a guild channel");
    };
    let extra = channel.extra.as_deref().expect("unknown keys are kept");
    assert_eq!(extra.get("future").and_then(RawValue::as_i64), Some(5));
}

#[cfg(feature = "retain-unknown")]
#[test]
fn objects_without_unknown_keys_have_no_extra() {
    let mut json = br#"{"id": "1", "username": "a", "discriminator": "0", "avatar": null,
        "global_name": null}"#
        .to_vec();
    assert_eq!(User::from_json(&mut json).unwrap().extra, None);
}

#[cfg(not(feature = "retain-unknown"))]
#[test]
fn unknown_keys_are_skipped_by_default() {
    let user = User::from_json(&mut USER.to_vec()).unwrap();
    assert_eq!(user.extra, None);
    let written: serde_json::Value = serde_json::to_value(&user).unwrap();
    assert!(written.get("brand_new_field").is_none());
}
