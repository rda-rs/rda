use rda_base::time::Wall;
use rda_model::gateway::EventKind;
use rda_model::id::{ChannelId, RoleId, UserId};
use rda_model::permissions::{
    ChannelPermissions, MemberView, Permissions, UnknownReason, permissions_in,
};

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
    assert_eq!(&*structure.name, "Discord Testers");
    assert_eq!(structure.owner_id, UserId::new(80_351_110_224_678_912));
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
    cache.apply(&event(EventKind::ChannelUpdate, &channel(TEXT, 1 << 17)));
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

    cache.apply(&event(EventKind::ChannelUpdate, &channel(TEXT, 0)));
    assert!(
        permissions(&cache, TEXT).known().is_some(),
        "revealed again"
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
