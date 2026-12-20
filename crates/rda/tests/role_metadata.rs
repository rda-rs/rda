//! `#[derive(RoleConnectionMetadata)]`: the records it registers and the
//! role connection it writes, in Discord's JSON form.

use rda::linked_roles::{IntegerValue, RoleMetadata, validate_records};
use rda::model::str::Str;
use rda::model::timestamp::Timestamp;

/// A level kept as a newtype of the application's own.
#[derive(Clone, Copy)]
struct Level(u16);

impl IntegerValue for Level {
    fn integer_value(&self) -> Option<i64> {
        Some(i64::from(self.0))
    }
}

#[derive(rda::RoleConnectionMetadata)]
struct Player {
    /// Reached at least this level
    ///
    /// Only the first paragraph is the description.
    #[meta(
        integer_gte,
        name = "Level",
        name_localizations("de" = "Stufe"),
        description_localizations("de" = "Hat mindestens diese Stufe")
    )]
    level: Level,
    #[meta(
        integer_neq,
        key = "banned_until_season",
        description = "Banned until this season"
    )]
    banned: Option<u32>,
    /// Plays since at least this many days
    #[meta(datetime_lte)]
    first_game: Timestamp,
    /// Verified their email address
    #[meta(boolean_eq)]
    verified: bool,
    /// Has not left the guild
    #[meta(boolean_neq, name = "Left")]
    left: Option<bool>,
    #[meta(platform_username)]
    name: Option<Str>,
    #[meta(skip)]
    #[allow(dead_code)]
    cache: Vec<u8>,
}

#[test]
fn records_have_discords_shape() {
    let records = Player::records();
    validate_records(&records).unwrap();
    let json = serde_json::to_value(&records).unwrap();
    assert_eq!(
        json,
        serde_json::json!([
            {
                "type": 2,
                "key": "level",
                "name": "Level",
                "name_localizations": {"de": "Stufe"},
                "description": "Reached at least this level",
                "description_localizations": {"de": "Hat mindestens diese Stufe"},
            },
            {
                "type": 4,
                "key": "banned_until_season",
                "name": "Banned",
                "description": "Banned until this season",
            },
            {
                "type": 5,
                "key": "first_game",
                "name": "First game",
                "description": "Plays since at least this many days",
            },
            {
                "type": 7,
                "key": "verified",
                "name": "Verified",
                "description": "Verified their email address",
            },
            {
                "type": 8,
                "key": "left",
                "name": "Left",
                "description": "Has not left the guild",
            },
        ])
    );
}

#[test]
fn values_are_strings_and_none_is_left_out() {
    let first_game = Timestamp::from_unix_millis(1_420_070_400_000).unwrap();
    let player = Player {
        level: Level(42),
        banned: None,
        first_game,
        verified: false,
        left: Some(true),
        name: Some(Str::from("Nelly")),
        cache: Vec::new(),
    };
    let json = serde_json::to_value(player.to_connection()).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "platform_username": "Nelly",
            "metadata": {
                "level": "42",
                "first_game": "2015-01-01T00:00:00.000+00:00",
                "verified": "0",
                "left": "1",
            },
        })
    );
    let nameless = Player {
        name: None,
        ..player
    };
    assert!(nameless.to_connection().validate().is_ok());
    let json = serde_json::to_value(nameless.to_connection()).unwrap();
    assert!(json.get("platform_username").is_none(), "{json}");
}
