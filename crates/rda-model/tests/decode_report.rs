//! Counting what the parsers tolerate: missing fields read as defaults,
//! list elements dropped instead of failing their payload, and unknown
//! enum values and union shapes.

use rda_model::channel::Channel;
use rda_model::decode::{DecodeReport, Degradation};
use rda_model::gateway::{DispatchEvent, EventKind, GuildCreate};
use rda_model::json::FromJson;
use rda_model::user::User;

const GUILD: &str = include_str!("fixtures/guild_create.json");

fn dropped(type_name: &'static str) -> Degradation {
    Degradation::DroppedElement { type_name }
}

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
fn a_bad_list_element_is_dropped_and_counted() {
    let json = br#"[
        {"id": "1", "guild_id": "9", "type": 0, "name": "general"},
        {"id": true, "guild_id": "9", "type": 0},
        {"id": "3", "guild_id": "9", "type": 2, "name": "voice"}
    ]"#;
    let mut report = DecodeReport::new();
    let channels = Vec::<Channel>::from_json_reported(json, &mut report).unwrap();
    let ids: Vec<u64> = channels
        .iter()
        .filter_map(|c| c.id())
        .map(|id| id.get())
        .collect();
    assert_eq!(ids, [1, 3]);
    assert_eq!(report.count(dropped("Channel")), 1);

    // The plain entry point drops it too, it just does not count; the
    // in-place SIMD backend consumes the buffer and has no second attempt.
    let again = Vec::<Channel>::from_json(&mut json.to_vec());
    if rda_model::json::BACKEND == rda_model::json::JsonBackend::SimdJson {
        assert!(again.is_err());
    } else {
        assert_eq!(again.unwrap(), channels);
    }
}

#[test]
fn guild_create_keeps_the_guild_when_one_channel_is_bad() {
    let mut guild: serde_json::Value = serde_json::from_str(GUILD).unwrap();
    guild["channels"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"id": {"not": "an id"}, "type": 0}));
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
    // The two good channels survive, with `guild_id` filled in.
    assert_eq!(guild.channels.len(), 2);
    for channel in &guild.channels {
        let Channel::Guild(channel) = channel else {
            panic!("expected guild channels, got {channel:?}");
        };
        assert_eq!(channel.guild_id, guild.id);
    }
    assert_eq!(report.count(dropped("Channel")), 1, "{report:?}");
    // The missing fields the fixture has anyway are counted once, from
    // the attempt that succeeded.
    let pending = Degradation::MissingField {
        type_name: "GuildMember",
        field: "pending",
    };
    assert_eq!(report.count(pending), 1, "{report:?}");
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

    // A bad element outside a tolerant list still fails its payload, and
    // the error is the one of the first, strict attempt.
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
