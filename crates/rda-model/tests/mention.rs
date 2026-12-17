//! `mention()` on full objects gives the same markup as on their IDs.

use rda_model::channel::Channel;
use rda_model::guild::{GuildMember, GuildRole};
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
