//! Values whose JSON form is not that of their type: colors, times, a shard
//! and the keys of maps.

use serde_json::{Value, json};

use rda_model::color::Color;
use rda_model::json::DeserializeOwned;
use rda_model::timestamp::Timestamp;

/// Reads `json` and checks that writing it back changes nothing.
fn read<T: DeserializeOwned + serde_core::Serialize>(json: Value) -> T {
    let value: T = serde_json::from_value(json.clone()).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(serde_json::to_value(&value).unwrap(), json);
    value
}

#[test]
fn numbers_read_as_colors() {
    use rda_model::guild::GuildRole;
    use rda_model::message::MessageEmbed;

    let embed = |color: i64| -> MessageEmbed {
        serde_json::from_value(json!({"type": "rich", "color": color})).unwrap()
    };
    assert_eq!(embed(5_793_266).color, Some(Color::BLURPLE));
    // An embed may be black; a role of color 0 has none.
    assert_eq!(embed(0).color, Some(Color::BLACK));
    assert_eq!(embed(16_777_216).color, None);
    assert_eq!(embed(-1).color, None);

    let role = |color: i64| -> GuildRole {
        let colors = json!({"primary_color": color});
        let role = json!({"id": "1", "name": "a", "color": color, "colors": colors});
        let role: GuildRole = serde_json::from_value(role).unwrap();
        let written = serde_json::to_value(&role).unwrap();
        assert_eq!(written["color"], color);
        assert_eq!(written["colors"]["primary_color"], color);
        role
    };
    assert_eq!(role(0).color, None);
    assert_eq!(role(0).colors.primary_color, None);
    assert_eq!(role(5_793_266).color, Some(Color::BLURPLE));
    assert_eq!(role(5_793_266).colors.primary_color, Some(Color::BLURPLE));
}

#[test]
fn hex_texts_read_as_colors() {
    use rda_model::gateway::MessageReactionAdd;
    use rda_model::message::CustomClientTheme;

    let reaction = |colors: Value| {
        json!({"user_id": "1", "channel_id": "2", "message_id": "3", "burst": true, "type": 1,
            "message_author_id": "4", "emoji": {"name": "a"}, "burst_colors": colors})
    };
    let good: MessageReactionAdd = read(reaction(json!(["#5865f2"])));
    assert_eq!(good.burst_colors, Some(vec![Color::BLURPLE]));
    let odd = serde_json::from_value(reaction(json!(["#5865F2", "odd"])));
    let odd: MessageReactionAdd = odd.unwrap();
    assert_eq!(odd.burst_colors, Some(vec![Color::BLURPLE]));
    let theme: CustomClientTheme = read(json!({
        "colors": ["5865F2"], "gradient_angle": 0, "base_mix": 1, "base_theme": 1
    }));
    assert_eq!(theme.colors, [Color::BLURPLE]);
}

#[test]
fn numbers_read_as_times_in_the_unit_discord_uses() {
    use rda_model::gateway::{Activity, ChannelInfoChannel, TypingStart};

    let millis = |time: Timestamp| time.as_unix_millis();
    let typing: TypingStart =
        read(json!({"channel_id": "1", "user_id": "2", "timestamp": 1_700_000_000}));
    assert_eq!(millis(typing.timestamp), 1_700_000_000_000);
    let channel: ChannelInfoChannel = read(json!({"id": "1", "voice_start_time": 1_700_000_000}));
    assert_eq!(
        channel.voice_start_time.map(millis),
        Some(1_700_000_000_000)
    );
    let activity: Activity = read(json!({
        "name": "a", "type": 0, "created_at": 1_700_000_000_001_i64,
        "timestamps": {"start": 1_700_000_000_002_i64}
    }));
    assert_eq!(millis(activity.created_at), 1_700_000_000_001);
    let start = activity.timestamps.unwrap().start;
    assert_eq!(start.map(millis), Some(1_700_000_000_002));

    // Applications set these times themselves.
    let odd = json!({"name": "a", "type": 0, "created_at": 1, "timestamps": {"end": i64::MAX}});
    let odd: Activity = serde_json::from_value(odd).unwrap();
    assert_eq!(odd.timestamps.unwrap().end, None);
}

#[test]
fn a_shard_is_two_numbers() {
    use rda_model::gateway::Ready;

    let ready = |shard: Value| {
        json!({"v": 10, "user": {"id": "1", "username": "a", "discriminator": "0"},
            "guilds": [], "session_id": "s", "resume_gateway_url": "wss://a",
            "application": {"id": "1", "flags": 0}, "shard": shard})
    };
    let shard = |json: Value| {
        let ready: Ready = serde_json::from_value(ready(json)).unwrap();
        ready.shard
    };
    assert_eq!(shard(json!([3, 16])), Some([3, 16]));
    assert_eq!(shard(json!([3])), None);
    assert_eq!(shard(json!([-1, 16])), None);
}

#[test]
fn maps_have_the_ids_of_their_objects_as_keys() {
    use rda_model::id::{RoleId, UserId};
    use rda_model::interaction::ResolvedObjects;

    let objects: ResolvedObjects = read(json!({
        "roles": {"7": {"id": "7", "name": "a", "color": 0, "colors": {"primary_color": 0},
            "hoist": false, "position": 1, "permissions": "0", "managed": false,
            "mentionable": false, "flags": 0}}
    }));
    let role = RoleId::new(7).unwrap();
    assert_eq!(objects.roles.unwrap()[&role].id, role);
    let odd = json!({"users": {"no ID": {"id": "1", "username": "a"}}});
    assert!(serde_json::from_value::<ResolvedObjects>(odd).is_err());
    let _: Option<std::collections::BTreeMap<UserId, rda_model::user::User>> = objects.users;
}

#[test]
fn translations_are_sorted_by_the_tag_of_their_language() {
    use std::collections::BTreeMap;

    use rda_model::user::Locale;

    let texts: BTreeMap<Locale, String> =
        read(json!({"de": "a", "en-GB": "b", "sv-SE": "c", "xx": "d"}));
    let tags: Vec<_> = texts.keys().map(Locale::value).collect();
    assert_eq!(tags, ["de", "en-GB", "sv-SE", "xx"]);
    assert_eq!(texts[&Locale::De], "a");
}

#[test]
fn a_party_has_two_sizes() {
    use rda_model::gateway::ActivityParty;

    let party: ActivityParty = read(json!({"id": "p", "size": [2, 5]}));
    assert_eq!(party.size, Some([2, 5]));
    for odd in [json!([2]), json!([2, 5, 6]), json!([-1, 5])] {
        let party: ActivityParty = serde_json::from_value(json!({"size": odd})).unwrap();
        assert_eq!(party.size, None);
    }
}
