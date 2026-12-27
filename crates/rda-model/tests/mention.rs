//! `mention()` on full objects gives the same markup as on their IDs.

use rda_model::channel::Channel;
use rda_model::guild::{GuildChannel, GuildMember, GuildRole, MemberData};
use rda_model::id::{GuildId, MessageId, RoleId, UserId};
use rda_model::timestamp::Timestamp;
use rda_model::user::User;

fn fixture(name: &str) -> String {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

#[test]
fn users_and_members_mention_their_user_id() {
    let guild: serde_json::Value = serde_json::from_str(&fixture("guild_create.json")).unwrap();
    let member: GuildMember = serde_json::from_value(guild["members"][0].clone()).unwrap();
    assert_eq!(member.mention().to_string(), "<@80351110224678912>");
    assert_eq!(member.mention(), member.user.id.mention());
    let user: User = serde_json::from_value(guild["members"][0]["user"].clone()).unwrap();
    assert_eq!(user.mention().to_string(), "<@80351110224678912>");
    assert_eq!(user.mention().user(), Some(user.id));
}

#[test]
fn roles_mention_with_an_ampersand() {
    let roles: Vec<GuildRole> = serde_json::from_str(&fixture("roles.json")).unwrap();
    let role = &roles[0];
    assert_eq!(role.mention().to_string(), format!("<@&{}>", role.id));
    assert_eq!(role.mention().role(), Some(role.id));
}

#[test]
fn every_known_channel_kind_mentions_its_id() {
    for name in [
        "channel_text.json",
        "channel_thread.json",
        "channel_dm.json",
    ] {
        let channel: Channel = serde_json::from_str(&fixture(name)).unwrap();
        let id = channel.id().unwrap();
        assert_eq!(
            channel.mention().unwrap().to_string(),
            format!("<#{id}>"),
            "{name}"
        );
        match &channel {
            Channel::Guild(guild) => assert_eq!(guild.mention(), id.mention()),
            Channel::Thread(thread) => assert_eq!(thread.mention(), id.mention()),
            Channel::Dm(_) => {}
            other => panic!("{name}: unexpected {other:?}"),
        }
    }
}

#[test]
fn an_unknown_channel_kind_mentions_its_id_when_readable() {
    let channel: Channel = serde_json::from_str(r#"{"id": "5", "type": 99}"#).unwrap();
    assert!(matches!(channel, Channel::Unknown { .. }));
    assert_eq!(channel.mention().unwrap().to_string(), "<#5>");
    let channel: Channel = serde_json::from_str(r#"{"type": 99}"#).unwrap();
    assert_eq!(channel.id(), None);
    assert_eq!(channel.mention(), None);
}

#[test]
fn a_member_has_the_avatar_of_the_guild_or_their_own() {
    let guild: serde_json::Value = serde_json::from_str(&fixture("guild_create.json")).unwrap();
    let mut json = guild["members"][0].clone();
    json["avatar"] = serde_json::Value::Null;
    json["premium_since"] = "2026-01-02T03:04:05+00:00".into();
    json["pending"] = true.into();
    let guild = GuildId::new(5).unwrap();
    let url = |json: &serde_json::Value| {
        let member: GuildMember = serde_json::from_value(json.clone()).unwrap();
        MemberData::display_avatar_url(&member, guild).to_string()
    };
    assert!(!url(&json).contains("/guilds/5/"), "{}", url(&json));
    json["avatar"] = "0123456789abcdef0123456789abcdef".into();
    assert!(url(&json).contains("/guilds/5/users/"), "{}", url(&json));
    let member: GuildMember = serde_json::from_value(json).unwrap();
    assert!(member.avatar().is_some() && member.is_pending());
    assert_eq!(member.premium_since(), member.premium_since);
}

#[test]
fn an_overwrite_is_found_for_its_role_or_member() {
    let mut json: serde_json::Value = serde_json::from_str(&fixture("channel_text.json")).unwrap();
    json["permission_overwrites"] = serde_json::json!([
        {"id": "7", "type": 0, "allow": "0", "deny": "2048"},
        {"id": "8", "type": 1, "allow": "1024", "deny": "0"},
    ]);
    let channel: GuildChannel = serde_json::from_value(json).unwrap();
    let role = |id| channel.role_overwrite(RoleId::new(id).unwrap());
    let member = |id| channel.member_overwrite(UserId::new(id).unwrap());
    assert_eq!(role(7).unwrap().deny.bits(), 2048);
    assert_eq!(member(8).unwrap().allow.bits(), 1024);
    assert!(role(8).is_none() && member(7).is_none());
}

#[test]
fn an_id_is_made_from_a_timestamp() {
    let time: Timestamp = "2026-01-02T03:04:05+00:00".parse().unwrap();
    let id = MessageId::from_created_at(time).unwrap();
    assert_eq!(id.created_at(), time.into());
    assert!(MessageId::max_from_created_at(time).unwrap() > id);
}
