//! Reading a `RawValue` in place (`to_typed`) gives what reading a
//! clone of it (`into_typed`) gives.

use rda_model::message::Message;
use rda_model::raw::RawValue;
use rda_model::user::User;

#[test]
fn reading_in_place_gives_what_reading_a_clone_gives() {
    let user = r#"{"id": "80351110224678912", "username": "nelly", "discriminator": "0",
        "avatar": null, "global_name": "a display name longer than twenty-four bytes",
        "public_flags": 64, "avatar_decoration_data": {"asset": "a_1", "sku_id": "2"}}"#;
    let raw: RawValue = serde_json::from_str(user).unwrap();
    let read: User = raw.to_typed().unwrap();
    assert_eq!(read, raw.clone().into_typed::<User>().unwrap());

    // Enums, options and arrays nested in a larger type.
    let message = r#"{"id": "1", "channel_id": "2", "type": 19, "content": "hi",
        "author": {"id": "3", "username": "b", "discriminator": "0", "avatar": null},
        "timestamp": "2026-01-01T00:00:00+00:00", "edited_timestamp": null,
        "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
        "attachments": [], "embeds": [{"title": "t", "fields": [{"name": "n",
        "value": "v", "inline": true}]}], "pinned": false, "flags": 0,
        "components": [], "nonce": 5}"#;
    let raw: RawValue = serde_json::from_str(message).unwrap();
    assert_eq!(
        raw.to_typed::<Message>().unwrap(),
        raw.clone().into_typed::<Message>().unwrap()
    );

    // Errors agree as well.
    let raw: RawValue = serde_json::from_str("[1, 2]").unwrap();
    let in_place = raw.to_typed::<(u8,)>().unwrap_err();
    let cloned = raw.clone().into_typed::<(u8,)>().unwrap_err();
    assert_eq!(in_place.to_string(), cloned.to_string());
    let raw = RawValue::Int(1);
    assert!(raw.to_typed::<User>().is_err());
}

#[test]
fn keys_that_are_numbers_are_read_from_their_text() {
    use rda_model::application::{Application, ApplicationIntegrationType as Install};

    // discord: developers/resources/application.mdx, "Application Structure":
    // `integration_types_config?` is a "dictionary with keys of application
    // integration types".
    let text = r#"{"id": "1", "name": "a", "icon": null, "description": "", "type": null,
        "verify_key": "k", "integration_types_config": {"0": {}, "1": {}, "7": {}}}"#;
    let raw: RawValue = serde_json::from_str(text).unwrap();
    let parsed: Application = serde_json::from_str(text).unwrap();
    assert_eq!(raw.to_typed::<Application>().unwrap(), parsed);
    assert_eq!(raw.into_typed::<Application>().unwrap(), parsed);

    let config = parsed.integration_types_config.as_ref().unwrap();
    let kinds: Vec<_> = config.keys().copied().collect();
    let expected = [
        Install::GuildInstall,
        Install::UserInstall,
        Install::from_value(7),
    ];
    assert_eq!(kinds, expected);
    let written = serde_json::to_value(&parsed).unwrap();
    assert!(written["integration_types_config"]["1"].is_object());

    let odd = text.replace(r#""7""#, r#""seven""#);
    let raw: RawValue = serde_json::from_str(&odd).unwrap();
    assert!(raw.to_typed::<Application>().is_err());
    assert!(raw.into_typed::<Application>().is_err());
}
