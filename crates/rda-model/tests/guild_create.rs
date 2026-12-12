//! `GUILD_CREATE`: available and unavailable guilds, and `guild_id` filled
//! into the nested objects Discord sends without it.

use rda_model::channel::Channel;
use rda_model::gateway::{DispatchEvent, EventKind, GuildCreate, Key};
use rda_model::id::GuildId;

const GUILD: &str = include_str!("fixtures/guild_create.json");

fn guild_id() -> GuildId {
    GuildId::new(197_038_439_483_310_086).unwrap()
}

fn check_filled(guild: &GuildCreate) {
    let GuildCreate::Available(guild) = guild else {
        panic!("expected an available guild");
    };
    assert_eq!(guild.channels.len(), 2);
    for channel in &guild.channels {
        let Channel::Guild(channel) = channel else {
            panic!("expected guild channels, got {channel:?}");
        };
        assert_eq!(channel.guild_id, guild_id());
    }
    assert_eq!(guild.threads[0].guild_id, guild_id());
    assert_eq!(guild.voice_states[0].guild_id, Some(guild_id()));
    assert_eq!(guild.presences[0].guild_id, Some(guild_id()));
    assert_eq!(guild.members.len(), 1);
}

#[test]
fn available_guilds_get_guild_ids_filled() {
    // The guild `id` comes after `channels` in the fixture.
    let event =
        DispatchEvent::from_json(EventKind::GuildCreate, &mut GUILD.as_bytes().to_vec()).unwrap();
    assert_eq!(event.key(), Key::Guild(guild_id()));
    let DispatchEvent::GuildCreate(guild) = event else {
        panic!("expected GUILD_CREATE");
    };
    check_filled(&guild);
}

#[test]
fn the_serde_path_fills_too() {
    let guild: GuildCreate = serde_json::from_str(GUILD).unwrap();
    check_filled(&guild);
    assert_eq!(guild.id(), guild_id());
}

#[test]
fn unavailable_guilds_are_their_own_variant() {
    let json = r#"{"id": "197038439483310086", "unavailable": true}"#;
    let event =
        DispatchEvent::from_json(EventKind::GuildCreate, &mut json.as_bytes().to_vec()).unwrap();
    let DispatchEvent::GuildCreate(guild) = event else {
        panic!("expected GUILD_CREATE");
    };
    assert!(matches!(*guild, GuildCreate::Unavailable(_)));
    assert_eq!(guild.id(), guild_id());
    let guild: GuildCreate = serde_json::from_str(json).unwrap();
    assert!(matches!(guild, GuildCreate::Unavailable(_)));
}

#[test]
fn existing_guild_ids_are_kept() {
    let json = GUILD.replacen(r#""type": 0,"#, r#""type": 0, "guild_id": "1","#, 1);
    let event = DispatchEvent::from_json(EventKind::GuildCreate, &mut json.into_bytes()).unwrap();
    let DispatchEvent::GuildCreate(guild) = event else {
        panic!("expected GUILD_CREATE");
    };
    let GuildCreate::Available(guild) = *guild else {
        panic!("expected an available guild");
    };
    let Channel::Guild(first) = &guild.channels[0] else {
        panic!("expected a guild channel");
    };
    assert_eq!(first.guild_id.get(), 1);
}

#[test]
fn thread_list_sync_fills_threads() {
    let json = r#"{"guild_id": "5", "threads": [{"id": "6", "type": 11, "name": "t", "parent_id": "7",
        "owner_id": "8", "message_count": 0, "member_count": 0, "flags": 0, "rate_limit_per_user": 0,
        "last_message_id": null, "total_message_sent": 0, "thread_metadata": {"archived": false,
        "auto_archive_duration": 60, "archive_timestamp": "2026-01-02T03:04:05.678+00:00", "locked": false}}],
        "members": []}"#;
    let event =
        DispatchEvent::from_json(EventKind::ThreadListSync, &mut json.as_bytes().to_vec()).unwrap();
    let DispatchEvent::ThreadListSync(sync) = event else {
        panic!("expected THREAD_LIST_SYNC");
    };
    assert_eq!(sync.threads[0].guild_id.get(), 5);
}
