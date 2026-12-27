use rda_model::gateway::{DispatchEvent, EventKind};

use super::*;
use crate::{CachePolicy, MemberPolicy};

const GUILD: u64 = 197_038_439_483_310_086;
const GENERAL: u64 = 41_771_983_423_143_937;
const FIXTURE: &str = include_str!("../../../rda-model/tests/fixtures/guild_create.json");

fn event(kind: EventKind, json: &str) -> DispatchEvent {
    DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
}

fn id<T>(id: u64) -> rda_model::id::Id<T> {
    rda_model::id::Id::new(id).unwrap()
}

fn role(id: u64, color: u32, position: i64) -> String {
    format!(
        r#"{{"id":"{id}","name":"r{id}","color":{color},"colors":{{"primary_color":{color},"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":{position},"permissions":"0","managed":false,"mentionable":false,"flags":0}}"#
    )
}

fn emoji(id: u64, name: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","roles":[],"require_colons":true,"managed":false,"animated":false,"available":true}}"#
    )
}

fn member(user: u64, username: &str, global_name: &str, nick: &str) -> DispatchEvent {
    event(
        EventKind::GuildMemberAdd,
        &format!(
            r#"{{"guild_id":"{GUILD}","roles":[],"user":{{"id":"{user}","username":"{username}","discriminator":"0","global_name":{global_name},"avatar":null}},"nick":{nick},"avatar":null,"premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,"deaf":false,"mute":false,"flags":0}}"#
        ),
    )
}

/// The fixture guild with colored roles, emojis, a second `general`
/// channel and every member cached.
fn cache() -> Cache {
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    let roles = [
        role(GUILD, 0, 0),
        role(10, 0xFF_0000, 1),
        role(11, 0, 5),
        role(12, 0x00_FF00, 3),
        role(13, 0x00_00FF, 3),
    ];
    let json = FIXTURE
        .replacen(
            "\n  \"roles\": [],",
            &format!("\n  \"roles\": [{}],", roles.join(",")),
            1,
        )
        .replacen(
            "\n  \"emojis\": [],",
            &format!(
                "\n  \"emojis\": [{},{},{}],",
                emoji(31, "wave"),
                emoji(30, "wave"),
                emoji(32, "Wave")
            ),
            1,
        );
    cache.apply(&event(EventKind::GuildCreate, &json));
    cache.apply(&event(
        EventKind::ChannelCreate,
        &format!(
            r#"{{"id":"20","guild_id":"{GUILD}","name":"general","type":0,"position":4,"permission_overwrites":[],"flags":0}}"#
        ),
    ));
    cache
}

#[test]
fn channels_are_found_without_their_guild() {
    let cache = cache();
    assert_eq!(cache.channel(id(GENERAL)).unwrap().id(), id(GENERAL));
    assert_eq!(cache.channel(id(20)).unwrap().id(), id(20));
    assert!(cache.channel(id(21)).is_none());
    assert_eq!(cache.guild_ids(), vec![id(GUILD)]);
}

#[test]
fn names_find_channels_and_emojis() {
    let structure = cache().guild(id(GUILD)).unwrap().structure();
    // Two channels are named `general`; the one listed first wins.
    assert_eq!(
        structure.channel_named("general").unwrap().id(),
        id(GENERAL)
    );
    assert_eq!(
        structure.channel_named("Voice").unwrap().id(),
        id(GENERAL + 1)
    );
    assert!(structure.channel_named("General").is_none());
    assert!(structure.channel_named("#general").is_none());
    assert_eq!(structure.emoji_named("wave").unwrap().id, id(30));
    assert_eq!(structure.emoji_named("Wave").unwrap().id, id(32));
    assert!(structure.emoji_named("wav").is_none());
}

#[test]
fn display_color_is_the_highest_colored_role() {
    let structure = cache().guild(id(GUILD)).unwrap().structure();
    let color = |roles: &[u64]| {
        let roles: Vec<RoleId> = roles.iter().map(|&role| id(role)).collect();
        structure.display_color(&roles)
    };
    // Role 11 is highest but has no color.
    assert_eq!(color(&[10, 11]), Some(Color::new(0xFF_0000)));
    // Same position: the lower ID ranks higher.
    assert_eq!(color(&[10, 12, 13]), Some(Color::new(0x00_FF00)));
    assert_eq!(color(&[11]), None);
    assert_eq!(color(&[]), None);
    assert_eq!(color(&[99]), None);
}

#[test]
fn members_are_found_by_username_then_nickname_then_global_name() {
    let cache = cache();
    cache.apply(&member(5, "ana", r#""Bea""#, r#""cleo""#));
    cache.apply(&member(6, "bea", "null", r#""ana""#));
    cache.apply(&member(7, "dora", r#""cleo""#, "null"));
    cache.apply(&member(8, "emil", r#""cleo""#, "null"));
    let guild = cache.guild(id(GUILD)).unwrap();
    let found = |name: &str| guild.member_named(name).map(|member| member.user_id.get());
    // A username beats another member's nickname.
    assert_eq!(found("ana"), Some(5));
    assert_eq!(found("bea"), Some(6));
    // A nickname beats other members' global names.
    assert_eq!(found("cleo"), Some(5));
    assert_eq!(found("Bea"), Some(5));
    assert_eq!(found("ANA"), None);
    assert_eq!(found("nelly"), Some(80351110224678912));
}

#[test]
fn of_members_with_the_same_kind_of_name_the_lowest_id_is_found() {
    let cache = cache();
    let guild = cache.guild(id(GUILD)).unwrap();
    let found = |name: &str| guild.member_named(name).map(|member| member.user_id.get());
    // From the highest ID to the lowest, and more than one of each kind.
    for user in (30..40).rev() {
        cache.apply(&member(user, &format!("u{user}"), r#""zoe""#, "null"));
    }
    assert_eq!(found("zoe"), Some(30));
    // A nickname beats a global name with a lower ID.
    for user in (50..60).rev() {
        cache.apply(&member(user, &format!("u{user}"), "null", r#""zoe""#));
    }
    assert_eq!(found("zoe"), Some(50));
    // A member whose names are all the same counts as its best kind.
    cache.apply(&member(70, "zoe", r#""zoe""#, r#""zoe""#));
    assert_eq!(found("zoe"), Some(70));
}

#[test]
fn mutual_guilds_list_the_guilds_with_a_cached_membership() {
    let cache = cache();
    let other = 99u64 << 22;
    cache.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{other}","unavailable":true}}"#),
    ));
    cache.apply(&member(5, "ana", "null", "null"));
    let mut guilds = cache.guild_ids();
    guilds.sort();
    assert_eq!(guilds, vec![id(other), id(GUILD)]);
    assert_eq!(cache.mutual_guilds(id(5)), vec![id(GUILD)]);
    assert!(cache.mutual_guilds(id(6)).is_empty());
}
