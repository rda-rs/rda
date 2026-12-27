//! Gateway dispatch events: parsing, kinds, ordering keys and intents.

use rda_model::gateway::{DispatchEvent, EventKind, Intents, Key, ReadyApplication};
use rda_model::id::{ChannelId, GuildId, UserId};

fn parse(name: &str, json: &str) -> DispatchEvent {
    let kind = EventKind::from_name(name).expect("a known event");
    DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
}

fn channel(id: u64) -> Key {
    Key::Channel(ChannelId::new(id).unwrap())
}

#[test]
fn event_names_round_trip() {
    assert_eq!(EventKind::ALL.len(), 79);
    for &kind in EventKind::ALL {
        assert_eq!(EventKind::from_name(kind.name()), Some(kind));
    }
    assert_eq!(EventKind::from_name("SOMETHING_NEW"), None);
    assert_eq!(EventKind::MessageCreate.to_string(), "MESSAGE_CREATE");
}

#[test]
fn intents_match_discord() {
    // discord: gateway.mdx "List of Intents".
    assert_eq!(Intents::GUILDS.bits(), 1);
    assert_eq!(Intents::MESSAGE_CONTENT.bits(), 1 << 15);
    assert_eq!(Intents::DIRECT_MESSAGE_POLLS.bits(), 1 << 25);
    assert_eq!(Intents::GUILD_BANS, Intents::GUILD_MODERATION);
    assert_eq!(
        Intents::PRIVILEGED,
        Intents::GUILD_MEMBERS | Intents::GUILD_PRESENCES | Intents::MESSAGE_CONTENT
    );
    assert_eq!(
        EventKind::MessageCreate.intents(),
        Intents::GUILD_MESSAGES | Intents::DIRECT_MESSAGES
    );
    assert!(EventKind::Ready.intents().is_empty());
    let all: Intents = serde_json::from_str("3276799").unwrap();
    assert_eq!(serde_json::to_string(&all).unwrap(), "3276799");
}

#[test]
fn message_create_is_keyed_by_channel() {
    let event = parse(
        "MESSAGE_CREATE",
        r#"{"id": "10", "channel_id": "20", "guild_id": "30", "type": 0, "content": "hi",
            "author": {"id": "40", "username": "a", "discriminator": "0", "avatar": null, "global_name": null},
            "member": {"roles": [], "joined_at": "2026-01-02T03:04:05.678+00:00", "deaf": false, "mute": false, "flags": 0},
            "mentions": [], "mention_roles": [], "attachments": [], "embeds": [], "pinned": false,
            "mention_everyone": false, "tts": false, "timestamp": "2026-01-02T03:04:05.678+00:00",
            "edited_timestamp": null, "flags": 0, "components": []}"#,
    );
    assert_eq!(event.kind(), EventKind::MessageCreate);
    assert_eq!(event.key(), channel(20));
    let DispatchEvent::MessageCreate(message) = event else {
        panic!("expected a message");
    };
    assert_eq!(&*message.content, "hi");
    assert!(message.member.is_some());
}

#[test]
fn member_events_are_keyed_by_guild_and_user() {
    let event = parse(
        "GUILD_MEMBER_REMOVE",
        r#"{"guild_id": "1", "user": {"id": "2", "username": "a", "discriminator": "0", "avatar": null, "global_name": null}}"#,
    );
    assert_eq!(
        event.key(),
        Key::GuildUser(GuildId::new(1).unwrap(), UserId::new(2).unwrap())
    );
}

#[test]
fn optional_key_fields_fall_back() {
    let in_guild = parse(
        "INVITE_DELETE",
        r#"{"channel_id": "5", "guild_id": "6", "code": "x"}"#,
    );
    assert_eq!(in_guild.key(), Key::Guild(GuildId::new(6).unwrap()));
    let in_group_dm = parse("INVITE_DELETE", r#"{"channel_id": "5", "code": "x"}"#);
    assert_eq!(in_group_dm.key(), channel(5));
}

#[test]
fn union_payloads_are_keyed_by_their_variant() {
    let text = parse(
        "CHANNEL_CREATE",
        r#"{"id": "7", "guild_id": "8", "type": 0, "name": "general", "position": 0, "flags": 0}"#,
    );
    assert_eq!(text.key(), channel(7));
    // A channel type RDA does not know still has a key.
    let unknown = parse("CHANNEL_CREATE", r#"{"id": "9", "type": 99}"#);
    assert_eq!(unknown.key(), channel(9));
}

#[test]
fn constant_keys_and_empty_payloads() {
    let resumed = DispatchEvent::from_json(EventKind::Resumed, &mut b"null".to_vec()).unwrap();
    assert_eq!(resumed.key(), Key::Shard);
    let typing = parse(
        "TYPING_START",
        r#"{"channel_id": "1", "user_id": "2", "timestamp": 1700000000}"#,
    );
    assert_eq!(typing.key(), Key::LowPriority);
    let interaction = parse("INTERACTION_CREATE", r#"{"id": "1", "type": 2}"#);
    assert_eq!(interaction.key(), Key::Interaction);
    let deleted = parse("GUILD_DELETE", r#"{"id": "3", "unavailable": true}"#);
    assert_eq!(deleted.key(), Key::Barrier(GuildId::new(3).unwrap()));
}

// discord: developers/events/gateway-events.mdx, "Ready" (the application
// has `id`, `flags` and `flags_new`; the user includes `email` and
// `verified`)
#[test]
fn ready_reads_the_documented_application_and_user_fields() {
    let ready = parse(
        "READY",
        r#"{
            "v": 10,
            "user": {"id": "2", "username": "bot", "discriminator": "0", "global_name": null,
                     "avatar": null, "bot": true, "flags": 0, "public_flags": 0,
                     "email": null, "verified": true, "mfa_enabled": true},
            "guilds": [{"id": "3", "unavailable": true}],
            "session_id": "abc",
            "resume_gateway_url": "wss://gateway.discord.gg",
            "shard": [0, 1],
            "application": {"id": "1", "flags": 8192, "flags_new": "4294975488"}
        }"#,
    );
    let DispatchEvent::Ready(ready) = ready else {
        panic!("a READY payload");
    };
    assert_eq!(ready.user.email, None);
    assert_eq!(ready.user.verified, Some(true));
    assert_eq!(ready.application.flags_new.as_deref(), Some("4294975488"));
    // Bit 32 only arrives in `flags_new`.
    assert_eq!(ready.application.all_flags().bits(), (1 << 32) | 8192);
}

#[test]
fn application_flags_tolerate_a_missing_or_malformed_flags_new() {
    let read = |json: &str| -> ReadyApplication {
        rda_model::json::from_slice(&mut json.as_bytes().to_vec()).unwrap()
    };
    assert_eq!(
        read(r#"{"id": "1", "flags": 8192}"#).all_flags().bits(),
        8192
    );
    assert_eq!(
        read(r#"{"id": "1", "flags": 8192, "flags_new": "many"}"#)
            .all_flags()
            .bits(),
        8192
    );
    let user: rda_model::user::User = rda_model::json::from_slice(
        &mut br#"{"id": "2", "username": "u", "discriminator": "0", "email": "a@example.com"}"#
            .to_vec(),
    )
    .unwrap();
    assert_eq!(user.email.as_deref(), Some("a@example.com"));
    assert_eq!(user.verified, None);
}

#[test]
fn errors_name_the_event() {
    let error =
        DispatchEvent::from_json(EventKind::MessageDelete, &mut b"{}".to_vec()).unwrap_err();
    assert_eq!(error.target(), "MESSAGE_DELETE");
}
