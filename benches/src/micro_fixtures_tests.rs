//! Checks of the instruction-count benchmarks' payloads.

use rda_base::time::Wall;
use rda_cache::{Cache, CachePolicy, MemberPolicy};
use rda_model::decode::DecodeReport;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::permissions::{ChannelPermissions, MemberView};

use crate::micro_fixtures::*;

/// Parses a payload and checks that the parser tolerated nothing: a
/// field left out or an element skipped would make the benchmark
/// measure less than a real payload.
fn parse(kind: EventKind, data: Vec<u8>) -> DispatchEvent {
    let mut report = DecodeReport::new();
    let event = DispatchEvent::from_json_reported(kind, &data, &mut report)
        .unwrap_or_else(|error| panic!("{kind} does not parse: {error}"));
    assert!(report.is_empty(), "{kind} was degraded: {report:?}");
    event
}

#[test]
fn payloads_parse_and_have_their_sizes() {
    let message = message_create();
    assert!((2_000..3_200).contains(&message.len()), "{}", message.len());
    assert!(matches!(
        parse(EventKind::MessageCreate, message),
        DispatchEvent::MessageCreate(_)
    ));
    let typical = typical_message_create();
    assert!((700..1_100).contains(&typical.len()), "{}", typical.len());
    let DispatchEvent::MessageCreate(message) = parse(EventKind::MessageCreate, typical) else {
        panic!("expected a message");
    };
    assert_eq!(message.content.as_str(), "See you at the meeting!");
    assert!(message.member.is_some() && message.embeds.is_empty());
    let small = small_message_create();
    assert!((700..1_300).contains(&small.len()), "{}", small.len());
    parse(EventKind::MessageCreate, small);
    let DispatchEvent::MessageCreate(components) =
        parse(EventKind::MessageCreate, components_message_create())
    else {
        panic!("expected a message");
    };
    assert_eq!(components.components.len(), 1);
    assert!(matches!(
        parse(EventKind::PresenceUpdate, presence_update()),
        DispatchEvent::PresenceUpdate(_)
    ));
    assert!(matches!(
        parse(EventKind::InteractionCreate, interaction_create()),
        DispatchEvent::InteractionCreate(_)
    ));
    for size in [GuildSize::SMALL, GuildSize::MEDIUM, GuildSize::LARGE] {
        parse(EventKind::GuildCreate, guild_create(GUILD_ID, size));
    }
}

#[test]
fn components_send_their_type_first() {
    // As Discord sends them; `json!` alone would sort `type` last.
    let message = String::from_utf8(message_create()).unwrap();
    assert!(message.contains(r#""components":[{"type":1,"id":1,"components":[{"type":2,"#));
}

#[test]
fn envelopes_wrap_the_payload() {
    let data = br#"{"a":1}"#;
    assert_eq!(
        dispatch("X", 3, data),
        br#"{"t":"X","s":3,"op":0,"d":{"a":1}}"#.to_vec()
    );
    assert_eq!(
        dispatch_data_first("X", 3, data),
        br#"{"op":0,"d":{"a":1},"s":3,"t":"X"}"#.to_vec()
    );
}

#[test]
fn member_events_and_permissions_apply_to_the_cache() {
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    cache.apply(&parse(
        EventKind::GuildCreate,
        guild_create(GUILD_ID, GuildSize::PERMISSIONS),
    ));
    let guild = GuildId::new(GUILD_ID).unwrap();
    assert_eq!(cache.guild(guild).unwrap().structure().roles().count(), 51);
    let new_user = FIRST_MEMBER_ID + 10_000;
    let user = UserId::new(new_user).unwrap();
    cache.apply(&parse(
        EventKind::GuildMemberAdd,
        member_add(GUILD_ID, new_user),
    ));
    assert!(cache.member(guild, user).is_some());
    cache.apply(&parse(
        EventKind::GuildMemberUpdate,
        member_update(GUILD_ID, new_user),
    ));
    assert_eq!(
        cache.member(guild, user).unwrap().nick.as_deref(),
        Some("renamed")
    );
    cache.apply(&parse(EventKind::GuildRoleUpdate, role_update(GUILD_ID, 3)));

    let roles: Vec<_> = roles_of_member(1, GuildSize::PERMISSIONS)
        .into_iter()
        .map(|id| rda_model::id::RoleId::new(id).unwrap())
        .collect();
    assert_eq!(roles.len(), 10);
    let member = MemberView::new(UserId::new(FIRST_MEMBER_ID + 1).unwrap(), &roles);
    let permissions = cache.permissions_in(
        guild,
        &member,
        ChannelId::new(CHANNEL_ID + 3).unwrap(),
        Wall::from_unix_millis(0),
    );
    assert!(
        matches!(permissions, ChannelPermissions::Known(_)),
        "{permissions:?}"
    );

    cache.apply(&parse(
        EventKind::GuildMemberRemove,
        member_remove(GUILD_ID, new_user),
    ));
    assert!(cache.member(guild, user).is_none());
}

#[test]
fn payloads_with_a_wrong_type_fail_but_keep_their_guild() {
    use rda_gateway::dispatch::Payload;
    use rda_gateway::pipeline::process;

    let cases = [
        ("MESSAGE_CREATE", message_create(), "channel_id"),
        (
            "GUILD_CREATE",
            guild_create(GUILD_ID, GuildSize::MEDIUM),
            "roles",
        ),
    ];
    for (event, data, field) in cases {
        let data = with_wrong_type(&data, field, serde_json::json!(true));
        let frame = dispatch(event, 42, &data);
        let Payload::ParseError(failed) = process::parse(bytes::Bytes::from(frame)) else {
            panic!("{event} with a wrong `{field}` parsed");
        };
        assert_eq!(failed.guild_id(), GuildId::new(GUILD_ID), "{event}");
    }
}

#[test]
fn numbered_guilds_and_member_chunks_fill_the_cache() {
    let size = GuildSize {
        roles: 20,
        channels: 30,
        members: 0,
        emojis: 10,
        overwrites: 2,
    };
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    for index in 0..3 {
        cache.apply(&parse(
            EventKind::GuildCreate,
            numbered_guild_create(index, size),
        ));
        cache.apply(&parse(
            EventKind::GuildMembersChunk,
            members_chunk(index, size, 1_000),
        ));
    }
    let stats = cache.stats();
    assert_eq!(stats.members, 3_000);
    // Channel IDs are unique across guilds (30 text channels and a
    // category each).
    assert_eq!(stats.channels, 3 * 31);
    for index in 0..3 {
        let guild = GuildId::new(FIRST_NUMBERED_GUILD_ID + index as u64).unwrap();
        let user = UserId::new(FIRST_MEMBER_ID + index as u64 * 10_000_000 + 999).unwrap();
        assert!(cache.member(guild, user).is_some());
        assert!(
            cache
                .channel(ChannelId::new(numbered_channel_id(index, 29)).unwrap())
                .is_some()
        );
    }
}

#[test]
fn typical_messages_differ_only_in_their_ids() {
    let message = typical_message(1_150_000_000_200_000_001, CHANNEL_ID + 4, FIRST_MEMBER_ID);
    let DispatchEvent::MessageCreate(message) = parse(EventKind::MessageCreate, message) else {
        panic!("expected a message");
    };
    assert_eq!(message.id.get(), 1_150_000_000_200_000_001);
    assert_eq!(message.channel_id.get(), CHANNEL_ID + 4);
}

#[test]
fn ready_lists_the_numbered_guilds() {
    let DispatchEvent::Ready(ready) = parse(EventKind::Ready, ready(10)) else {
        panic!("expected READY");
    };
    assert_eq!(ready.guilds.len(), 10);
}
