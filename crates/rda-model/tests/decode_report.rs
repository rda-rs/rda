//! Counting what the parsers tolerate: missing fields read as defaults,
//! and unknown enum values and union shapes.

use rda_model::channel::Channel;
use rda_model::decode::{DecodeReport, Degradation};
use rda_model::gateway::{DispatchEvent, EventKind, GuildCreate};
use rda_model::json::FromJson;
use rda_model::user::User;

const GUILD: &str = include_str!("fixtures/guild_create.json");

#[test]
fn a_missing_field_is_counted_with_its_type_and_name() {
    let mut report = DecodeReport::new();
    let user = User::from_json_reported(br#"{"id": "1", "username": "x"}"#, &mut report).unwrap();
    assert_eq!(&*user.discriminator, "");
    let missing = Degradation::MissingField {
        type_name: "User",
        field: "discriminator",
    };
    assert_eq!(report.count(missing), 1);
    assert_eq!(report.total(), 1);
}

#[test]
fn a_matching_payload_reports_nothing() {
    let mut report = DecodeReport::new();
    let json = br#"{"id": "1", "username": "x", "discriminator": "0"}"#;
    User::from_json_reported(json, &mut report).unwrap();
    assert!(report.is_empty(), "{report:?}");
}

#[test]
fn unknown_values_and_shapes_are_counted() {
    let mut report = DecodeReport::new();
    let json = br#"{"id": "1", "type": 99, "flags": 0}"#;
    let channel = Channel::from_json_reported(json, &mut report).unwrap();
    assert!(matches!(channel, Channel::Unknown { .. }), "{channel:?}");
    let shape = Degradation::UnknownVariant {
        type_name: "Channel",
    };
    let value = Degradation::UnknownValue {
        type_name: "ChannelType",
    };
    assert_eq!((report.count(shape), report.count(value)), (1, 1));

    // A plain enum value.
    let mut report = DecodeReport::new();
    let json = br#"{"id": "1", "guild_id": "2", "type": 0, "name": "a",
        "available_tags": [], "default_forum_layout": 7}"#;
    Channel::from_json_reported(json, &mut report).unwrap();
    let layout = Degradation::UnknownValue {
        type_name: "ForumLayout",
    };
    assert_eq!(report.count(layout), 1, "{report:?}");
}

#[test]
fn guild_create_counts_a_member_without_a_field() {
    let mut guild: serde_json::Value = serde_json::from_str(GUILD).unwrap();
    // A member that lacks `deaf`, which falls back to `false`.
    guild["members"][0].as_object_mut().unwrap().remove("deaf");
    let bytes = serde_json::to_vec(&guild).unwrap();

    let mut report = DecodeReport::new();
    let event =
        DispatchEvent::from_json_reported(EventKind::GuildCreate, &bytes, &mut report).unwrap();
    let DispatchEvent::GuildCreate(guild) = event else {
        panic!("expected GUILD_CREATE");
    };
    let GuildCreate::Available(guild) = *guild else {
        panic!("expected an available guild");
    };
    assert!(!guild.members[0].deaf);
    let deaf = Degradation::MissingField {
        type_name: "GuildMember",
        field: "deaf",
    };
    assert_eq!(report.count(deaf), 1, "{report:?}");
}

#[test]
fn a_failed_parse_reports_nothing() {
    let mut report = DecodeReport::new();
    // `id` has no default: the user cannot be kept.
    let error = User::from_json_reported(br#"{"username": "x"}"#, &mut report).unwrap_err();
    assert!(error.message().contains("id"), "{error}");
    assert!(report.is_empty(), "{report:?}");

    // A payload that cannot be read reports nothing either.
    let error =
        DispatchEvent::from_json_reported(EventKind::GuildDelete, br#"{"id": true}"#, &mut report)
            .unwrap_err();
    assert_eq!(error.target(), "GUILD_DELETE");
    assert!(report.is_empty(), "{report:?}");
}

#[test]
fn reports_accumulate_over_parses() {
    let mut report = DecodeReport::new();
    for _ in 0..3 {
        User::from_json_reported(br#"{"id": "1", "username": "x"}"#, &mut report).unwrap();
    }
    let missing = Degradation::MissingField {
        type_name: "User",
        field: "discriminator",
    };
    assert_eq!(report.count(missing), 3);
}
