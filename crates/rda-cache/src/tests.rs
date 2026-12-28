use rda_base::time::Wall;
use rda_model::flags::MemberFlags;
use rda_model::gateway::EventKind;
use rda_model::id::{ChannelId, EntitlementId, RoleId, UserId};
use rda_model::permissions::{
    ChannelPermissions, GuildView, MemberView, Permissions, UnknownReason, permissions_in,
};

use rda_model::channel::Thread;
use rda_model::gateway::DispatchEvent;
use rda_model::scheduled_event::AnyScheduledEvent;

use super::*;

const GUILD: u64 = 197_038_439_483_310_086;
const TEXT: u64 = 41_771_983_423_143_937;
const VOICE: u64 = 41_771_983_423_143_938;
const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");

fn event(kind: EventKind, json: &str) -> DispatchEvent {
    DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
}

fn guild_id() -> GuildId {
    GuildId::new(GUILD).unwrap()
}

fn role(id: u64, permissions: u64) -> String {
    format!(
        r#"{{"id":"{id}","name":"r{id}","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":0,"permissions":"{permissions}","managed":false,"mentionable":false,"flags":0}}"#
    )
}

fn channel(id: u64, flags: i64) -> String {
    format!(
        r#"{{"id":"{id}","guild_id":"{GUILD}","name":"c","type":0,"position":1,"permission_overwrites":[],"flags":{flags}}}"#
    )
}

/// A cache with the fixture guild, whose @everyone can view and send.
fn cache() -> Cache {
    let cache = Cache::new();
    let json = FIXTURE.replacen(
        "\n  \"roles\": [],",
        &format!("\n  \"roles\": [{}],", role(GUILD, 3072)),
        1,
    );
    assert_ne!(json, FIXTURE, "the fixture's roles line moved");
    cache.apply(&event(EventKind::GuildCreate, &json));
    cache
}

fn structure(cache: &Cache) -> Arc<GuildStructure> {
    cache.guild(guild_id()).unwrap().structure()
}

fn permissions(cache: &Cache, channel: u64) -> ChannelPermissions {
    let member = MemberView::new(UserId::new(5).unwrap(), &[]);
    permissions_in(
        &*structure(cache),
        &member,
        ChannelId::new(channel).unwrap(),
        Wall::from_unix_millis(0),
    )
}

#[test]
fn guild_create_caches_a_ready_guild_with_roles_and_channels() {
    let cache = cache();
    let guild = cache.guild(guild_id()).unwrap();
    assert_eq!(guild.state(), GuildCacheState::Ready);
    let structure = guild.structure();
    assert_eq!(structure.name(), "Discord Testers");
    assert_eq!(structure.owner_id(), UserId::new(80_351_110_224_678_912));
    assert!(
        structure.guild().unwrap().roles.is_empty(),
        "roles live in their map"
    );
    assert_eq!(structure.channels().count(), 2, "threads are not channels");
    assert!(
        structure
            .channel(ChannelId::new(TEXT).unwrap())
            .unwrap()
            .visible()
            .is_some()
    );
    assert_eq!(
        permissions(&cache, TEXT).known(),
        Some(Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES)
    );
}

#[test]
fn obfuscated_channels_keep_only_reliable_fields_and_have_unknown_permissions() {
    let cache = cache();
    let before = structure(&cache);
    let hidden_event = cache.apply(&event(EventKind::ChannelUpdate, &channel(TEXT, 1 << 17)));
    let Some(CacheEvent::ChannelHidden { id, last_known, .. }) = hidden_event else {
        panic!("expected ChannelHidden, got {hidden_event:?}");
    };
    assert_eq!(id.get(), TEXT);
    assert_eq!(
        &*last_known.unwrap().name,
        "general",
        "the data from before"
    );
    let hidden = structure(&cache);
    let CachedChannel::Obfuscated(channel_data) =
        hidden.channel(ChannelId::new(TEXT).unwrap()).unwrap()
    else {
        panic!("expected an obfuscated channel");
    };
    assert_eq!((channel_data.position, channel_data.parent_id), (1, None));
    assert_eq!(
        permissions(&cache, TEXT),
        ChannelPermissions::Unknown(UnknownReason::Obfuscated)
    );
    assert!(
        before
            .channel(ChannelId::new(TEXT).unwrap())
            .unwrap()
            .visible()
            .is_some(),
        "a version a reader holds does not change"
    );

    // Moving a hidden channel is an ordinary update.
    let mut moved = channel(TEXT, 1 << 17).replace(r#""position":1"#, r#""position":2"#);
    assert!(
        cache
            .apply(&event(EventKind::ChannelUpdate, &moved))
            .is_none()
    );
    assert_eq!(
        structure(&cache)
            .channel(ChannelId::new(TEXT).unwrap())
            .unwrap()
            .position(),
        2
    );

    moved = channel(TEXT, 0);
    let revealed = cache.apply(&event(EventKind::ChannelUpdate, &moved));
    assert!(
        matches!(&revealed, Some(CacheEvent::ChannelRevealed { channel }) if channel.id.get() == TEXT),
        "{revealed:?}"
    );
    assert!(
        permissions(&cache, TEXT).known().is_some(),
        "revealed again"
    );
    assert!(
        cache
            .apply(&event(EventKind::ChannelUpdate, &moved))
            .is_none(),
        "a visible channel's update is ordinary"
    );
    cache.apply(&event(EventKind::ChannelDelete, &channel(VOICE, 0)));
    assert!(
        structure(&cache)
            .channel(ChannelId::new(VOICE).unwrap())
            .is_none()
    );
}

#[test]
fn role_events_and_guild_updates_change_the_roles() {
    let cache = cache();
    let role_event = |id, permissions| {
        format!(
            r#"{{"guild_id":"{GUILD}","role":{}}}"#,
            role(id, permissions)
        )
    };
    cache.apply(&event(EventKind::GuildRoleCreate, &role_event(7, 8)));
    assert_eq!(
        structure(&cache)
            .role(RoleId::new(7).unwrap())
            .unwrap()
            .permissions,
        Permissions::ADMINISTRATOR
    );
    cache.apply(&event(EventKind::GuildRoleUpdate, &role_event(7, 0)));
    assert!(
        structure(&cache)
            .role(RoleId::new(7).unwrap())
            .unwrap()
            .permissions
            .is_empty()
    );
    cache.apply(&event(
        EventKind::GuildRoleDelete,
        &format!(r#"{{"guild_id":"{GUILD}","role_id":"7"}}"#),
    ));
    assert!(structure(&cache).role(RoleId::new(7).unwrap()).is_none());
    assert_eq!(structure(&cache).roles().count(), 1);
}

#[test]
fn the_role_hierarchy_orders_by_position_then_by_lower_id() {
    const OWNER: u64 = 80_351_110_224_678_912;
    let cache = cache();
    let positioned = |id: u64, position: i64, name: &str| {
        let json = role(id, 0)
            .replace(r#""position":0"#, &format!(r#""position":{position}"#))
            .replace(
                &format!(r#""name":"r{id}""#),
                &format!(r#""name":"{name}""#),
            );
        format!(r#"{{"guild_id":"{GUILD}","role":{json}}}"#)
    };
    // Two moderator roles share position 2; the lower ID (10) ranks higher.
    for (id, position, name) in [
        (10, 2, "Moderator"),
        (11, 2, "Moderator"),
        (12, 1, "Member"),
    ] {
        cache.apply(&event(
            EventKind::GuildRoleCreate,
            &positioned(id, position, name),
        ));
    }
    let guild = structure(&cache);
    let ids =
        |ids: &[u64]| -> Vec<RoleId> { ids.iter().map(|id| RoleId::new(*id).unwrap()).collect() };
    let everyone = guild_id().everyone_role();
    assert_eq!(guild.everyone_role().unwrap().id, everyone);
    assert!(guild.everyone_role().unwrap().is_everyone(guild_id()));

    assert_eq!(guild.highest_role(&ids(&[12, 11])).unwrap().id.get(), 11);
    assert_eq!(
        guild.highest_role(&ids(&[11, 10, 12])).unwrap().id.get(),
        10
    );
    assert_eq!(
        guild.highest_role(&[]).unwrap().id,
        everyone,
        "@everyone without roles"
    );
    assert_eq!(
        guild.highest_role(&ids(&[99])).unwrap().id,
        everyone,
        "unknown roles are skipped"
    );
    assert_eq!(guild.role_named("Moderator").unwrap().id.get(), 10);
    assert_eq!(guild.role_named("Member").unwrap().id.get(), 12);
    assert!(
        guild.role_named("member").is_none(),
        "names are case-sensitive"
    );

    assert!(guild.outranks(&ids(&[10]), &ids(&[11])));
    assert!(!guild.outranks(&ids(&[11]), &ids(&[10])));
    assert!(guild.outranks(&ids(&[12]), &[]));
    assert!(
        !guild.outranks(&ids(&[12]), &ids(&[12])),
        "equal ranks do not outrank"
    );

    let (owner, someone, other) = (
        UserId::new(OWNER).unwrap(),
        UserId::new(5).unwrap(),
        UserId::new(6).unwrap(),
    );
    assert_eq!(guild.owner_id(), Some(owner));
    assert!(guild.member_outranks(owner, &[], someone, &ids(&[10])));
    assert!(!guild.member_outranks(someone, &ids(&[10]), owner, &[]));
    assert!(guild.member_outranks(someone, &ids(&[10]), other, &ids(&[12])));
    assert!(!guild.member_outranks(someone, &ids(&[10]), someone, &[]));

    // The whole guild lists the roles from the map, lowest first.
    assert!(guild.guild().unwrap().roles.is_empty());
    let whole = guild.to_guild().unwrap();
    let order: Vec<u64> = whole.roles.iter().map(|role| role.id.get()).collect();
    assert_eq!(order, [GUILD, 12, 10, 11]);
    assert_eq!(whole.name, guild.guild().unwrap().name);
}

#[test]
fn outages_keep_the_guild_and_leaving_removes_it() {
    let cache = cache();
    cache.apply(&event(
        EventKind::GuildDelete,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    let guild = cache.guild(guild_id()).unwrap();
    assert_eq!(guild.state(), GuildCacheState::Unavailable);
    assert_eq!(
        guild.structure().channels().count(),
        2,
        "the data is kept through an outage"
    );
    cache.apply(&event(
        EventKind::GuildDelete,
        &format!(r#"{{"id":"{GUILD}"}}"#),
    ));
    assert!(cache.guild(guild_id()).is_none());
    // Events for guilds the cache does not know are ignored.
    cache.apply(&event(EventKind::ChannelCreate, &channel(TEXT, 0)));
    assert_eq!(cache.guild_count(), 0);
}

#[test]
fn ready_marks_listed_guilds_and_prunes_unlisted_ones_of_its_shard_only() {
    let cache = cache();
    // Two more guilds, one on each shard of two.
    let (even, odd) = (2u64 << 22, 3u64 << 22);
    for id in [even, odd] {
        cache.apply(&event(
            EventKind::GuildCreate,
            &format!(r#"{{"id":"{id}","unavailable":true}}"#),
        ));
    }
    let fixture_shard = (GUILD >> 22) % 2;
    let ready = format!(
        r#"{{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[{{"id":"{GUILD}","unavailable":true}},{{"id":"9","unavailable":true}}],"user":{{"id":"1","username":"bot","discriminator":"0","global_name":null,"avatar":null}},"application":{{"id":"1","flags":0}},"shard":[{fixture_shard},2]}}"#
    );
    cache.apply(&event(EventKind::Ready, &ready));
    assert_eq!(
        cache.guild(guild_id()).unwrap().state(),
        GuildCacheState::Stale
    );
    assert_eq!(
        cache.guild(GuildId::new(9).unwrap()).unwrap().state(),
        GuildCacheState::Loading
    );
    let (same_shard, other_shard) = if fixture_shard == 0 {
        (even, odd)
    } else {
        (odd, even)
    };
    assert!(
        cache.guild(GuildId::new(same_shard).unwrap()).is_none(),
        "not listed: gone"
    );
    assert!(
        cache.guild(GuildId::new(other_shard).unwrap()).is_some(),
        "another shard's guild stays"
    );
}

const BOT: u64 = 80_351_110_224_678_912;
const THREAD: u64 = 41_771_983_423_143_939;

fn ready_json(user: u64) -> String {
    format!(
        r#"{{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[{{"id":"{GUILD}","unavailable":true}}],"user":{{"id":"{user}","username":"bot","discriminator":"0","global_name":null,"avatar":null}},"application":{{"id":"1","flags":0}}}}"#
    )
}

/// A cache after READY for the bot (the fixture's only member) and the
/// fixture guild, owned by someone else.
fn bot_cache() -> Cache {
    let cache = Cache::new();
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    assert_eq!(
        cache.guild(guild_id()).unwrap().state(),
        GuildCacheState::Loading
    );
    let json = FIXTURE
        .replace(r#""owner_id": "80351110224678912""#, r#""owner_id": "1""#)
        .replacen(
            "\n  \"roles\": [],",
            &format!("\n  \"roles\": [{}],", role(GUILD, 3072 | (1 << 38))),
            1,
        );
    cache.apply(&event(EventKind::GuildCreate, &json));
    cache
}

#[test]
fn a_guild_without_data_has_no_name() {
    let cache = Cache::new();
    assert_eq!(cache.guild_name(guild_id()), None);
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    assert_eq!(cache.guild_name(guild_id()), None);
    let cache = bot_cache();
    let name = cache.guild_name(guild_id()).unwrap();
    let structure = cache.guild(guild_id()).unwrap().structure();
    assert_eq!(name, structure.guild().unwrap().name);
    assert!(!name.is_empty());
}

#[test]
fn the_places_of_a_thread_are_its_channel_and_category() {
    const CATEGORY: u64 = 70;
    let cache = bot_cache();
    let id = |id| ChannelId::new(id).unwrap();
    let channel = |id: u64, kind: u8, parent: &str| {
        format!(
            r#"{{"id":"{id}","guild_id":"{GUILD}","type":{kind},"name":"c","position":0,"flags":0,"permission_overwrites":[],"parent_id":{parent}}}"#
        )
    };
    cache.apply(&event(
        EventKind::ChannelCreate,
        &channel(CATEGORY, 4, "null"),
    ));
    let text = channel(71, 0, &format!(r#""{CATEGORY}""#));
    cache.apply(&event(EventKind::ChannelCreate, &text));
    let thread = thread_json(THREAD, 11, true).replace(&TEXT.to_string(), "71");
    cache.apply(&event(EventKind::ThreadCreate, &thread));

    let guild = cache.guild(guild_id()).unwrap();
    let places = |channel| guild.channel_and_parents(id(channel));
    assert_eq!(places(THREAD), [id(THREAD), id(71), id(CATEGORY)]);
    assert_eq!(places(71), [id(71), id(CATEGORY)]);
    assert_eq!(places(CATEGORY), [id(CATEGORY)]);
    assert_eq!(places(5), [id(5)], "an unknown channel is its only place");
}

#[test]
fn permission_checks_take_the_time_of_a_context() {
    let cache = bot_cache();
    let now = rda_model::timestamp::Timestamp::from_unix_millis(0).unwrap();
    let text = ChannelId::new(TEXT).unwrap();
    assert_eq!(
        cache.current_permissions_in(guild_id(), text, now),
        bot_permissions(&cache, TEXT)
    );
    assert!(cache.bot_permissions(guild_id(), now).is_ok());
}

#[test]
fn roles_with_an_owner_are_found_by_their_tags() {
    let cache = bot_cache();
    assert!(cache.current_bot_role(guild_id()).is_none());
    assert!(structure(&cache).booster_role().is_none());
    let tagged = |id: u64, tags: &str| {
        let json = role(id, 0).replace(r#""flags":0"#, &format!(r#""flags":0,"tags":{tags}"#));
        format!(r#"{{"guild_id":"{GUILD}","role":{json}}}"#)
    };
    for (id, tags) in [
        (30, format!(r#"{{"bot_id":"{BOT}"}}"#)),
        (31, r#"{"bot_id":"77"}"#.to_owned()),
        (32, r#"{"premium_subscriber":null}"#.to_owned()),
    ] {
        cache.apply(&event(EventKind::GuildRoleCreate, &tagged(id, &tags)));
    }
    let guild = structure(&cache);
    assert_eq!(cache.current_bot_role(guild_id()).unwrap().id.get(), 30);
    let other = guild.bot_role(UserId::new(77).unwrap());
    assert_eq!(other.unwrap().id.get(), 31);
    assert!(guild.bot_role(UserId::new(78).unwrap()).is_none());
    assert_eq!(guild.booster_role().unwrap().id.get(), 32);
}

fn bot_permissions(cache: &Cache, channel: u64) -> ChannelPermissions {
    cache.current_permissions_in(
        guild_id(),
        ChannelId::new(channel).unwrap(),
        Wall::from_unix_millis(0),
    )
}

fn thread_json(id: u64, kind: u8, member: bool) -> String {
    let member = if member {
        format!(
            r#","member":{{"id":"{id}","user_id":"{BOT}","join_timestamp":"2026-01-02T03:04:05.678+00:00","flags":0}}"#
        )
    } else {
        String::new()
    };
    format!(
        r#"{{"id":"{id}","guild_id":"{GUILD}","type":{kind},"name":"t","parent_id":"{TEXT}","owner_id":"1","message_count":0,"member_count":1,"flags":0,"total_message_sent":0,"thread_metadata":{{"archived":false,"auto_archive_duration":60,"locked":false}}{member}}}"#
    )
}

#[test]
fn the_bots_membership_gives_its_permissions_and_follows_member_updates() {
    let cache = bot_cache();
    assert_eq!(cache.current_user_id(), UserId::new(BOT));
    assert!(
        cache
            .current_member(guild_id())
            .unwrap()
            .joined_at
            .is_some()
    );
    let everyone = Permissions::VIEW_CHANNEL
        | Permissions::SEND_MESSAGES
        | Permissions::SEND_MESSAGES_IN_THREADS;
    assert_eq!(bot_permissions(&cache, TEXT).known(), Some(everyone));

    cache.apply(&event(
        EventKind::GuildRoleCreate,
        &format!(r#"{{"guild_id":"{GUILD}","role":{}}}"#, role(7, 8)),
    ));
    let update = format!(
        r#"{{"guild_id":"{GUILD}","roles":["7"],"user":{{"id":"{BOT}","username":"bot","discriminator":"0","global_name":null,"avatar":null}},"nick":"n","avatar":null,"premium_since":null,"pending":false,"deaf":false,"mute":false,"flags":0}}"#
    );
    cache.apply(&event(EventKind::GuildMemberUpdate, &update));
    let member = cache.current_member(guild_id()).unwrap();
    assert_eq!(member.nick.as_deref(), Some("n"));
    assert!(
        member.joined_at.is_some(),
        "kept when the update leaves it out"
    );
    assert_eq!(
        bot_permissions(&cache, TEXT).known(),
        Some(Permissions::all())
    );

    // Other members are not cached by default.
    let other = update.replace(&BOT.to_string(), "5");
    cache.apply(&event(EventKind::GuildMemberUpdate, &other));
    assert!(
        cache
            .guild(guild_id())
            .unwrap()
            .member(UserId::new(5).unwrap())
            .is_none()
    );
}

#[test]
fn a_user_update_changes_the_bots_cached_user() {
    let update = |name: &str| {
        event(
            EventKind::UserUpdate,
            &format!(
                r#"{{"id":"{BOT}","username":"{name}","discriminator":"0","global_name":null,"avatar":null}}"#
            ),
        )
    };
    let cache = bot_cache();
    cache.apply(&update("renamed"));
    let member = cache.current_member(guild_id()).unwrap();
    assert_eq!(&*member.user().username, "renamed");

    // The member update that tells the same change still has the old user.
    let update_member = event(
        EventKind::GuildMemberUpdate,
        &format!(
            r#"{{"guild_id":"{GUILD}","roles":[],"user":{{"id":"{BOT}","username":"again","discriminator":"0","global_name":null,"avatar":null}},"nick":null,"avatar":null,"premium_since":null,"pending":false,"deaf":false,"mute":false,"flags":0}}"#
        ),
    );
    cache.apply(&update("again"));
    let Some(OldValue::Member(old)) = cache.old_value(&update_member, None) else {
        panic!("expected the old member");
    };
    assert_eq!(&*old.user().username, "renamed");

    // A user no cached membership uses is not added.
    let empty = Cache::new();
    empty.apply(&update("renamed"));
    assert_eq!(empty.user_count(), 0);
}

#[test]
fn pins_updates_move_the_time_of_the_newest_pin() {
    let cache = bot_cache();
    cache.apply(&event(
        EventKind::ThreadCreate,
        &thread_json(THREAD, 11, false),
    ));
    let pins = |id: u64, at: &str| {
        event(
            EventKind::ChannelPinsUpdate,
            &format!(r#"{{"guild_id":"{GUILD}","channel_id":"{id}","last_pin_timestamp":{at}}}"#),
        )
    };
    let pinned = |id: u64| {
        let id = ChannelId::new(id).unwrap();
        let guild = cache.guild(guild_id()).unwrap();
        match guild.thread(id) {
            Some(thread) => thread.last_pin_timestamp,
            None => {
                let structure = guild.structure();
                let channel = structure.channel(id).and_then(CachedChannel::visible);
                channel.unwrap().last_pin_timestamp
            }
        }
    };
    let version = || cache.guild(guild_id()).unwrap().version();
    let time = "2026-01-02T03:04:05.678+00:00";
    for id in [TEXT, THREAD] {
        let before = version();
        cache.apply(&pins(id, &format!("\"{time}\"")));
        assert_eq!(pinned(id), Some(time.parse().unwrap()));
        assert_ne!(version(), before, "an older fetch must not undo it");
        // The last pin was removed.
        cache.apply(&pins(id, "null"));
        assert_eq!(pinned(id), None);
    }

    // A channel the bot cannot see stays without data.
    cache.apply(&event(EventKind::ChannelUpdate, &channel(TEXT, 1 << 17)));
    cache.apply(&pins(TEXT, &format!("\"{time}\"")));
    let hidden = structure(&cache);
    assert!(matches!(
        hidden.channel(ChannelId::new(TEXT).unwrap()),
        Some(CachedChannel::Obfuscated(_))
    ));
}

#[test]
fn a_member_update_keeps_the_fields_it_leaves_out() {
    let cache = bot_cache();
    let user = format!(
        r#""user":{{"id":"{BOT}","username":"bot","discriminator":"0","global_name":null,"avatar":null}}"#
    );
    let full = format!(
        r#"{{"guild_id":"{GUILD}","roles":[],{user},"nick":null,"avatar":null,"banner":null,"joined_at":"2026-01-02T03:04:05.678+00:00","deaf":true,"mute":true,"pending":true,"flags":2}}"#
    );
    cache.apply(&event(EventKind::GuildMemberUpdate, &full));
    let member = cache.current_member(guild_id()).unwrap();
    assert!(member.deaf && member.mute && member.pending);
    assert_eq!(member.flags, MemberFlags::COMPLETED_ONBOARDING);

    // A nickname change without `deaf`, `mute`, `pending` and `flags`.
    let renamed = format!(
        r#"{{"guild_id":"{GUILD}","roles":[],{user},"nick":"n","avatar":null,"banner":null,"joined_at":null}}"#
    );
    cache.apply(&event(EventKind::GuildMemberUpdate, &renamed));
    let member = cache.current_member(guild_id()).unwrap();
    assert_eq!(member.nick.as_deref(), Some("n"));
    assert!(member.deaf, "still deafened");
    assert!(member.mute, "still muted");
    assert!(member.pending, "still pending");
    assert_eq!(
        member.flags,
        MemberFlags::COMPLETED_ONBOARDING,
        "flags kept"
    );

    // Fields that are sent replace the cached ones.
    let undeafened = renamed.replace(r#""joined_at":null"#, r#""joined_at":null,"deaf":false"#);
    cache.apply(&event(EventKind::GuildMemberUpdate, &undeafened));
    let member = cache.current_member(guild_id()).unwrap();
    assert!(!member.deaf && member.mute);
}

#[test]
fn threads_follow_their_events_and_private_ones_need_membership() {
    let cache = bot_cache();
    let guild = cache.guild(guild_id()).unwrap();
    assert_eq!(guild.threads().len(), 1);
    assert!(
        bot_permissions(&cache, THREAD).known().is_some(),
        "public thread"
    );

    // A private thread the bot was not added to is invisible.
    let private = 50;
    cache.apply(&event(
        EventKind::ThreadCreate,
        &thread_json(private, 12, false),
    ));
    assert_eq!(
        bot_permissions(&cache, private).known(),
        Some(Permissions::empty())
    );
    cache.apply(&event(EventKind::ThreadMemberUpdate, &format!(
        r#"{{"id":"{private}","guild_id":"{GUILD}","user_id":"{BOT}","join_timestamp":"2026-01-02T03:04:05.678+00:00","flags":0}}"#
    )));
    assert!(guild.joined_thread(ChannelId::new(private).unwrap()));
    assert!(
        bot_permissions(&cache, private)
            .known()
            .unwrap()
            .contains(Permissions::VIEW_CHANNEL)
    );
    // An update says nothing about membership; it is kept.
    cache.apply(&event(
        EventKind::ThreadUpdate,
        &thread_json(private, 12, false),
    ));
    assert!(guild.joined_thread(ChannelId::new(private).unwrap()));
    cache.apply(&event(EventKind::ThreadMembersUpdate, &format!(
        r#"{{"id":"{private}","guild_id":"{GUILD}","member_count":0,"removed_member_ids":["{BOT}"]}}"#
    )));
    assert!(!guild.joined_thread(ChannelId::new(private).unwrap()));
    assert!(
        guild.thread(ChannelId::new(private).unwrap()).is_none(),
        "the bot learns nothing more of a private thread it is not in"
    );

    // A sync of the parent replaces its active threads.
    cache.apply(&event(EventKind::ThreadListSync, &format!(
        r#"{{"guild_id":"{GUILD}","channel_ids":["{TEXT}"],"threads":[{}],"members":[{{"id":"51","user_id":"{BOT}","join_timestamp":"2026-01-02T03:04:05.678+00:00","flags":0}}]}}"#,
        thread_json(51, 11, false)
    )));
    let ids: Vec<u64> = guild
        .threads()
        .iter()
        .map(|thread| thread.id.get())
        .collect();
    assert_eq!(ids, [51]);
    assert!(guild.joined_thread(ChannelId::new(51).unwrap()));

    cache.apply(&event(EventKind::ThreadCreate, &thread_json(52, 11, true)));
    assert!(guild.joined_thread(ChannelId::new(52).unwrap()));
    cache.apply(&event(
        EventKind::ThreadDelete,
        &format!(r#"{{"id":"52","guild_id":"{GUILD}","parent_id":"{TEXT}","type":11}}"#),
    ));
    assert!(guild.thread(ChannelId::new(52).unwrap()).is_none());
    // Deleting the parent deletes its threads.
    cache.apply(&event(EventKind::ChannelDelete, &channel(TEXT, 0)));
    assert!(guild.threads().is_empty());
}

#[test]
fn guild_create_threads_with_the_bots_member_are_joined() {
    // discord: developers/resources/channel.mdx, "Thread Member Structure":
    // the member inside each GUILD_CREATE thread has no `id` or `user_id`.
    let cache = Cache::new();
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    let json = FIXTURE.replacen(
        r#""total_message_sent": 1,"#,
        r#""total_message_sent": 1, "member": {"join_timestamp": "2026-01-02T03:04:05.678+00:00", "flags": 1},"#,
        1,
    );
    assert_ne!(json, FIXTURE);
    cache.apply(&event(EventKind::GuildCreate, &json));
    let guild = cache.guild(guild_id()).unwrap();
    assert_eq!(guild.state(), GuildCacheState::Ready);
    assert!(guild.joined_thread(ChannelId::new(THREAD).unwrap()));

    // A synced member without its thread's ID cannot be placed; the
    // threads are still synced.
    cache.apply(&event(EventKind::ThreadListSync, &format!(
        r#"{{"guild_id":"{GUILD}","channel_ids":["{TEXT}"],"threads":[{}],"members":[{{"join_timestamp":"2026-01-02T03:04:05.678+00:00","flags":0}}]}}"#,
        thread_json(51, 11, false)
    )));
    assert!(guild.thread(ChannelId::new(51).unwrap()).is_some());
    assert!(!guild.joined_thread(ChannelId::new(51).unwrap()));
}

#[test]
fn permissions_are_unknown_until_the_guild_is_ready() {
    let cache = Cache::new();
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    let member = MemberView::new(UserId::new(BOT).unwrap(), &[]);
    let channel = ChannelId::new(TEXT).unwrap();
    let now = Wall::from_unix_millis(0);
    let not_ready = ChannelPermissions::Unknown(UnknownReason::GuildNotReady);
    assert_eq!(
        cache.permissions_in(guild_id(), &member, channel, now),
        not_ready
    );
    assert_eq!(bot_permissions(&cache, TEXT), not_ready);
    assert_eq!(
        cache.permissions_in(GuildId::new(9).unwrap(), &member, channel, now),
        not_ready
    );
}

#[test]
fn a_suspect_guild_has_unknown_permissions_until_its_next_guild_create() {
    let cache = bot_cache();
    cache.mark_suspect(guild_id());
    assert_eq!(
        bot_permissions(&cache, TEXT),
        ChannelPermissions::Unknown(UnknownReason::GuildNotReady)
    );
    cache.mark_suspect(GuildId::new(9).unwrap());
    assert!(cache.guild(GuildId::new(9).unwrap()).is_none());
}

#[test]
fn a_guild_whose_create_was_lost_is_suspect_even_if_it_was_unknown() {
    let cache = bot_cache();
    let new = GuildId::new(9).unwrap();
    cache.mark_for_refetch(new);
    cache.mark_for_refetch(guild_id());
    assert_eq!(cache.suspect_marks(), 2);
    assert_eq!(cache.guild(new).unwrap().state(), GuildCacheState::Suspect);
    assert_eq!(
        cache.guild(guild_id()).unwrap().state(),
        GuildCacheState::Suspect
    );
    let mut suspect = cache.guilds_in_state(GuildCacheState::Suspect);
    suspect.sort_unstable();
    assert_eq!(suspect, vec![new, guild_id()]);
    let stats = cache.stats();
    assert_eq!(stats.guilds_in(GuildCacheState::Suspect), 2);
    assert_eq!(stats.guilds_in(GuildCacheState::Ready), 0);
}

#[test]
fn suspect_marks_count_only_known_guilds_and_states_can_be_listed() {
    let cache = bot_cache();
    assert_eq!(cache.suspect_marks(), 0);
    assert!(cache.guilds_in_state(GuildCacheState::Suspect).is_empty());
    assert_eq!(
        cache.guilds_in_state(GuildCacheState::Ready),
        vec![guild_id()]
    );
    cache.mark_suspect(GuildId::new(9).unwrap());
    assert_eq!(cache.suspect_marks(), 0);
    cache.mark_suspect(guild_id());
    cache.mark_suspect(guild_id());
    assert_eq!(cache.suspect_marks(), 2);
    assert_eq!(
        cache.guilds_in_state(GuildCacheState::Suspect),
        vec![guild_id()]
    );
}

#[test]
fn hiding_a_channel_evicts_its_threads() {
    let cache = bot_cache();
    let guild = cache.guild(guild_id()).unwrap();
    assert_eq!(guild.threads().len(), 1);
    let hidden = cache.apply(&event(EventKind::ChannelUpdate, &channel(TEXT, 1 << 17)));
    assert_eq!(hidden.unwrap().guild_id(), guild_id());
    assert!(guild.threads().is_empty());
    // A channel the cache never saw that arrives hidden.
    let unseen = cache.apply(&event(EventKind::ChannelUpdate, &channel(77, 1 << 17)));
    assert!(matches!(
        unseen,
        Some(CacheEvent::ChannelHidden {
            last_known: None,
            ..
        })
    ));
}

#[test]
fn apply_at_applies_each_guild_event_once_and_orders_by_epoch() {
    let cache = Cache::new();
    let create = event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    );
    let role_create = event(
        EventKind::GuildRoleCreate,
        &format!(r#"{{"guild_id":"{GUILD}","role":{}}}"#, role(7, 0)),
    );
    let role_delete = event(
        EventKind::GuildRoleDelete,
        &format!(r#"{{"guild_id":"{GUILD}","role_id":"7"}}"#),
    );
    let at = EventPosition::new;
    assert!(cache.apply_at(&create, at(1, 1)).is_none());
    let guild = cache.guild(guild_id()).unwrap();
    assert_eq!(guild.applied(), Some(at(1, 1)));
    cache.apply_at(&role_create, at(1, 2));
    cache.apply_at(&role_delete, at(1, 3));
    // Delivered again: skipped, so the deleted role does not come back.
    cache.apply_at(&role_create, at(1, 2));
    assert!(guild.structure().role(RoleId::new(7).unwrap()).is_none());
    assert_eq!(guild.applied(), Some(at(1, 3)));
    // A new session starts its sequence numbers again.
    cache.apply_at(&role_create, at(2, 1));
    assert!(guild.structure().role(RoleId::new(7).unwrap()).is_some());
    assert_eq!(guild.applied(), Some(at(2, 1)));
    // The bot was removed and invited again: a new guild with the position
    // of its own first event.
    let delete = event(EventKind::GuildDelete, &format!(r#"{{"id":"{GUILD}"}}"#));
    cache.apply_at(&delete, at(2, 2));
    assert!(cache.guild(guild_id()).is_none());
    cache.apply_at(&create, at(2, 3));
    let again = cache.guild(guild_id()).unwrap();
    assert_eq!(again.applied(), Some(at(2, 3)));
}

#[test]
fn apply_at_keeps_shard_zero_entitlements_out_of_guild_ordering() {
    // The guild lives on another shard; its entitlements come on shard 0,
    // whose positions are a different stream.
    let cache = Cache::new();
    let at = EventPosition::new;
    cache.apply_at(
        &event(
            EventKind::GuildCreate,
            &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
        ),
        at(1, 50),
    );
    let guild = cache.guild(guild_id()).unwrap();
    let owner = format!(r#""guild_id":"{GUILD}""#);
    let create = event(
        EventKind::EntitlementCreate,
        &entitlement_json(1, &owner, "null", false),
    );
    // Behind the guild's own position, but not a repeat: still applied.
    cache.apply_at(&create, at(1, 10));
    assert_eq!(cache.guild_entitlements(guild_id()).len(), 1);
    assert_eq!(guild.applied(), Some(at(1, 50)));
    // Ahead of it: must not move the guild's position, or the guild's own
    // next event would be dropped as a repeat.
    let update = event(
        EventKind::EntitlementUpdate,
        &entitlement_json(1, &owner, r#""2026-02-01T00:00:00+00:00""#, false),
    );
    assert!(cache.old_value(&update, Some(at(1, 10))).is_some());
    cache.apply_at(&update, at(9, 999));
    assert_eq!(guild.applied(), Some(at(1, 50)));
    let role_create = event(
        EventKind::GuildRoleCreate,
        &format!(r#"{{"guild_id":"{GUILD}","role":{}}}"#, role(7, 0)),
    );
    cache.apply_at(&role_create, at(1, 51));
    assert!(guild.structure().role(RoleId::new(7).unwrap()).is_some());
    assert_eq!(guild.applied(), Some(at(1, 51)));
}

fn guild_channel(json: &str) -> rda_model::guild::GuildChannel {
    let DispatchEvent::ChannelCreate(channel) = event(EventKind::ChannelCreate, json) else {
        unreachable!()
    };
    let rda_model::channel::Channel::Guild(channel) = *channel else {
        panic!("expected a guild channel");
    };
    channel
}

fn fill(channel: rda_model::guild::GuildChannel) -> CacheCommand {
    CacheCommand::FillIfAbsent(CacheEntity::Channel(Box::new(channel)))
}

#[test]
fn fills_go_through_the_shards_mailbox_and_never_override_events() {
    let cache = Cache::new();
    assert!(matches!(
        cache.submit(fill(guild_channel(&channel(60, 0)))),
        Err(SubmitError::NoSession(_))
    ));
    let cache = bot_cache();
    let guild = cache.guild(guild_id()).unwrap();
    // READY had no `shard` field: one shard, number 0.
    let shard = 0;

    // A stale REST copy of a channel the cache has does not replace it.
    let stale = guild_channel(&channel(TEXT, 0).replace(r#""name":"c""#, r#""name":"stale""#));
    cache.submit(fill(stale)).unwrap();
    // A channel deleted after the request was sent does not come back.
    cache.apply(&event(EventKind::ChannelDelete, &channel(VOICE, 0)));
    assert!(guild.is_tombstoned(ChannelId::new(VOICE).unwrap()));
    cache
        .submit(fill(guild_channel(&channel(VOICE, 0))))
        .unwrap();
    // A missing one is added, but only when the shard's writer runs.
    cache.submit(fill(guild_channel(&channel(60, 0)))).unwrap();
    assert!(
        guild
            .structure()
            .channel(ChannelId::new(60).unwrap())
            .is_none()
    );
    assert_eq!(cache.run_commands(shard + 1), 0, "another shard's mailbox");
    assert_eq!(cache.run_commands(shard), 3);

    let structure = guild.structure();
    let text = structure.channel(ChannelId::new(TEXT).unwrap()).unwrap();
    assert_eq!(&*text.visible().unwrap().name, "general");
    assert!(structure.channel(ChannelId::new(VOICE).unwrap()).is_none());
    assert!(structure.channel(ChannelId::new(60).unwrap()).is_some());
}

#[test]
fn role_and_thread_fills_respect_deletes_and_hidden_parents() {
    let cache = bot_cache();
    let guild = cache.guild(guild_id()).unwrap();
    let role_event = event(
        EventKind::GuildRoleCreate,
        &format!(r#"{{"guild_id":"{GUILD}","role":{}}}"#, role(7, 0)),
    );
    let DispatchEvent::GuildRoleCreate(role_event) = role_event else {
        unreachable!()
    };
    let fill_role = || {
        CacheCommand::FillIfAbsent(CacheEntity::Role {
            guild_id: guild_id(),
            role: Box::new(role_event.role.clone()),
        })
    };
    cache.submit(fill_role()).unwrap();
    cache.run_commands(0);
    assert!(guild.structure().role(RoleId::new(7).unwrap()).is_some());
    cache.apply(&event(
        EventKind::GuildRoleDelete,
        &format!(r#"{{"guild_id":"{GUILD}","role_id":"7"}}"#),
    ));
    cache.submit(fill_role()).unwrap();
    cache.run_commands(0);
    assert!(guild.structure().role(RoleId::new(7).unwrap()).is_none());

    let DispatchEvent::ThreadUpdate(thread) =
        event(EventKind::ThreadUpdate, &thread_json(53, 11, false))
    else {
        unreachable!()
    };
    let fill_thread =
        || CacheCommand::FillIfAbsent(CacheEntity::Thread(Box::new(Thread::clone(&thread))));
    cache.apply(&event(EventKind::ChannelUpdate, &channel(TEXT, 1 << 17)));
    cache.submit(fill_thread()).unwrap();
    cache.run_commands(0);
    assert!(
        guild.thread(ChannelId::new(53).unwrap()).is_none(),
        "parent is hidden"
    );
    cache.apply(&event(EventKind::ChannelUpdate, &channel(TEXT, 0)));
    cache.submit(fill_thread()).unwrap();
    cache.run_commands(0);
    assert!(guild.thread(ChannelId::new(53).unwrap()).is_some());
}

#[test]
fn a_full_mailbox_refuses_commands() {
    let cache = bot_cache();
    for _ in 0..MAILBOX_CAPACITY {
        cache.submit(fill(guild_channel(&channel(60, 0)))).unwrap();
    }
    let refused = cache.submit(fill(guild_channel(&channel(61, 0))));
    assert!(matches!(refused, Err(SubmitError::MailboxFull(_))));
    assert!(refused.unwrap_err().to_string().contains("try later"));
    assert_eq!(cache.run_commands(0), COMMANDS_PER_RUN, "time-boxed");
}

fn user_json(id: u64) -> String {
    format!(
        r#"{{"id":"{id}","username":"u{id}","discriminator":"0","global_name":null,"avatar":null}}"#
    )
}

fn member_add(guild: u64, user: u64, nick: &str) -> DispatchEvent {
    event(
        EventKind::GuildMemberAdd,
        &format!(
            r#"{{"guild_id":"{guild}","roles":[],"user":{},"nick":{nick},"avatar":null,"premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,"deaf":false,"mute":false,"flags":0}}"#,
            user_json(user)
        ),
    )
}

fn member_remove(guild: u64, user: u64) -> DispatchEvent {
    event(
        EventKind::GuildMemberRemove,
        &format!(r#"{{"guild_id":"{guild}","user":{}}}"#, user_json(user)),
    )
}

#[test]
fn users_are_shared_by_guilds_and_leave_with_their_last_membership() {
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    let other = 99u64 << 22;
    for id in [GUILD, other] {
        cache.apply(&event(
            EventKind::GuildCreate,
            &format!(r#"{{"id":"{id}","unavailable":true}}"#),
        ));
        cache.apply(&member_add(id, 5, "null"));
    }
    let five = UserId::new(5).unwrap();
    assert_eq!(cache.user_count(), 1, "one user for two memberships");
    assert_eq!(&*cache.user(five).unwrap().username, "u5");
    let member = cache.guild(guild_id()).unwrap().member(five).unwrap();
    assert_eq!(member.user().id, five);
    let shortcut = cache.member(guild_id(), five).unwrap();
    assert!(Arc::ptr_eq(&shortcut, &member), "the same cached member");
    let unknown_guild = GuildId::new(12345).unwrap();
    assert!(cache.member(unknown_guild, five).is_none());

    cache.apply(&member_remove(GUILD, 5));
    assert!(cache.member(guild_id(), five).is_none(), "removed");
    assert!(cache.member(GuildId::new(other).unwrap(), five).is_some());
    assert!(
        cache.user(five).is_some(),
        "still a member of the other guild"
    );
    // Leaving the other guild releases its members.
    cache.apply(&event(
        EventKind::GuildDelete,
        &format!(r#"{{"id":"{other}"}}"#),
    ));
    assert!(cache.user(five).is_none());
    assert_eq!(cache.user_count(), 0);
}

#[test]
fn the_member_policy_decides_what_is_kept() {
    let policy = MemberPolicy::own().or(MemberPolicy::filter(|member| member.nick.is_some()));
    assert_eq!(format!("{policy:?}"), "MemberPolicy((own or filter))");
    let cache = Cache::with_policy(CachePolicy::default().members(policy));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    let guild = cache.guild(guild_id()).unwrap();
    cache.apply(&member_add(GUILD, 5, r#""nick""#));
    cache.apply(&member_add(GUILD, 6, "null"));
    assert!(guild.member(UserId::new(5).unwrap()).is_some());
    assert!(guild.member(UserId::new(6).unwrap()).is_none());
    assert!(
        cache.user(UserId::new(6).unwrap()).is_none(),
        "rejected users are not kept"
    );

    // An update that no longer matches removes the member.
    let update = format!(
        r#"{{"guild_id":"{GUILD}","roles":[],"user":{},"nick":null,"avatar":null,"premium_since":null,"pending":false,"deaf":false,"mute":false,"flags":0}}"#,
        user_json(5)
    );
    cache.apply(&event(EventKind::GuildMemberUpdate, &update));
    assert!(guild.member(UserId::new(5).unwrap()).is_none());
    assert_eq!(cache.user_count(), 0);

    // A chunk goes through the same policy.
    let chunk = format!(
        r#"{{"guild_id":"{GUILD}","chunk_index":0,"chunk_count":1,"members":[{},{}]}}"#,
        member_json(7, r#""n""#),
        member_json(8, "null")
    );
    cache.apply(&event(EventKind::GuildMembersChunk, &chunk));
    assert!(guild.member(UserId::new(7).unwrap()).is_some());
    assert!(guild.member(UserId::new(8).unwrap()).is_none());
}

fn member_json(user: u64, nick: &str) -> String {
    format!(
        r#"{{"roles":[],"user":{},"nick":{nick},"avatar":null,"premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,"deaf":false,"mute":false,"flags":0}}"#,
        user_json(user)
    )
}

#[test]
fn concurrent_acquires_and_releases_leave_no_entry_behind() {
    let users = user::Users::default();
    let DispatchEvent::GuildMemberRemove(removed) = member_remove(GUILD, 5) else {
        unreachable!()
    };
    let user = removed.user.clone();
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..2_000 {
                    let entry = user::acquire(&users, &user, None);
                    user::release(&users, &entry);
                }
            });
        }
    });
    assert_eq!(users.len(), 0);
    let kept = user::acquire(&users, &user, None);
    assert_eq!(users.len(), 1);
    user::release(&users, &kept);
    assert_eq!(users.len(), 0);
}

#[test]
fn a_replaced_membership_hands_its_reference_on() {
    let users = user::Users::default();
    let DispatchEvent::GuildMemberRemove(removed) = member_remove(GUILD, 5) else {
        unreachable!()
    };
    let user = removed.user.clone();
    let old = user::acquire(&users, &user, None);
    let mut renamed = user.clone();
    renamed.username = "renamed".into();
    let new = user::acquire(&users, &renamed, Some(&old));
    assert!(Arc::ptr_eq(&old, &new));
    assert_eq!(old.user().username, "renamed", "every membership sees it");
    user::release(&users, &old);
    assert_eq!(users.len(), 1);
    user::release(&users, &new);
    assert_eq!(users.len(), 0);

    // The entry of a membership that something else removed meanwhile is
    // not brought back: the user gets a new one.
    let again = user::acquire(&users, &user, Some(&old));
    assert!(!Arc::ptr_eq(&old, &again));
    assert_eq!(users.len(), 1);
    user::release(&users, &again);
    assert_eq!(users.len(), 0);
}

#[test]
fn a_guild_update_without_stickers_keeps_the_cached_ones() {
    let cache = cache();
    let guild = cache.guild(guild_id()).unwrap();
    let sticker = format!(
        r#"{{"id":"21","name":"s21","tags":"x","type":2,"format_type":1,"description":null,"available":true,"guild_id":"{GUILD}"}}"#
    );
    cache.apply(&event(
        EventKind::GuildStickersUpdate,
        &format!(r#"{{"guild_id":"{GUILD}","stickers":[{sticker}]}}"#),
    ));
    assert_eq!(guild.structure().stickers().count(), 1);

    // `stickers` is optional in a guild object.
    let update =
        FIXTURE
            .replacen("Discord Testers", "Renamed", 1)
            .replacen("\n  \"stickers\": [],", "", 1);
    assert!(
        !update.contains("\"stickers\""),
        "the fixture's stickers line moved"
    );
    cache.apply(&event(EventKind::GuildUpdate, &update));
    let structure = guild.structure();
    assert_eq!(structure.name(), "Renamed");
    assert_eq!(structure.stickers().count(), 1, "kept");

    // A list that is sent replaces them.
    cache.apply(&event(EventKind::GuildUpdate, FIXTURE));
    assert_eq!(guild.structure().stickers().count(), 0);
}

#[test]
fn emojis_stickers_and_metadata_follow_their_events() {
    let cache = cache();
    let guild = cache.guild(guild_id()).unwrap();
    let emoji = r#"{"id":"30","name":"wave","roles":[],"require_colons":true,"managed":false,"animated":false,"available":true}"#;
    cache.apply(&event(
        EventKind::GuildEmojisUpdate,
        &format!(r#"{{"guild_id":"{GUILD}","emojis":[{emoji}]}}"#),
    ));
    let structure = guild.structure();
    let wave = structure
        .emoji(rda_model::id::EmojiId::new(30).unwrap())
        .unwrap();
    assert_eq!(&*wave.name, "wave");
    assert_eq!(structure.emojis().count(), 1);
    cache.apply(&event(
        EventKind::GuildStickersUpdate,
        &format!(r#"{{"guild_id":"{GUILD}","stickers":[]}}"#),
    ));
    assert_eq!(guild.structure().stickers().count(), 0);

    // GUILD_UPDATE replaces the metadata and the full lists it carries.
    let update = FIXTURE.replacen("Discord Testers", "Renamed", 1);
    cache.apply(&event(EventKind::GuildUpdate, &update));
    let structure = guild.structure();
    assert_eq!(structure.name(), "Renamed");
    assert_eq!(structure.emojis().count(), 0, "the fixture has no emojis");
    assert_eq!(
        structure.channels().count(),
        2,
        "channels are not in GUILD_UPDATE"
    );
}

fn voice_update(user: u64, channel: Option<u64>, with_member: bool) -> DispatchEvent {
    let channel = channel.map_or_else(|| "null".to_owned(), |id| format!(r#""{id}""#));
    let member = if with_member {
        format!(r#","member":{}"#, member_json(user, "null"))
    } else {
        String::new()
    };
    event(
        EventKind::VoiceStateUpdate,
        &format!(
            r#"{{"guild_id":"{GUILD}","channel_id":{channel},"user_id":"{user}","session_id":"s","deaf":false,"mute":false,"self_deaf":false,"self_mute":false,"self_video":false,"suppress":false{member}}}"#
        ),
    )
}

#[test]
fn the_voice_policy_keeps_members_while_they_are_in_voice() {
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::voice()));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    let guild = cache.guild(guild_id()).unwrap();
    let five = UserId::new(5).unwrap();
    assert_eq!(guild.voice_channel_of(five), None);
    cache.apply(&voice_update(5, Some(VOICE), true));
    assert!(guild.member(five).is_some());
    assert_eq!(guild.voice_channel_of(five), ChannelId::new(VOICE));
    assert_eq!(
        guild.voice_state(five).unwrap().channel_id.unwrap().get(),
        VOICE
    );
    assert_eq!(
        guild
            .voice_channel_states(ChannelId::new(VOICE).unwrap())
            .len(),
        1
    );
    let here = guild.voice_members(ChannelId::new(VOICE).unwrap());
    assert_eq!(
        here.iter().map(|member| member.user_id).collect::<Vec<_>>(),
        [five]
    );
    assert!(guild.voice_members(ChannelId::new(1).unwrap()).is_empty());
    // Leaving voice (Discord sends no member then) drops both.
    cache.apply(&voice_update(5, None, false));
    assert!(guild.voice_state(five).is_none());
    assert!(guild.member(five).is_none());
    assert_eq!(cache.user_count(), 0);
}

#[test]
fn every_member_policy_but_none_keeps_the_bot_itself() {
    let kept = |policy: MemberPolicy| {
        let cache = Cache::with_policy(CachePolicy::default().members(policy));
        cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
        let json = FIXTURE.replace(r#""owner_id": "80351110224678912""#, r#""owner_id": "1""#);
        cache.apply(&event(EventKind::GuildCreate, &json));
        // The bot joins and leaves voice: its member stays.
        cache.apply(&voice_update(BOT, Some(VOICE), true));
        cache.apply(&voice_update(BOT, None, false));
        cache.sweep(Sweeper::Members, far_future());
        let guild = cache.guild(guild_id()).unwrap();
        guild.member(UserId::new(BOT).unwrap()).is_some()
    };
    assert!(kept(MemberPolicy::voice()));
    assert!(kept(MemberPolicy::owner()));
    assert!(kept(MemberPolicy::voice().or(MemberPolicy::owner())));
    assert!(kept(MemberPolicy::filter(|_| false)));
    assert!(!kept(MemberPolicy::none()));
}

#[test]
fn a_guest_in_voice_is_cached_without_a_join_time() {
    // discord: discord-api-docs developers/resources/guild.mdx, "Guild
    // Member Structure": a member invited as a guest has a null
    // `joined_at` in VOICE_STATE_UPDATE.
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::voice()));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    let guest = member_json(5, "null")
        .replace(
            r#""joined_at":"2026-01-02T03:04:05.678+00:00""#,
            r#""joined_at":null"#,
        )
        .replace(r#""flags":0"#, r#""flags":16"#);
    cache.apply(&event(
        EventKind::VoiceStateUpdate,
        &format!(
            r#"{{"guild_id":"{GUILD}","channel_id":"{VOICE}","user_id":"5","session_id":"s","deaf":false,"mute":false,"self_deaf":false,"self_mute":false,"self_video":false,"suppress":false,"member":{guest}}}"#
        ),
    ));
    let guild = cache.guild(guild_id()).unwrap();
    let member = guild.member(UserId::new(5).unwrap()).unwrap();
    assert_eq!(member.joined_at, None);
    assert_eq!(member.flags, MemberFlags::IS_GUEST);
}

#[test]
fn only_the_bots_voice_state_is_kept_by_default() {
    let cache = bot_cache();
    let guild = cache.guild(guild_id()).unwrap();
    cache.apply(&voice_update(5, Some(VOICE), false));
    cache.apply(&voice_update(BOT, Some(VOICE), false));
    assert!(guild.voice_state(UserId::new(5).unwrap()).is_none());
    assert!(guild.voice_state(UserId::new(BOT).unwrap()).is_some());
    assert!(bot_permissions(&cache, VOICE).known().is_some());
}

#[test]
fn stage_instances_and_scheduled_events_follow_their_events() {
    let cache = cache();
    let guild = cache.guild(guild_id()).unwrap();
    let stage = format!(
        r#"{{"id":"40","guild_id":"{GUILD}","channel_id":"{VOICE}","topic":"t","privacy_level":2,"discoverable_disabled":false,"guild_scheduled_event_id":null}}"#
    );
    cache.apply(&event(EventKind::StageInstanceCreate, &stage));
    let id = rda_model::id::StageInstanceId::new(40).unwrap();
    assert_eq!(&*guild.structure().stage_instance(id).unwrap().topic, "t");
    cache.apply(&event(EventKind::StageInstanceDelete, &stage));
    assert_eq!(guild.structure().stage_instances().count(), 0);

    let scheduled = |name: &str| {
        format!(
            r#"{{"id":"41","guild_id":"{GUILD}","channel_id":null,"creator_id":null,"name":"{name}","description":null,"scheduled_start_time":"2026-01-02T03:04:05.678+00:00","scheduled_end_time":"2026-01-02T05:04:05.678+00:00","privacy_level":2,"status":1,"entity_type":3,"entity_id":null,"entity_metadata":{{"location":"park"}},"guild_scheduled_event_exceptions":[]}}"#
        )
    };
    let id = rda_model::id::ScheduledEventId::new(41).unwrap();
    cache.apply(&event(
        EventKind::GuildScheduledEventCreate,
        &scheduled("a"),
    ));
    cache.apply(&event(
        EventKind::GuildScheduledEventUpdate,
        &scheduled("b"),
    ));
    let structure = guild.structure();
    let Some(AnyScheduledEvent::External(external)) = structure.scheduled_event(id).map(|e| &**e)
    else {
        panic!("expected the external event");
    };
    assert_eq!(&*external.name, "b");
    cache.apply(&event(
        EventKind::GuildScheduledEventDelete,
        &scheduled("b"),
    ));
    assert_eq!(guild.structure().scheduled_events().count(), 0);
}

fn far_future() -> Wall {
    Wall::from_unix_millis(4_102_444_800_000) // 2100-01-01
}

#[test]
fn stats_count_each_resource() {
    let cache = bot_cache();
    let stats = cache.stats();
    assert_eq!(
        (
            stats.guilds,
            stats.channels,
            stats.threads,
            stats.members,
            stats.users
        ),
        (1, 2, 1, 1, 1)
    );
    assert_eq!(stats.roles, 1);
}

#[test]
fn sweeps_remove_only_what_still_qualifies_when_the_writer_runs() {
    let cache = bot_cache();
    let guild = cache.guild(guild_id()).unwrap();
    let archived = thread_json(54, 11, false).replace(
        r#""archived":false"#,
        r#""archived":true,"archive_timestamp":"2026-01-02T03:04:05.678+00:00""#,
    );
    cache.apply(&event(EventKind::ThreadUpdate, &archived));
    cache.apply(&event(
        EventKind::ThreadUpdate,
        &archived.replace("\"54\"", "\"55\""),
    ));
    let sweeper = Sweeper::ArchivedThreads {
        older_than: std::time::Duration::from_secs(3600),
    };
    assert_eq!(
        cache.sweep(sweeper, Wall::from_unix_millis(0)),
        0,
        "not old enough"
    );
    assert_eq!(cache.sweep(sweeper, far_future()), 2);
    // Removals are counted when the writer runs, not when queued.
    assert_eq!(cache.evictions(CacheResource::Threads), 0);
    // Unarchived after the sweep was queued: the writer keeps it.
    cache.apply(&event(EventKind::ThreadUpdate, &thread_json(55, 11, false)));
    cache.run_commands(0);
    assert!(guild.thread(ChannelId::new(54).unwrap()).is_none());
    assert!(guild.thread(ChannelId::new(55).unwrap()).is_some());
    assert_eq!(
        cache.evictions(CacheResource::Threads),
        1,
        "only the one removed"
    );

    // A voice state whose channel was deleted.
    cache.apply(&voice_update(BOT, Some(VOICE), false));
    cache.apply(&event(EventKind::ChannelDelete, &channel(VOICE, 0)));
    assert_eq!(cache.sweep(Sweeper::OrphanVoiceStates, far_future()), 1);
    cache.run_commands(0);
    assert!(guild.voice_state(UserId::new(BOT).unwrap()).is_none());
    assert_eq!(cache.evictions(CacheResource::VoiceStates), 1);
    assert_eq!(cache.evictions(CacheResource::Members), 0);
    assert_eq!(Sweeper::defaults().len(), 7);
}

#[test]
fn the_member_sweeper_applies_policy_changes_events_cannot() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let wanted = Arc::new(AtomicBool::new(true));
    let filter = Arc::clone(&wanted);
    let policy = MemberPolicy::filter(move |_| filter.load(Ordering::Relaxed));
    let cache = Cache::with_policy(CachePolicy::default().members(policy));
    // The bot is someone else, whose member the policy would always keep.
    cache.apply(&event(EventKind::Ready, &ready_json(7)));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    let guild = cache.guild(guild_id()).unwrap();
    let owner = UserId::new(BOT).unwrap();
    assert!(guild.member(owner).is_some(), "the fixture's member");
    // The filter's answer changes; no event says so.
    wanted.store(false, Ordering::Relaxed);
    assert_eq!(cache.sweep(Sweeper::Members, far_future()), 1);
    cache.run_commands(0);
    assert!(guild.member(owner).is_none());
    assert_eq!(cache.user_count(), 0);
}

#[test]
fn a_refresh_restores_a_suspect_guild_but_never_overwrites_a_ready_one() {
    use rda_model::json::FromJson;

    let cache = bot_cache();
    let guild = cache.guild(guild_id()).unwrap();
    cache.apply(&event(EventKind::ChannelUpdate, &channel(VOICE, 1 << 17)));
    let refresh = || {
        let renamed = FIXTURE.replacen("Discord Testers", "Fresh", 1);
        let DispatchEvent::GuildUpdate(fresh) = event(EventKind::GuildUpdate, &renamed) else {
            unreachable!()
        };
        let DispatchEvent::ChannelCreate(text) = event(EventKind::ChannelCreate, &channel(TEXT, 0))
        else {
            unreachable!()
        };
        let threads = rda_model::channel::Threads::from_json(
            &mut format!(
                r#"{{"threads":[{}],"members":[{{"id":"56","user_id":"{BOT}","join_timestamp":"2026-01-02T03:04:05.678+00:00","flags":0}}],"has_more":false}}"#,
                thread_json(56, 12, false)
            )
            .into_bytes(),
        )
        .unwrap();
        CacheCommand::Refresh(Box::new(
            GuildRefresh::new(*fresh, vec![*text], threads, None)
                .with_base_version(guild.version()),
        ))
    };

    cache.submit(refresh()).unwrap();
    cache.run_commands(0);
    assert_eq!(
        guild.structure().name(),
        "Discord Testers",
        "a ready guild is left alone"
    );

    cache.mark_suspect(guild_id());
    cache.submit(refresh()).unwrap();
    cache.run_commands(0);
    let structure = guild.structure();
    assert_eq!(guild.state(), GuildCacheState::Partial);
    assert_eq!(structure.name(), "Fresh");
    let voice = structure.channel(ChannelId::new(VOICE).unwrap()).unwrap();
    assert!(voice.visible().is_none(), "the hidden channel is kept");
    assert!(guild.joined_thread(ChannelId::new(56).unwrap()));
    assert!(
        guild.thread(ChannelId::new(THREAD).unwrap()).is_none(),
        "threads replaced"
    );
    assert!(
        cache.current_member(guild_id()).is_some(),
        "kept without a fetched member"
    );
}

#[test]
fn a_command_that_panics_is_given_up_and_the_next_ones_run() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let broken = Arc::new(AtomicBool::new(false));
    let policy = CachePolicy::default().sweep_emojis({
        let broken = Arc::clone(&broken);
        move |emoji| {
            assert!(!broken.swap(false, Ordering::Relaxed), "the bot's filter");
            !emoji.is_available()
        }
    });
    let cache = Cache::with_policy(policy);
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    cache.apply(&event(
        EventKind::GuildEmojisUpdate,
        &format!(
            r#"{{"guild_id":"{GUILD}","emojis":[{{"id":"12","name":"gone","roles":[],"require_colons":true,"managed":false,"animated":false,"available":false}}]}}"#
        ),
    ));
    let guild = cache.guild(guild_id()).unwrap();
    let state = guild.state();
    assert_eq!(cache.sweep(Sweeper::Emojis, Wall::from_unix_millis(0)), 1);
    assert_eq!(cache.sweep(Sweeper::Emojis, Wall::from_unix_millis(0)), 1);
    broken.store(true, Ordering::Relaxed);
    let mut outcomes = Vec::new();
    assert_eq!(cache.run_commands_with(0, |done| outcomes.push(done)), 2);
    assert!(
        matches!(outcomes[..], [CommandOutcome::Panicked { guild_id: id }] if id == guild_id()),
        "{outcomes:?}"
    );
    assert_eq!(guild.state(), state);
    assert!(
        guild.structure().emojis.is_empty(),
        "the second sweep removed it"
    );
}

/// A REST copy of the fixture guild with `channels`, as fetched while the
/// cache's guild had version `base`.
fn fixture_refresh(channels: &[u64], base: Option<u64>) -> CacheCommand {
    let DispatchEvent::GuildUpdate(fresh) = event(EventKind::GuildUpdate, FIXTURE) else {
        unreachable!()
    };
    let channels = channels
        .iter()
        .map(|id| {
            let DispatchEvent::ChannelCreate(channel) =
                event(EventKind::ChannelCreate, &channel(*id, 0))
            else {
                unreachable!()
            };
            *channel
        })
        .collect();
    let threads = <rda_model::channel::Threads as rda_model::json::FromJson>::from_json(
        &mut br#"{"threads":[],"members":[],"has_more":false}"#.to_vec(),
    )
    .unwrap();
    let refresh = GuildRefresh::new(*fresh, channels, threads, None);
    CacheCommand::Refresh(Box::new(match base {
        Some(base) => refresh.with_base_version(base),
        None => refresh,
    }))
}

#[test]
fn a_current_refresh_restores_the_bots_own_voice_state() {
    use rda_model::json::FromJson;

    let state_json = |channel: &str| {
        format!(
            r#"{{"guild_id":"{GUILD}","channel_id":{channel},"user_id":"{BOT}","session_id":"s","deaf":false,"mute":false,"self_deaf":false,"self_mute":false,"self_video":false,"suppress":false,"request_to_speak_timestamp":null}}"#
        )
    };
    let in_voice = || {
        rda_model::voice::VoiceState::from_json(
            &mut state_json(&format!(r#""{VOICE}""#)).into_bytes(),
        )
        .unwrap()
    };
    let bot = UserId::new(BOT).unwrap();
    let cache = bot_cache();
    let guild = cache.guild(guild_id()).unwrap();
    let refresh = |state: Option<rda_model::voice::VoiceState>, base: u64| {
        let CacheCommand::Refresh(refresh) = fixture_refresh(&[TEXT], Some(base)) else {
            unreachable!()
        };
        CacheCommand::Refresh(Box::new(refresh.with_current_voice_state(state)))
    };

    // In voice per events; REST says it is no longer: the state goes.
    cache.apply(&event(
        EventKind::VoiceStateUpdate,
        &state_json(&format!(r#""{VOICE}""#)),
    ));
    assert!(guild.voice_state(bot).is_some());
    cache.mark_suspect(guild_id());
    cache.submit(refresh(None, guild.version())).unwrap();
    cache.run_commands(0);
    assert_eq!(guild.state(), GuildCacheState::Partial);
    assert!(guild.voice_state(bot).is_none());

    // A current copy that has the bot in voice restores its state.
    cache.mark_suspect(guild_id());
    cache
        .submit(refresh(Some(in_voice()), guild.version()))
        .unwrap();
    cache.run_commands(0);
    let restored = guild.voice_state(bot).expect("restored");
    assert_eq!(restored.channel_id, ChannelId::new(VOICE));

    // The bot left voice while the requests were in flight: that event is
    // newer than the fetched state, which is ignored.
    cache.mark_suspect(guild_id());
    let base = guild.version();
    cache.apply(&event(EventKind::VoiceStateUpdate, &state_json("null")));
    assert_ne!(
        guild.version(),
        base,
        "the bot's voice state moves the version"
    );
    cache.submit(refresh(Some(in_voice()), base)).unwrap();
    cache.run_commands(0);
    assert!(guild.voice_state(bot).is_none());
}

#[test]
fn only_a_refresh_that_makes_the_guild_partial_is_reported() {
    let cache = bot_cache();
    let guild = cache.guild(guild_id()).unwrap();
    let mut outcomes = Vec::new();
    // A ready guild is left alone.
    cache
        .submit(fixture_refresh(&[TEXT], Some(guild.version())))
        .unwrap();
    cache.run_commands_with(0, |done| outcomes.push(done));
    // A refresh that only fills gaps leaves the guild suspect.
    cache.mark_suspect(guild_id());
    cache.submit(fixture_refresh(&[TEXT], None)).unwrap();
    cache.run_commands_with(0, |done| outcomes.push(done));
    assert!(outcomes.is_empty(), "{outcomes:?}");

    cache
        .submit(fixture_refresh(&[TEXT], Some(guild.version())))
        .unwrap();
    cache.run_commands_with(0, |done| outcomes.push(done));
    assert_eq!(guild.state(), GuildCacheState::Partial);
    let [CommandOutcome::GuildRefilled { guild_id: refilled }] = &outcomes[..] else {
        panic!("one refill expected: {outcomes:?}");
    };
    assert_eq!(*refilled, guild_id());
}

#[test]
fn a_refilled_guild_is_partial_answers_permissions_and_a_guild_create_completes_it() {
    use rda_model::permissions::Preflight;
    use rda_model::permissions::preflight::ChannelAction;

    let cache = bot_cache();
    let guild = cache.guild(guild_id()).unwrap();
    cache.mark_for_refetch(guild_id());
    assert_eq!(guild.state(), GuildCacheState::Suspect);
    assert_eq!(
        bot_permissions(&cache, TEXT),
        ChannelPermissions::Unknown(UnknownReason::GuildNotReady)
    );

    // The REST copy keeps the owner and the @everyone role that lets the
    // bot write.
    let json = FIXTURE
        .replace(r#""owner_id": "80351110224678912""#, r#""owner_id": "1""#)
        .replacen(
            "\n  \"roles\": [],",
            &format!("\n  \"roles\": [{}],", role(GUILD, 3072 | (1 << 38))),
            1,
        );
    let DispatchEvent::GuildUpdate(fresh) = event(EventKind::GuildUpdate, &json) else {
        unreachable!()
    };
    let DispatchEvent::ChannelCreate(text) = event(EventKind::ChannelCreate, &channel(TEXT, 0))
    else {
        unreachable!()
    };
    let threads = <rda_model::channel::Threads as rda_model::json::FromJson>::from_json(
        &mut br#"{"threads":[],"members":[],"has_more":false}"#.to_vec(),
    )
    .unwrap();
    let refresh =
        GuildRefresh::new(*fresh, vec![*text], threads, None).with_base_version(guild.version());
    cache
        .submit(CacheCommand::Refresh(Box::new(refresh)))
        .unwrap();
    let mut outcomes = Vec::new();
    cache.run_commands_with(0, |done| outcomes.push(done));
    assert_eq!(guild.state(), GuildCacheState::Partial);
    assert!(guild.state().has_structure());
    assert_eq!(outcomes.len(), 1, "{outcomes:?}");
    assert_eq!(
        cache.guilds_in_state(GuildCacheState::Partial),
        [guild_id()]
    );

    // Roles, channels and the bot's member are there: permissions and
    // preflight checks answer as for a ready guild.
    let everyone = Permissions::VIEW_CHANNEL
        | Permissions::SEND_MESSAGES
        | Permissions::SEND_MESSAGES_IN_THREADS;
    assert_eq!(bot_permissions(&cache, TEXT).known(), Some(everyone));
    let member = MemberView::new(UserId::new(5).unwrap(), &[]);
    assert_eq!(
        cache
            .permissions_in(
                guild_id(),
                &member,
                ChannelId::new(TEXT).unwrap(),
                Wall::from_unix_millis(0)
            )
            .known(),
        Some(everyone)
    );
    assert_eq!(
        cache.preflight_channel(
            None,
            ChannelId::new(TEXT).unwrap(),
            ChannelAction::SendMessage,
            Wall::from_unix_millis(0)
        ),
        Preflight::Allowed
    );

    // Events keep a partial guild current; a REST copy is never newer.
    cache.apply(&event(EventKind::ChannelCreate, &channel(500, 0)));
    assert!(
        guild
            .structure()
            .channel(ChannelId::new(500).unwrap())
            .is_some()
    );
    cache
        .submit(fixture_refresh(&[TEXT], Some(guild.version())))
        .unwrap();
    outcomes.clear();
    cache.run_commands_with(0, |done| outcomes.push(done));
    assert!(outcomes.is_empty(), "{outcomes:?}");
    assert!(
        guild
            .structure()
            .channel(ChannelId::new(500).unwrap())
            .is_some(),
        "a partial guild is not refreshed again"
    );

    // A GUILD_CREATE that arrives whole makes it ready.
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    assert_eq!(guild.state(), GuildCacheState::Ready);
    assert!(cache.guilds_in_state(GuildCacheState::Partial).is_empty());
}

#[test]
fn a_refresh_never_undoes_events_applied_after_its_fetch_began() {
    let cache = bot_cache();
    let guild = cache.guild(guild_id()).unwrap();
    cache.mark_suspect(guild_id());
    let base = guild.version();

    // While the REST requests are in flight: a channel is deleted, and a
    // channel and a role are created.
    cache.apply(&event(EventKind::ChannelDelete, &channel(TEXT, 0)));
    cache.apply(&event(EventKind::ChannelCreate, &channel(500, 0)));
    cache.apply(&event(
        EventKind::GuildRoleCreate,
        &format!(r#"{{"guild_id":"{GUILD}","role":{}}}"#, role(600, 0)),
    ));
    assert_ne!(guild.version(), base, "the events moved the version");

    // The responses predate all three.
    cache
        .submit(fixture_refresh(&[TEXT, VOICE], Some(base)))
        .unwrap();
    cache.run_commands(0);
    let structure = guild.structure();
    assert!(
        structure.channel(ChannelId::new(TEXT).unwrap()).is_none(),
        "the deleted channel does not come back"
    );
    assert!(
        structure.channel(ChannelId::new(500).unwrap()).is_some(),
        "the new channel stays"
    );
    assert!(
        structure.role(RoleId::new(600).unwrap()).is_some(),
        "the new role stays"
    );
    assert_eq!(
        guild.state(),
        GuildCacheState::Suspect,
        "a partial refresh does not make the guild ready"
    );

    // Without a base version the same holds.
    cache.submit(fixture_refresh(&[TEXT, VOICE], None)).unwrap();
    cache.run_commands(0);
    assert!(
        guild
            .structure()
            .channel(ChannelId::new(TEXT).unwrap())
            .is_none()
    );
    assert_eq!(guild.state(), GuildCacheState::Suspect);

    // A fetch that began after the events replaces the data, except what
    // was deleted recently.
    cache
        .submit(fixture_refresh(&[TEXT, VOICE], Some(guild.version())))
        .unwrap();
    cache.run_commands(0);
    let structure = guild.structure();
    assert_eq!(guild.state(), GuildCacheState::Partial);
    assert!(structure.channel(ChannelId::new(TEXT).unwrap()).is_none());
    assert!(structure.channel(ChannelId::new(VOICE).unwrap()).is_some());
    assert!(
        structure.channel(ChannelId::new(500).unwrap()).is_none(),
        "replaced by the newer REST copy"
    );
}

#[test]
fn only_structure_events_move_a_guild_version() {
    let cache = bot_cache();
    let guild = cache.guild(guild_id()).unwrap();
    let before = guild.version();
    cache.apply(&event(
        EventKind::TypingStart,
        &format!(r#"{{"channel_id":"{TEXT}","guild_id":"{GUILD}","user_id":"5","timestamp":1}}"#),
    ));
    assert_eq!(guild.version(), before);
    cache.apply(&event(EventKind::ChannelUpdate, &channel(TEXT, 0)));
    assert!(guild.version() > before);
}

/// A cache after READY with the fixture guild and member 5 cached.
fn cache_with_member() -> Cache {
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    cache.apply(&member_add(GUILD, 5, "null"));
    assert!(cache.user(UserId::new(5).unwrap()).is_some());
    cache
}

fn remove_guild(base_version: u64) -> CacheCommand {
    CacheCommand::RemoveGuild {
        guild_id: guild_id(),
        base_version,
    }
}

#[test]
fn removing_a_gone_guild_drops_it_like_leaving_does() {
    let cache = cache_with_member();
    let base = cache.guild(guild_id()).unwrap().version();
    cache.submit(remove_guild(base)).unwrap();
    assert!(cache.guild(guild_id()).is_some(), "only the writer removes");
    assert_eq!(cache.run_commands(0), 1);
    assert!(cache.guild(guild_id()).is_none());
    assert!(
        cache.user(UserId::new(5).unwrap()).is_none(),
        "its members released their users"
    );
    assert_eq!(cache.user_count(), 0);
    // Removing it again changes nothing.
    cache.submit(remove_guild(base)).unwrap();
    assert_eq!(cache.run_commands(0), 1);
    assert_eq!(cache.guild_count(), 0);
}

#[test]
fn a_removal_is_reported_with_the_guild_and_a_skipped_one_is_not() {
    let cache = cache_with_member();
    let base = cache.guild(guild_id()).unwrap().version();
    cache.apply(&event(EventKind::ChannelUpdate, &channel(TEXT, 0)));
    cache.submit(remove_guild(base)).unwrap();
    let mut outcomes = Vec::new();
    assert_eq!(cache.run_commands_with(0, |done| outcomes.push(done)), 1);
    assert!(outcomes.is_empty(), "a skipped removal reports nothing");

    let base = cache.guild(guild_id()).unwrap().version();
    cache.submit(remove_guild(base)).unwrap();
    assert_eq!(cache.run_commands_with(0, |done| outcomes.push(done)), 1);
    let [
        CommandOutcome::GuildRemoved {
            guild_id: removed,
            last_known,
        },
    ] = &outcomes[..]
    else {
        panic!("one removal expected: {outcomes:?}");
    };
    assert_eq!(*removed, guild_id());
    assert_eq!(
        last_known.as_ref().map(|guild| guild.name.as_str()),
        Some("Discord Testers")
    );
}

#[test]
fn a_guild_changed_or_added_back_since_the_request_is_not_removed() {
    let cache = cache_with_member();
    let base = cache.guild(guild_id()).unwrap().version();
    // An event changed the guild after the request was sent.
    cache.apply(&event(EventKind::ChannelUpdate, &channel(TEXT, 0)));
    cache.submit(remove_guild(base)).unwrap();
    cache.run_commands(0);
    assert!(
        cache.guild(guild_id()).is_some(),
        "a moved version keeps it"
    );

    // The bot left and was added back: a new entry, with a new version.
    let base = cache.guild(guild_id()).unwrap().version();
    cache.apply(&event(
        EventKind::GuildDelete,
        &format!(r#"{{"id":"{GUILD}"}}"#),
    ));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    let added_back = cache.guild(guild_id()).unwrap();
    assert_ne!(added_back.version(), base);
    cache.submit(remove_guild(base)).unwrap();
    cache.run_commands(0);
    assert_eq!(
        cache.guild(guild_id()).unwrap().state(),
        GuildCacheState::Ready
    );
}

#[test]
fn new_guild_entries_never_share_a_version() {
    let cache = Cache::new();
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    let first = cache.guild(guild_id()).unwrap().version();
    cache.apply(&event(
        EventKind::GuildDelete,
        &format!(r#"{{"id":"{GUILD}"}}"#),
    ));
    cache.mark_for_refetch(guild_id());
    let placeholder = cache.guild(guild_id()).unwrap().version();
    assert!(placeholder > first);
    cache.apply(&event(
        EventKind::GuildDelete,
        &format!(r#"{{"id":"{GUILD}"}}"#),
    ));
    cache.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    assert!(cache.guild(guild_id()).unwrap().version() > placeholder);
}

#[test]
fn old_values_are_the_cached_arcs_before_an_update() {
    let cache = cache();
    let renamed = channel(TEXT, 0).replace(r#""name":"c""#, r#""name":"renamed""#);
    let update = event(EventKind::ChannelUpdate, &renamed);
    let Some(OldValue::Channel(old)) = cache.old_value(&update, None) else {
        panic!("expected the old channel");
    };
    assert_eq!(&*old.name, "general");
    let cached = structure(&cache)
        .channel(ChannelId::new(TEXT).unwrap())
        .and_then(CachedChannel::visible)
        .cloned()
        .unwrap();
    assert!(Arc::ptr_eq(&old, &cached), "the cache's own Arc, no copy");
    cache.apply(&update);
    let Some(OldValue::Channel(old)) = cache.old_value(&update, None) else {
        panic!("expected the old channel");
    };
    assert_eq!(&*old.name, "renamed", "read before each apply");

    // A repeated event has no old value.
    let at = EventPosition::new;
    cache.apply_at(&update, at(1, 5));
    assert!(cache.old_value(&update, Some(at(1, 5))).is_none());
    assert!(cache.old_value(&update, Some(at(1, 6))).is_some());

    // Kinds the cache does not keep have none.
    let user_update = event(
        EventKind::UserUpdate,
        r#"{"id":"1","username":"bot","discriminator":"0","global_name":null,"avatar":null}"#,
    );
    assert!(cache.old_value(&user_update, None).is_none());
}

fn entitlement_json(id: u64, owner: &str, ends_at: &str, deleted: bool) -> String {
    format!(
        r#"{{"id":"{id}","sku_id":"9","application_id":"7",{owner},"type":8,"deleted":{deleted},"starts_at":"2026-01-01T00:00:00+00:00","ends_at":{ends_at}}}"#
    )
}

#[test]
fn entitlements_follow_their_events_and_expire() {
    let cache = Cache::new();
    let user = r#""user_id":"2""#;
    let guild = r#""guild_id":"3""#;
    let ends = r#""2026-02-01T00:00:00+00:00""#;
    cache.apply(&event(
        EventKind::EntitlementCreate,
        &entitlement_json(1, user, "null", false),
    ));
    cache.apply(&event(
        EventKind::EntitlementCreate,
        &entitlement_json(2, guild, ends, false),
    ));
    let first = EntitlementId::new(1).unwrap();
    assert_eq!(cache.entitlement_count(), 2);
    assert_eq!(cache.user_entitlements(UserId::new(2).unwrap()).len(), 1);
    assert_eq!(cache.guild_entitlements(GuildId::new(3).unwrap()).len(), 1);
    assert_eq!(cache.stats().entitlements, 2);

    // A subscription ends: the update sets `ends_at` on the first.
    cache.apply(&event(
        EventKind::EntitlementUpdate,
        &entitlement_json(1, user, ends, false),
    ));
    assert!(cache.entitlement(first).unwrap().ends_at.is_some());
    let before_end = Wall::from_unix_millis(1_769_000_000_000);
    assert_eq!(cache.sweep(Sweeper::ExpiredEntitlements, before_end), 0);
    assert_eq!(cache.sweep(Sweeper::ExpiredEntitlements, far_future()), 2);
    assert_eq!(cache.entitlement_count(), 0);
    assert_eq!(cache.evictions(CacheResource::Entitlements), 2);

    // Deleted ones go, by event or by flag.
    cache.apply(&event(
        EventKind::EntitlementCreate,
        &entitlement_json(3, user, "null", false),
    ));
    cache.apply(&event(
        EventKind::EntitlementUpdate,
        &entitlement_json(3, user, "null", true),
    ));
    assert_eq!(cache.entitlement_count(), 0);
    cache.apply(&event(
        EventKind::EntitlementCreate,
        &entitlement_json(4, user, "null", false),
    ));
    cache.apply(&event(
        EventKind::EntitlementDelete,
        &entitlement_json(4, user, "null", false),
    ));
    assert_eq!(cache.entitlement_count(), 0);

    let off = Cache::with_policy(CachePolicy::default().entitlements(false));
    off.apply(&event(
        EventKind::EntitlementCreate,
        &entitlement_json(5, user, "null", false),
    ));
    assert_eq!(off.entitlement_count(), 0);
}

fn sound_json(id: u64, name: &str) -> String {
    format!(
        r#"{{"name":"{name}","sound_id":"{id}","volume":1.0,"emoji_id":null,"emoji_name":null,"guild_id":"{GUILD}","available":true}}"#
    )
}

fn sound_cache(policy: CachePolicy) -> Cache {
    let cache = Cache::with_policy(policy);
    let json = FIXTURE.replacen(
        "\"soundboard_sounds\": []",
        &format!("\"soundboard_sounds\": [{}]", sound_json(1, "Glocke")),
        1,
    );
    assert_ne!(json, FIXTURE, "the fixture's soundboard line moved");
    cache.apply(&event(EventKind::GuildCreate, &json));
    cache
}

#[test]
fn emojis_and_the_like_can_be_left_out() {
    let emoji = r#"{"id":"30","name":"wave","roles":[],"require_colons":true,"managed":false,"animated":false,"available":true}"#;
    let sticker = format!(
        r#"{{"id":"21","name":"s21","tags":"x","type":2,"format_type":1,"description":null,"available":true,"guild_id":"{GUILD}"}}"#
    );
    let stage = format!(
        r#"{{"id":"40","guild_id":"{GUILD}","channel_id":"1","topic":"t","privacy_level":2,"discoverable_disabled":false,"guild_scheduled_event_id":null}}"#
    );
    let scheduled = format!(
        r#"{{"id":"41","guild_id":"{GUILD}","channel_id":null,"creator_id":null,"name":"a","description":null,"scheduled_start_time":"2026-01-02T03:04:05.678+00:00","scheduled_end_time":"2026-01-02T05:04:05.678+00:00","privacy_level":2,"status":1,"entity_type":3,"entity_id":null,"entity_metadata":{{"location":"park"}},"guild_scheduled_event_exceptions":[]}}"#
    );
    let full = [
        ("\"emojis\": []", format!("\"emojis\": [{emoji}]")),
        ("\"stickers\": []", format!("\"stickers\": [{sticker}]")),
        (
            "\"stage_instances\": []",
            format!("\"stage_instances\": [{stage}]"),
        ),
        (
            "\"guild_scheduled_events\": []",
            format!("\"guild_scheduled_events\": [{scheduled}]"),
        ),
    ]
    .iter()
    .fold(FIXTURE.to_owned(), |json, (empty, filled)| {
        let next = json.replacen(empty, filled, 1);
        assert_ne!(next, json, "the fixture's {empty} moved");
        next
    });
    let events = [
        (
            EventKind::GuildEmojisUpdate,
            format!(r#"{{"guild_id":"{GUILD}","emojis":[{emoji}]}}"#),
        ),
        (
            EventKind::GuildStickersUpdate,
            format!(r#"{{"guild_id":"{GUILD}","stickers":[{sticker}]}}"#),
        ),
        (EventKind::StageInstanceCreate, stage),
        (EventKind::GuildScheduledEventCreate, scheduled),
        (EventKind::GuildUpdate, full.clone()),
    ];
    let counts = |cache: &Cache| {
        let stats = cache.stats();
        [
            stats.emojis,
            stats.stickers,
            stats.stage_instances,
            stats.scheduled_events,
        ]
    };
    let resources = [
        CacheResource::Emojis,
        CacheResource::Stickers,
        CacheResource::StageInstances,
        CacheResource::ScheduledEvents,
    ];

    let everything = Cache::new();
    everything.apply(&event(EventKind::GuildCreate, &full));
    assert_eq!(counts(&everything), [1; 4], "kept by default");

    for (index, resource) in resources.into_iter().enumerate() {
        let policy = CachePolicy::default().resource(resource, false);
        let mut expected = [1; 4];
        expected[index] = 0;
        let cache = Cache::with_policy(policy.clone());
        cache.apply(&event(EventKind::GuildCreate, &full));
        assert_eq!(counts(&cache), expected, "{resource} in GUILD_CREATE");
        for (kind, json) in &events {
            let update = event(*kind, json);
            if matches!(
                (*kind, resource),
                (EventKind::GuildEmojisUpdate, CacheResource::Emojis)
                    | (EventKind::GuildStickersUpdate, CacheResource::Stickers)
            ) {
                assert!(
                    cache.old_value(&update, None).is_none(),
                    "{resource} is not known"
                );
            }
            cache.apply(&update);
            assert_eq!(counts(&cache), expected, "{resource} after {kind:?}");
        }
        assert!(
            cache
                .sweepers()
                .iter()
                .all(|(sweeper, _)| sweeper.resource() != resource),
            "nothing to sweep for {resource}"
        );
    }
}

#[test]
fn soundboard_sounds_are_kept_only_when_the_policy_asks() {
    use rda_model::id::SoundboardSoundId;
    let sound = |id| SoundboardSoundId::new(id).unwrap();

    let off = sound_cache(CachePolicy::default());
    off.apply(&event(
        EventKind::GuildSoundboardSoundCreate,
        &sound_json(2, "Hupe"),
    ));
    assert_eq!(off.stats().soundboard_sounds, 0, "off by default");

    let cache = sound_cache(CachePolicy::default().soundboard_sounds(true));
    assert_eq!(
        &*structure(&cache).soundboard_sound(sound(1)).unwrap().name,
        "Glocke"
    );
    cache.apply(&event(
        EventKind::GuildSoundboardSoundCreate,
        &sound_json(2, "Hupe"),
    ));
    cache.apply(&event(
        EventKind::GuildSoundboardSoundUpdate,
        &sound_json(2, "Tröte"),
    ));
    assert_eq!(
        &*structure(&cache).soundboard_sound(sound(2)).unwrap().name,
        "Tröte"
    );
    cache.apply(&event(
        EventKind::GuildSoundboardSoundDelete,
        &format!(r#"{{"guild_id":"{GUILD}","sound_id":"1"}}"#),
    ));
    assert!(structure(&cache).soundboard_sound(sound(1)).is_none());

    // A partial update merges; the reply to a request replaces the list.
    cache.apply(&event(
        EventKind::GuildSoundboardSoundsUpdate,
        &format!(
            r#"{{"guild_id":"{GUILD}","soundboard_sounds":[{}]}}"#,
            sound_json(3, "Gong")
        ),
    ));
    assert_eq!(cache.stats().soundboard_sounds, 2);
    cache.apply(&event(
        EventKind::SoundboardSounds,
        &format!(
            r#"{{"guild_id":"{GUILD}","soundboard_sounds":[{}]}}"#,
            sound_json(4, "Pfeife")
        ),
    ));
    let names: Vec<_> = structure(&cache)
        .soundboard_sounds()
        .map(|sound| sound.name.to_string())
        .collect();
    assert_eq!(names, ["Pfeife"]);
}

fn automod_rule_json(id: u64, name: &str) -> String {
    format!(
        r#"{{"id":"{id}","guild_id":"{GUILD}","name":"{name}","creator_id":"5","event_type":1,"trigger_type":1,"trigger_metadata":{{"keyword_filter":["Beispiel"],"regex_patterns":[],"allow_list":[]}},"actions":[{{"type":1,"metadata":{{}}}}],"enabled":true,"exempt_roles":[],"exempt_channels":[]}}"#
    )
}

fn integration_json(id: u64, name: &str) -> String {
    format!(
        r#"{{"id":"{id}","guild_id":"{GUILD}","name":"{name}","type":"discord","enabled":true,"account":{{"id":"8","name":"{name}"}},"application":{{"id":"8","name":"{name}","icon":null,"description":"","flags":0,"flags_new":"0"}},"scopes":["bot"]}}"#
    )
}

#[test]
fn automod_rules_and_integrations_are_kept_only_when_the_policy_asks() {
    use rda_model::id::{AutoModerationRuleId, IntegrationId};
    let rule = AutoModerationRuleId::new(11).unwrap();
    let integration = IntegrationId::new(12).unwrap();
    let send = |cache: &Cache| {
        cache.apply(&event(
            EventKind::AutoModerationRuleCreate,
            &automod_rule_json(11, "Filter"),
        ));
        cache.apply(&event(
            EventKind::IntegrationCreate,
            &integration_json(12, "Helfer"),
        ));
    };

    let off = cache();
    send(&off);
    let stats = off.stats();
    assert_eq!((stats.automod_rules, stats.integrations), (0, 0));

    let on = Cache::with_policy(
        CachePolicy::default()
            .automod_rules(true)
            .integrations(true),
    );
    on.apply(&event(EventKind::GuildCreate, FIXTURE));
    send(&on);
    assert!(structure(&on).automod_rule(rule).is_some());
    assert!(structure(&on).integration(integration).is_some());
    on.apply(&event(
        EventKind::AutoModerationRuleUpdate,
        &automod_rule_json(11, "Wortfilter"),
    ));
    let updated = structure(&on).automod_rule(rule).cloned().unwrap();
    assert!(
        matches!(&*updated, rda_model::automod::AutoModerationRule::Keyword(rule) if &*rule.name == "Wortfilter")
    );
    on.apply(&event(
        EventKind::AutoModerationRuleDelete,
        &automod_rule_json(11, "Wortfilter"),
    ));
    on.apply(&event(
        EventKind::IntegrationDelete,
        &format!(r#"{{"id":"12","guild_id":"{GUILD}"}}"#),
    ));
    let stats = on.stats();
    assert_eq!((stats.automod_rules, stats.integrations), (0, 0));
}

fn presence_json(user: &str, status: &str) -> String {
    format!(
        r#"{{"user":{user},"guild_id":"{GUILD}","status":"{status}","activities":[],"client_status":{{}}}}"#
    )
}

#[test]
fn presences_follow_updates_and_offline_ones_are_swept() {
    let bot = UserId::new(BOT).unwrap();
    let cache = Cache::with_policy(CachePolicy::default().presences(true));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    let guild = cache.guild(guild_id()).unwrap();
    assert_eq!(
        guild.presence(bot).unwrap().status,
        Some(rda_model::gateway::PresenceStatus::Online),
        "from GUILD_CREATE"
    );
    assert!(
        cache
            .sweepers()
            .contains(&(Sweeper::OfflinePresences, rda_base::time::mins(10)))
    );

    // A partial user changes no cached field; a full one is merged.
    cache.apply(&event(
        EventKind::PresenceUpdate,
        &presence_json(&format!(r#"{{"id":"{BOT}"}}"#), "idle"),
    ));
    assert_eq!(&*cache.user(bot).unwrap().username, "nelly");
    cache.apply(&event(
        EventKind::PresenceUpdate,
        &presence_json(
            &format!(r#"{{"id":"{BOT}","username":"nelly2","global_name":"Nelly"}}"#),
            "offline",
        ),
    ));
    let user = cache.user(bot).unwrap();
    assert_eq!(
        (&*user.username, user.global_name.as_deref()),
        ("nelly2", Some("Nelly"))
    );
    cache.apply(&event(
        EventKind::PresenceUpdate,
        &presence_json(r#"{"id":"77"}"#, "online"),
    ));
    assert_eq!(cache.stats().presences, 2);

    assert_eq!(cache.sweep(Sweeper::OfflinePresences, far_future()), 1);
    cache.run_commands(0);
    assert!(guild.presence(bot).is_none(), "the offline one went");
    assert!(guild.presence(UserId::new(77).unwrap()).is_some());

    let off = cache_with_fixture(CachePolicy::default());
    assert_eq!(off.stats().presences, 0, "off by default");
    assert!(
        !off.sweepers()
            .iter()
            .any(|(sweeper, _)| *sweeper == Sweeper::OfflinePresences)
    );
}

fn cache_with_fixture(policy: CachePolicy) -> Cache {
    let cache = Cache::with_policy(policy);
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    cache
}

fn invite_json(code: &str, channel: u64, expires_at: &str) -> String {
    format!(
        r#"{{"channel_id":"{channel}","code":"{code}","created_at":"2026-01-01T00:00:00+00:00","expires_at":{expires_at},"guild_id":"{GUILD}","max_age":86400,"max_uses":0,"temporary":false,"uses":0}}"#
    )
}

#[test]
fn bans_and_invites_follow_their_events_and_expired_invites_are_swept() {
    let banned = UserId::new(66).unwrap();
    let ban = format!(
        r#"{{"guild_id":"{GUILD}","user":{{"id":"66","username":"spam","discriminator":"0","global_name":null,"avatar":null}}}}"#
    );
    let policy = CachePolicy::default().bans(true).invites(true);
    let cache = Cache::with_policy(policy);
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    let guild = cache.guild(guild_id()).unwrap();
    cache.apply(&event(EventKind::GuildBanAdd, &ban));
    assert_eq!(&*guild.ban(banned).unwrap().username, "spam");
    cache.apply(&event(EventKind::GuildBanRemove, &ban));
    assert!(guild.ban(banned).is_none());

    let ends = r#""2026-01-02T00:00:00+00:00""#;
    cache.apply(&event(
        EventKind::InviteCreate,
        &invite_json("abc", TEXT, ends),
    ));
    cache.apply(&event(
        EventKind::InviteCreate,
        &invite_json("forever", TEXT, "null"),
    ));
    cache.apply(&event(
        EventKind::InviteCreate,
        &invite_json("voice", VOICE, "null"),
    ));
    assert_eq!(guild.invite("abc").unwrap().channel_id.get(), TEXT);
    cache.apply(&event(
        EventKind::InviteDelete,
        &format!(r#"{{"channel_id":"{TEXT}","guild_id":"{GUILD}","code":"forever"}}"#),
    ));
    assert!(guild.invite("forever").is_none());
    cache.apply(&event(EventKind::ChannelDelete, &channel(VOICE, 0)));
    assert!(guild.invite("voice").is_none(), "gone with its channel");

    assert_eq!(
        cache.sweep(Sweeper::ExpiredInvites, Wall::from_unix_millis(0)),
        0
    );
    assert_eq!(cache.sweep(Sweeper::ExpiredInvites, far_future()), 1);
    cache.run_commands(0);
    assert_eq!(cache.stats().invites, 0);
    assert!(
        cache
            .sweepers()
            .iter()
            .any(|(sweeper, _)| *sweeper == Sweeper::ExpiredInvites)
    );

    // Missed events cannot be told apart, so a new GUILD_CREATE starts over.
    cache.apply(&event(EventKind::GuildBanAdd, &ban));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    assert_eq!(cache.stats().bans, 0);

    let off = cache_with_fixture(CachePolicy::default());
    off.apply(&event(EventKind::GuildBanAdd, &ban));
    off.apply(&event(
        EventKind::InviteCreate,
        &invite_json("abc", TEXT, ends),
    ));
    let stats = off.stats();
    assert_eq!((stats.bans, stats.invites), (0, 0), "off by default");
}

#[test]
fn filter_sweepers_remove_what_their_filter_selects() {
    use rda_model::id::{EmojiId, StickerId};
    let emoji = |id: u64, available: bool| {
        format!(
            r#"{{"id":"{id}","name":"e{id}","roles":[],"require_colons":true,"managed":false,"animated":false,"available":{available}}}"#
        )
    };
    let sticker = |id: u64| {
        format!(
            r#"{{"id":"{id}","name":"s{id}","tags":"x","type":2,"format_type":1,"description":null,"available":true,"guild_id":"{GUILD}"}}"#
        )
    };
    let policy = CachePolicy::default()
        .bans(true)
        .sweep_emojis(|emoji| !emoji.is_available())
        .sweep_stickers(|sticker| sticker.id.get() == 22)
        .sweep_bans(|user| user.bot == Some(true));
    let cache = Cache::with_policy(policy);
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    cache.apply(&event(
        EventKind::GuildEmojisUpdate,
        &format!(
            r#"{{"guild_id":"{GUILD}","emojis":[{},{}]}}"#,
            emoji(11, true),
            emoji(12, false)
        ),
    ));
    cache.apply(&event(
        EventKind::GuildStickersUpdate,
        &format!(
            r#"{{"guild_id":"{GUILD}","stickers":[{},{}]}}"#,
            sticker(21),
            sticker(22)
        ),
    ));
    for (id, bot) in [(31, true), (32, false)] {
        cache.apply(&event(
            EventKind::GuildBanAdd,
            &format!(
                r#"{{"guild_id":"{GUILD}","user":{{"id":"{id}","username":"u","discriminator":"0","global_name":null,"avatar":null,"bot":{bot}}}}}"#
            ),
        ));
    }
    let sweepers: Vec<_> = cache
        .sweepers()
        .into_iter()
        .map(|(sweeper, _)| sweeper)
        .collect();
    for sweeper in [Sweeper::Emojis, Sweeper::Stickers, Sweeper::Bans] {
        assert!(sweepers.contains(&sweeper), "{sweeper:?}");
        assert_eq!(cache.sweep(sweeper, far_future()), 1, "{sweeper:?}");
    }
    cache.run_commands(0);
    let structure = structure(&cache);
    assert!(structure.emoji(EmojiId::new(11).unwrap()).is_some());
    assert!(structure.emoji(EmojiId::new(12).unwrap()).is_none());
    assert!(structure.sticker(StickerId::new(21).unwrap()).is_some());
    assert!(structure.sticker(StickerId::new(22).unwrap()).is_none());
    let guild = cache.guild(guild_id()).unwrap();
    assert!(guild.ban(UserId::new(32).unwrap()).is_some());
    assert!(guild.ban(UserId::new(31).unwrap()).is_none());

    // Without filters they are not run, and would remove nothing.
    let plain = bot_cache();
    assert!(
        !plain
            .sweepers()
            .iter()
            .any(|(sweeper, _)| *sweeper == Sweeper::Emojis)
    );
    assert_eq!(plain.sweep(Sweeper::Emojis, far_future()), 0);
}

#[test]
fn the_users_sweeper_collects_only_unreferenced_users() {
    let cache = bot_cache();
    let stray: rda_model::user::User = rda_model::json::from_slice(
        &mut br#"{"id":"99","username":"stray","discriminator":"0","global_name":null,"avatar":null}"#
            .to_vec(),
    )
    .unwrap();
    cache
        .users
        .pin()
        .insert(stray.id, crate::user::UserEntry::detached(&stray));
    assert_eq!(cache.user_count(), 2);
    assert_eq!(cache.sweep(Sweeper::UnusedUsers, far_future()), 1);
    assert_eq!(cache.evictions(CacheResource::Users), 1);
    assert!(
        cache.user(UserId::new(BOT).unwrap()).is_some(),
        "still a member"
    );
    assert!(cache.user(stray.id).is_none());
}

fn thread_members_json(thread: u64, added: &[u64], removed: &[u64]) -> String {
    let added: Vec<String> = added
        .iter()
        .map(|user| {
            format!(
                r#"{{"id":"{thread}","user_id":"{user}","join_timestamp":"2026-01-02T03:04:05.678+00:00","flags":0,"member":{{"user":{{"id":"{user}","username":"u","discriminator":"0","global_name":null,"avatar":null}},"roles":[],"joined_at":"2026-01-02T03:04:05.678+00:00","deaf":false,"mute":false,"flags":0}}}}"#
            )
        })
        .collect();
    let removed: Vec<String> = removed.iter().map(|user| format!(r#""{user}""#)).collect();
    format!(
        r#"{{"id":"{thread}","guild_id":"{GUILD}","member_count":{},"added_members":[{}],"removed_member_ids":[{}]}}"#,
        added.len(),
        added.join(","),
        removed.join(",")
    )
}

#[test]
fn thread_members_follow_updates_and_archived_threads_lose_them() {
    let thread = ChannelId::new(61).unwrap();
    let cache = Cache::with_policy(CachePolicy::default().thread_members(true));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    let guild = cache.guild(guild_id()).unwrap();
    cache.apply(&event(EventKind::ThreadCreate, &thread_json(61, 11, false)));
    cache.apply(&event(
        EventKind::ThreadMembersUpdate,
        &thread_members_json(61, &[7, 8], &[]),
    ));
    cache.apply(&event(
        EventKind::ThreadMembersUpdate,
        &thread_members_json(61, &[], &[7]),
    ));
    let members = guild.thread_members(thread);
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].user_id.get(), 8);
    assert!(
        guild
            .thread_member(thread, UserId::new(8).unwrap())
            .is_some()
    );
    assert_eq!(cache.stats().thread_members, 1);
    // Who is listed is known to be in the thread; of others nothing is known.
    let listed = |user| {
        guild.with_view(thread, None, |view| {
            view.is_thread_member(thread, UserId::new(user).unwrap())
        })
    };
    assert_eq!(listed(8), Some(Some(true)));
    assert_eq!(listed(9), Some(None));

    // Active: nothing to sweep. Archived: the list goes, the thread stays.
    assert_eq!(cache.sweep(Sweeper::ArchivedThreadMembers, far_future()), 0);
    cache.apply(&event(
        EventKind::ThreadUpdate,
        &thread_json(61, 11, false).replace(r#""archived":false"#, r#""archived":true"#),
    ));
    assert_eq!(cache.sweep(Sweeper::ArchivedThreadMembers, far_future()), 1);
    cache.run_commands(0);
    assert!(guild.thread_members(thread).is_empty());
    assert!(guild.thread(thread).is_some());
    // The membership in the list is the entity counted, not the list.
    assert_eq!(cache.evictions(CacheResource::ThreadMembers), 1);
    assert!(
        cache
            .sweepers()
            .iter()
            .any(|(sweeper, _)| *sweeper == Sweeper::ArchivedThreadMembers)
    );

    // Deleting a thread drops its list; off by default.
    cache.apply(&event(
        EventKind::ThreadMembersUpdate,
        &thread_members_json(61, &[9], &[]),
    ));
    cache.apply(&event(
        EventKind::ThreadDelete,
        &format!(r#"{{"id":"61","guild_id":"{GUILD}","parent_id":"{TEXT}","type":11}}"#),
    ));
    assert_eq!(cache.stats().thread_members, 0);
    let off = bot_cache();
    off.apply(&event(EventKind::ThreadCreate, &thread_json(61, 11, false)));
    off.apply(&event(
        EventKind::ThreadMembersUpdate,
        &thread_members_json(61, &[7], &[]),
    ));
    assert_eq!(off.stats().thread_members, 0);
}

const MESSAGE: &str = include_str!("../../rda-model/tests/fixtures/message.json");

#[test]
fn dm_channels_are_learned_from_messages_and_swept_when_idle() {
    let channel = ChannelId::new(290_926_798_999_357_250).unwrap();
    let author = UserId::new(53_908_099_506_183_680).unwrap();
    let cache = Cache::with_policy(CachePolicy::default().dm_channels(true));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));

    // The bot writes first: the recipient is not known yet.
    let from_bot = MESSAGE.replace(r#""id": "53908099506183680""#, &format!(r#""id": "{BOT}""#));
    assert_ne!(from_bot, MESSAGE, "the fixture's author moved");
    cache.apply(&event(EventKind::MessageCreate, &from_bot));
    assert_eq!(cache.dm_channel(channel).unwrap().recipient_id, None);
    cache.apply(&event(EventKind::MessageCreate, MESSAGE));
    let dm = cache.dm_channel(channel).unwrap();
    assert_eq!(dm.recipient_id, Some(author));
    assert_eq!(cache.dm_channel_with(author), Some(dm));
    assert_eq!(cache.stats().dm_channels, 1);

    let idle = Sweeper::IdleDmChannels {
        idle_for: std::time::Duration::from_secs(60 * 60),
    };
    assert!(cache.sweepers().iter().any(|(sweeper, _)| *sweeper == idle));
    let sent = dm.last_message_id.created_at().to_wall();
    assert_eq!(cache.sweep(idle, sent), 0, "not idle yet");
    assert_eq!(cache.sweep(idle, far_future()), 1);
    assert_eq!(cache.dm_channel_count(), 0);

    // Guild messages are not DMs; off by default.
    let in_guild = MESSAGE.replacen('{', &format!(r#"{{"guild_id":"{GUILD}","#), 1);
    cache.apply(&event(EventKind::MessageCreate, &in_guild));
    assert_eq!(cache.dm_channel_count(), 0);
    let off = Cache::new();
    off.apply(&event(EventKind::MessageCreate, MESSAGE));
    assert_eq!(off.dm_channel_count(), 0);
}

fn subscription_json(id: u64, status: u8) -> String {
    format!(
        r#"{{"id":"{id}","user_id":"2","sku_ids":["9"],"entitlement_ids":["1"],"renewal_sku_ids":null,"current_period_start":"2026-01-01T00:00:00+00:00","current_period_end":"2026-02-01T00:00:00+00:00","status":{status},"canceled_at":null}}"#
    )
}

#[test]
fn subscriptions_follow_their_events_and_ended_ones_are_swept() {
    use rda_model::id::SubscriptionId;
    let cache = Cache::new();
    cache.apply(&event(
        EventKind::SubscriptionCreate,
        &subscription_json(1, 0),
    ));
    cache.apply(&event(
        EventKind::SubscriptionCreate,
        &subscription_json(2, 0),
    ));
    assert_eq!(cache.user_subscriptions(UserId::new(2).unwrap()).len(), 2);
    assert_eq!(cache.stats().subscriptions, 2);

    // The first one is no longer charged; the second still runs.
    cache.apply(&event(
        EventKind::SubscriptionUpdate,
        &subscription_json(1, 1),
    ));
    let before_end = Wall::from_unix_millis(1_769_000_000_000);
    assert_eq!(cache.sweep(Sweeper::ExpiredEntitlements, before_end), 0);
    assert_eq!(cache.sweep(Sweeper::ExpiredEntitlements, far_future()), 1);
    assert!(
        cache
            .subscription(SubscriptionId::new(1).unwrap())
            .is_none()
    );
    cache.apply(&event(
        EventKind::SubscriptionDelete,
        &subscription_json(2, 0),
    ));
    assert_eq!(cache.subscription_count(), 0);

    let off = Cache::with_policy(CachePolicy::default().subscriptions(false));
    off.apply(&event(
        EventKind::SubscriptionCreate,
        &subscription_json(1, 0),
    ));
    assert_eq!(off.subscription_count(), 0);
}

#[test]
fn leaving_or_banned_members_lose_their_presence_and_thread_memberships() {
    let thread = ChannelId::new(61).unwrap();
    let policy = CachePolicy::default()
        .members(MemberPolicy::all())
        .presences(true)
        .thread_members(true);
    let cache = Cache::with_policy(policy);
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    let guild = cache.guild(guild_id()).unwrap();
    cache.apply(&event(EventKind::ThreadCreate, &thread_json(61, 11, false)));
    cache.apply(&event(
        EventKind::ThreadMembersUpdate,
        &thread_members_json(61, &[7, 8], &[]),
    ));
    for user in [7, 8] {
        cache.apply(&member_add(GUILD, user, "null"));
        cache.apply(&event(
            EventKind::PresenceUpdate,
            &presence_json(&format!(r#"{{"id":"{user}"}}"#), "online"),
        ));
    }
    let (left, banned) = (UserId::new(7).unwrap(), UserId::new(8).unwrap());
    assert!(guild.presence(left).is_some() && guild.presence(banned).is_some());

    cache.apply(&member_remove(GUILD, 7));
    assert!(guild.presence(left).is_none(), "not online after leaving");
    assert!(guild.thread_member(thread, left).is_none());

    // Without the members intent a ban is the only event. The member itself
    // stays for the `GUILD_MEMBER_REMOVE` that follows with the intent.
    cache.apply(&event(
        EventKind::GuildBanAdd,
        &format!(r#"{{"guild_id":"{GUILD}","user":{}}}"#, user_json(8)),
    ));
    assert!(guild.presence(banned).is_none());
    assert!(guild.thread_member(thread, banned).is_none());
    assert!(guild.member(banned).is_some());
    cache.apply(&member_remove(GUILD, 8));
    assert!(guild.member(banned).is_none());
    assert_eq!(guild.ban(banned), None, "bans are off");
}

#[test]
fn consumed_entitlements_do_not_stay_cached() {
    let cache = Cache::new();
    let user = r#""user_id":"2""#;
    let consumed =
        entitlement_json(1, user, "null", false).replacen('{', r#"{"consumed":true,"#, 1);
    cache.apply(&event(
        EventKind::EntitlementCreate,
        &entitlement_json(1, user, "null", false),
    ));
    cache.apply(&event(EventKind::EntitlementUpdate, &consumed));
    assert_eq!(cache.entitlement_count(), 0, "consumed by event");

    // One that got in anyway (it has no `ends_at`) is swept at any time.
    let DispatchEvent::EntitlementCreate(entitlement) =
        event(EventKind::EntitlementCreate, &consumed)
    else {
        unreachable!()
    };
    cache
        .entitlements
        .pin()
        .insert(entitlement.id, Arc::new(*entitlement));
    let now = Wall::from_unix_millis(1_767_225_600_000);
    assert_eq!(cache.sweep(Sweeper::ExpiredEntitlements, now), 1);
    assert_eq!(cache.entitlement_count(), 0);
}

#[test]
fn thread_member_sweep_keeps_lists_of_unknown_threads() {
    let cache = Cache::with_policy(CachePolicy::default().thread_members(true));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    let guild = cache.guild(guild_id()).unwrap();
    // 63's parent is gone; 62 is not cached (it may well be active).
    let orphan = thread_json(63, 11, false)
        .replace(&format!(r#""parent_id":"{TEXT}""#), r#""parent_id":"999""#);
    cache.apply(&event(EventKind::ThreadCreate, &orphan));
    cache.apply(&event(
        EventKind::ThreadMembersUpdate,
        &thread_members_json(63, &[7], &[]),
    ));
    {
        let mut threads = guild.threads.write();
        let list = threads.members[&ChannelId::new(63).unwrap()].clone();
        threads.members.insert(ChannelId::new(62).unwrap(), list);
    }
    assert_eq!(cache.sweep(Sweeper::ArchivedThreadMembers, far_future()), 1);
    cache.run_commands(0);
    assert_eq!(guild.thread_members(ChannelId::new(62).unwrap()).len(), 1);
    assert!(guild.thread_members(ChannelId::new(63).unwrap()).is_empty());
}

#[test]
fn old_value_covers_the_optional_resources() {
    let cache = sound_cache(
        CachePolicy::default()
            .soundboard_sounds(true)
            .automod_rules(true)
            .integrations(true)
            .presences(true)
            .invites(true),
    );
    let old = |kind, json: &str| cache.old_value(&event(kind, json), None);
    let created = [
        (EventKind::GuildSoundboardSoundCreate, sound_json(31, "alt")),
        (
            EventKind::AutoModerationRuleCreate,
            automod_rule_json(32, "alt"),
        ),
        (EventKind::IntegrationCreate, integration_json(33, "alt")),
        (
            EventKind::PresenceUpdate,
            presence_json(r#"{"id":"5"}"#, "idle"),
        ),
        (EventKind::InviteCreate, invite_json("abc", TEXT, "null")),
        (
            EventKind::EntitlementCreate,
            entitlement_json(34, r#""user_id":"2""#, "null", false),
        ),
        (EventKind::SubscriptionCreate, subscription_json(35, 0)),
    ];
    for (kind, json) in &created {
        cache.apply(&event(*kind, json));
    }

    let Some(OldValue::SoundboardSound(sound)) = old(
        EventKind::GuildSoundboardSoundUpdate,
        &sound_json(31, "neu"),
    ) else {
        panic!("no old sound");
    };
    assert_eq!(&*sound.name, "alt");
    let Some(OldValue::AutoModerationRule(rule)) = old(
        EventKind::AutoModerationRuleUpdate,
        &automod_rule_json(32, "neu"),
    ) else {
        panic!("no old rule");
    };
    assert!(
        matches!(&*rule, rda_model::automod::AutoModerationRule::Keyword(rule) if &*rule.name == "alt")
    );
    let Some(OldValue::Integration(integration)) =
        old(EventKind::IntegrationUpdate, &integration_json(33, "neu"))
    else {
        panic!("no old integration");
    };
    assert!(
        matches!(&*integration, rda_model::gateway::GatewayIntegration::Discord(integration) if integration.name.as_deref() == Some("alt"))
    );
    let Some(OldValue::Presence(presence)) = old(
        EventKind::PresenceUpdate,
        &presence_json(r#"{"id":"5"}"#, "online"),
    ) else {
        panic!("no old presence");
    };
    assert_eq!(
        presence.status,
        Some(rda_model::gateway::PresenceStatus::Idle)
    );
    let delete = format!(r#"{{"channel_id":"{TEXT}","guild_id":"{GUILD}","code":"abc"}}"#);
    let Some(OldValue::Invite(invite)) = old(EventKind::InviteDelete, &delete) else {
        panic!("no deleted invite");
    };
    assert_eq!(&*invite.code, "abc");
    let ends = r#""2026-02-01T00:00:00+00:00""#;
    let Some(OldValue::Entitlement(entitlement)) = old(
        EventKind::EntitlementUpdate,
        &entitlement_json(34, r#""user_id":"2""#, ends, false),
    ) else {
        panic!("no old entitlement");
    };
    assert!(entitlement.ends_at.is_none());
    let Some(OldValue::Subscription(subscription)) =
        old(EventKind::SubscriptionUpdate, &subscription_json(35, 1))
    else {
        panic!("no old subscription");
    };
    assert_eq!(subscription.id.get(), 35);

    // A repeated event has no old value.
    let guild = cache.guild(guild_id()).unwrap();
    let at = EventPosition::new(1, 5);
    guild.set_applied(at);
    let presence = event(
        EventKind::PresenceUpdate,
        &presence_json(r#"{"id":"5"}"#, "online"),
    );
    assert!(cache.old_value(&presence, Some(at)).is_none());
    assert!(
        cache
            .old_value(&presence, Some(EventPosition::new(1, 6)))
            .is_some()
    );
}

#[test]
fn delete_events_give_the_value_they_remove() {
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    let json = FIXTURE.replacen(
        "\n  \"roles\": [],",
        &format!("\n  \"roles\": [{}, {}],", role(GUILD, 3072), role(77, 8)),
        1,
    );
    cache.apply(&event(EventKind::GuildCreate, &json));
    let old = |kind, json: &str| cache.old_value(&event(kind, json), None);

    let Some(OldValue::Channel(deleted)) = old(EventKind::ChannelDelete, &channel(TEXT, 0)) else {
        panic!("no deleted channel");
    };
    assert_eq!(&*deleted.name, "general");

    cache.apply(&event(
        EventKind::ThreadCreate,
        &thread_json(THREAD, 11, false),
    ));
    let thread_delete =
        format!(r#"{{"id":"{THREAD}","guild_id":"{GUILD}","parent_id":"{TEXT}","type":11}}"#);
    let Some(OldValue::Thread(thread)) = old(EventKind::ThreadDelete, &thread_delete) else {
        panic!("no deleted thread");
    };
    assert_eq!(thread.id.get(), THREAD);

    let role_delete = format!(r#"{{"guild_id":"{GUILD}","role_id":"77"}}"#);
    let Some(OldValue::Role(role)) = old(EventKind::GuildRoleDelete, &role_delete) else {
        panic!("no deleted role");
    };
    assert_eq!(&*role.name, "r77");

    cache.apply(&member_add(GUILD, 5, r#""nick""#));
    let Some(OldValue::Member(member)) = cache.old_value(&member_remove(GUILD, 5), None) else {
        panic!("no removed member");
    };
    assert_eq!(member.nick.as_deref(), Some("nick"));
    assert!(cache.old_value(&member_remove(GUILD, 6), None).is_none());

    let stage = format!(
        r#"{{"id":"40","guild_id":"{GUILD}","channel_id":"{VOICE}","topic":"t","privacy_level":2,"discoverable_disabled":false,"guild_scheduled_event_id":null}}"#
    );
    cache.apply(&event(EventKind::StageInstanceCreate, &stage));
    let Some(OldValue::StageInstance(stage)) = old(EventKind::StageInstanceDelete, &stage) else {
        panic!("no deleted stage instance");
    };
    assert_eq!(&*stage.topic, "t");

    let scheduled = format!(
        r#"{{"id":"41","guild_id":"{GUILD}","channel_id":null,"creator_id":null,"name":"a","description":null,"scheduled_start_time":"2026-01-02T03:04:05.678+00:00","scheduled_end_time":"2026-01-02T05:04:05.678+00:00","privacy_level":2,"status":1,"entity_type":3,"entity_id":null,"entity_metadata":{{"location":"park"}},"guild_scheduled_event_exceptions":[]}}"#
    );
    cache.apply(&event(EventKind::GuildScheduledEventCreate, &scheduled));
    assert!(matches!(
        old(EventKind::GuildScheduledEventDelete, &scheduled),
        Some(OldValue::ScheduledEvent(_))
    ));

    // An outage and a removal both give the guild's last known state.
    for delete in [r#","unavailable":true"#, ""] {
        let delete = format!(r#"{{"id":"{GUILD}"{delete}}}"#);
        let Some(OldValue::Guild(guild)) = old(EventKind::GuildDelete, &delete) else {
            panic!("no deleted guild");
        };
        assert_eq!(guild.id, guild_id());
        cache.apply(&event(EventKind::GuildDelete, &delete));
    }
    // Once the guild is gone, nothing of it is known.
    assert!(old(EventKind::ChannelDelete, &channel(VOICE, 0)).is_none());
    assert!(old(EventKind::GuildDelete, &format!(r#"{{"id":"{GUILD}"}}"#)).is_none());
}

#[test]
fn delete_events_of_optional_resources_give_the_value_only_when_kept() {
    let all = CachePolicy::default()
        .soundboard_sounds(true)
        .automod_rules(true)
        .integrations(true);
    for keep in [true, false] {
        let policy = if keep {
            all.clone()
        } else {
            CachePolicy::default()
                .entitlements(false)
                .subscriptions(false)
        };
        let cache = sound_cache(policy);
        let old = |kind, json: &str| cache.old_value(&event(kind, json), None);
        let entitlement = entitlement_json(34, r#""user_id":"2""#, "null", false);
        let created = [
            (EventKind::GuildSoundboardSoundCreate, sound_json(31, "alt")),
            (
                EventKind::AutoModerationRuleCreate,
                automod_rule_json(32, "alt"),
            ),
            (EventKind::IntegrationCreate, integration_json(33, "alt")),
            (EventKind::EntitlementCreate, entitlement.clone()),
            (EventKind::SubscriptionCreate, subscription_json(35, 0)),
        ];
        for (kind, json) in &created {
            cache.apply(&event(*kind, json));
        }
        let sound_delete = format!(r#"{{"guild_id":"{GUILD}","sound_id":"31"}}"#);
        let integration_delete = format!(r#"{{"guild_id":"{GUILD}","id":"33"}}"#);
        let deleted = [
            old(EventKind::GuildSoundboardSoundDelete, &sound_delete),
            old(
                EventKind::AutoModerationRuleDelete,
                &automod_rule_json(32, "alt"),
            ),
            old(EventKind::IntegrationDelete, &integration_delete),
            old(EventKind::EntitlementDelete, &entitlement),
            old(EventKind::SubscriptionDelete, &subscription_json(35, 0)),
        ];
        if keep {
            assert!(matches!(deleted[0], Some(OldValue::SoundboardSound(_))));
            assert!(matches!(deleted[1], Some(OldValue::AutoModerationRule(_))));
            assert!(matches!(deleted[2], Some(OldValue::Integration(_))));
            assert!(matches!(deleted[3], Some(OldValue::Entitlement(_))));
            assert!(matches!(deleted[4], Some(OldValue::Subscription(_))));
        } else {
            assert!(deleted.iter().all(Option::is_none), "{deleted:?}");
        }
    }
}

#[test]
fn old_values_stay_two_words() {
    // Every gateway event carries one; the bulk delete's list is shared
    // behind an `Arc` to keep it this small.
    assert!(size_of::<Option<OldValue>>() <= 2 * size_of::<usize>());
}

mod audience;
mod members;
mod models;
mod old_values;

#[test]
fn member_role_and_voice_updates_have_the_value_they_replace() {
    let cache = Cache::with_policy(
        CachePolicy::default()
            .members(MemberPolicy::all())
            .voice_states(true),
    );
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    let old = |event: &DispatchEvent| cache.old_value(event, None);

    cache.apply(&member_add(GUILD, 5, r#""before""#));
    let update = event(
        EventKind::GuildMemberUpdate,
        &format!(
            r#"{{"guild_id":"{GUILD}","roles":[],"user":{},"nick":"after","avatar":null,"premium_since":null,"pending":false,"deaf":false,"mute":false,"flags":0}}"#,
            user_json(5)
        ),
    );
    let Some(OldValue::Member(member)) = old(&update) else {
        panic!("no old member");
    };
    assert_eq!(member.nick.as_deref(), Some("before"));
    cache.apply(&update);
    let Some(OldValue::Member(member)) = old(&update) else {
        panic!("no old member");
    };
    assert_eq!(member.nick.as_deref(), Some("after"));
    let unknown = update.clone();
    cache.apply(&member_remove(GUILD, 5));
    assert!(old(&unknown).is_none(), "a member the cache does not have");

    let role_event = |kind, permissions| {
        event(
            kind,
            &format!(
                r#"{{"guild_id":"{GUILD}","role":{}}}"#,
                role(7, permissions)
            ),
        )
    };
    assert!(old(&role_event(EventKind::GuildRoleUpdate, 8)).is_none());
    cache.apply(&role_event(EventKind::GuildRoleCreate, 1024));
    let Some(OldValue::Role(role)) = old(&role_event(EventKind::GuildRoleUpdate, 8)) else {
        panic!("no old role");
    };
    assert_eq!(role.permissions, Permissions::VIEW_CHANNEL);

    assert!(old(&voice_update(5, Some(VOICE), false)).is_none());
    cache.apply(&voice_update(5, Some(VOICE), false));
    let Some(OldValue::VoiceState(state)) = old(&voice_update(5, None, false)) else {
        panic!("no old voice state");
    };
    assert_eq!(state.channel_id, ChannelId::new(VOICE));
}

#[test]
fn voice_updates_have_no_old_value_without_the_voice_state_policy() {
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    cache.apply(&voice_update(5, Some(VOICE), false));
    assert!(
        cache
            .old_value(&voice_update(5, None, false), None)
            .is_none()
    );
}

#[test]
fn cached_members_read_like_every_other_member() {
    use rda_model::guild::MemberData;

    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    cache.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    cache.apply(&member_add(GUILD, 5, r#""Mia""#));
    cache.apply(&member_add(GUILD, 6, "null"));
    let guild = cache.guild(guild_id()).unwrap();
    let named = guild.member(UserId::new(5).unwrap()).unwrap();
    let unnamed = guild.member(UserId::new(6).unwrap()).unwrap();
    fn describe(member: &impl MemberData) -> String {
        format!(
            "{} {} {:?} {}",
            member.id(),
            member.display_name(),
            member.nick(),
            member.joined_at().is_some()
        )
    }
    assert_eq!(describe(&*named), r#"5 Mia Some("Mia") true"#);
    assert_eq!(describe(&*unnamed), "6 u6 None true");
    assert!(!named.has_role(RoleId::new(GUILD).unwrap()));
    assert!(!named.is_timed_out(Wall::from_unix_millis(0)));
}

#[test]
fn members_are_found_by_their_role() {
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    let guild = cache.guild(guild_id()).unwrap();
    for (user, roles) in [(5, r#"["70"]"#), (6, r#"["70","71"]"#), (7, "[]")] {
        let member = member_json(user, "null").replace(
            r#""roles":[]"#,
            &format!(r#""guild_id":"{GUILD}","roles":{roles}"#),
        );
        cache.apply(&event(EventKind::GuildMemberAdd, &member));
    }
    let with = |role: u64| {
        let found = guild.members_with_role(RoleId::new(role).unwrap());
        let mut users: Vec<u64> = found.iter().map(|member| member.user_id.get()).collect();
        users.sort_unstable();
        users
    };
    assert_eq!(with(70), [5, 6]);
    assert_eq!(with(71), [6]);
    assert!(with(72).is_empty());
    assert_eq!(with(GUILD), [5, 6, 7], "everyone");
    assert_eq!(guild.members().len(), 3);
}

/// The guild fixture with an empty channel list.
fn cache_fixture_without_channels() -> String {
    let start = FIXTURE.find(r#""channels": ["#).unwrap() + r#""channels": "#.len();
    let mut depth = 0;
    let length = FIXTURE[start..]
        .find(|c: char| {
            match c {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
            depth == 0
        })
        .unwrap();
    format!("{}[]{}", &FIXTURE[..start], &FIXTURE[start + length + 1..])
}

#[test]
fn channels_are_listed_by_category_and_viewers_by_permission() {
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    let hidden = format!(
        r#"{{"id":"{GUILD}","type":0,"allow":"0","deny":"1024"}},
           {{"id":"5","type":1,"allow":"1024","deny":"0"}}"#
    );
    let channels = [
        (100, 4, 0, "null", ""),
        (101, 2, 0, r#""100""#, ""),
        (102, 0, 5, r#""100""#, hidden.as_str()),
        (103, 0, 2, r#""100""#, ""),
        (104, 0, 9, "null", ""),
    ]
    .map(|(id, kind, position, parent, overwrites)| {
        format!(
            r#"{{"id":"{id}","type":{kind},"name":"c{id}","position":{position},"flags":0,
                "permission_overwrites":[{overwrites}],"nsfw":false,"parent_id":{parent},
                "topic":null,"rate_limit_per_user":0,"last_message_id":null}}"#
        )
    });
    let everyone = format!(
        r#"{{"id":"{GUILD}","name":"@everyone","color":0,"hoist":false,"position":0,
            "permissions":"1024","managed":false,"mentionable":false,"flags":0,
            "colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},
            "description":null,"icon":null,"unicode_emoji":null}}"#
    );
    // The last `roles` are the guild's; the ones before are a member's.
    let template = cache_fixture_without_channels();
    let (before, after) = template.rsplit_once(r#""roles": []"#).unwrap();
    let json = format!(r#"{before}"roles": [{everyone}]{after}"#).replace(
        r#""channels": []"#,
        &format!(r#""channels": [{}]"#, channels.join(",")),
    );
    cache.apply(&event(EventKind::GuildCreate, &json));
    cache.apply(&member_add(GUILD, 5, "null"));
    cache.apply(&member_add(GUILD, 6, "null"));
    let guild = cache.guild(guild_id()).unwrap();

    let channel = |id: u64| ChannelId::new(id).unwrap();
    let structure = guild.structure();
    let ids = |category| -> Vec<u64> {
        let channels = structure.channels_in(category);
        channels.iter().map(|channel| channel.id().get()).collect()
    };
    assert_eq!(ids(Some(channel(100))), [103, 102, 101], "voice comes last");
    assert_eq!(ids(None), [104, 100], "categories come last");
    assert!(ids(Some(channel(104))).is_empty());

    let viewers = |id: u64| -> Vec<u64> {
        let members = guild.members_who_can_view(channel(id), Wall::from_unix_millis(0));
        let mut users: Vec<u64> = members.iter().map(|member| member.user_id.get()).collect();
        users.retain(|user| [5, 6].contains(user));
        users.sort_unstable();
        users
    };
    assert_eq!(viewers(103), [5, 6]);
    assert_eq!(viewers(102), [5], "hidden from @everyone");
    assert!(viewers(999).is_empty());
}

#[test]
fn a_channel_says_whether_it_is_in_sync_with_its_category() {
    let cache = Cache::new();
    let view = r#"{"id":"100000","type":0,"allow":"0","deny":"1024"}"#;
    let user = r#"{"id":"5","type":1,"allow":"1024","deny":"0"}"#;
    let empty = r#"{"id":"6","type":1,"allow":"0","deny":"0"}"#;
    let channels = [
        (100, 4, "null", format!("{view},{user}")),
        (101, 0, r#""100""#, format!("{user},{empty},{view}")),
        (102, 0, r#""100""#, view.to_owned()),
        (
            103,
            0,
            r#""100""#,
            format!("{view},{user},{}", user.replace("5", "7")),
        ),
        (104, 0, "null", String::new()),
    ]
    .map(|(id, kind, parent, overwrites)| {
        format!(
            r#"{{"id":"{id}","type":{kind},"name":"c{id}","position":0,"flags":0,
                "permission_overwrites":[{overwrites}],"nsfw":false,"parent_id":{parent},
                "topic":null,"rate_limit_per_user":0,"last_message_id":null}}"#
        )
    });
    let json = cache_fixture_without_channels().replace(
        r#""channels": []"#,
        &format!(r#""channels": [{}]"#, channels.join(",")),
    );
    cache.apply(&event(EventKind::GuildCreate, &json));
    let guild = cache.guild(guild_id()).unwrap();
    let in_sync = |id| guild.structure().is_in_sync(ChannelId::new(id).unwrap());
    assert_eq!(
        in_sync(101),
        Some(true),
        "order and empty ones do not count"
    );
    assert_eq!(in_sync(102), Some(false));
    assert_eq!(in_sync(103), Some(false));
    assert_eq!(in_sync(104), None, "in no category");
    assert_eq!(in_sync(100), None);
    assert_eq!(in_sync(999), None);
}
