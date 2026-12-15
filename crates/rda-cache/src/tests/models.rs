//! Custom member models.

use super::*;

/// The ID and roles of a member.
#[derive(Debug, PartialEq)]
struct SlimMember {
    user_id: UserId,
    roles: Box<[RoleId]>,
}

impl CacheModel<CachedMember> for SlimMember {
    fn from_full(member: &CachedMember) -> Self {
        Self {
            user_id: member.user_id,
            roles: member.roles.clone(),
        }
    }

    fn heap_bytes(&self) -> usize {
        size_of_val(&*self.roles)
    }
}

/// Only whether a member has a nickname.
struct HasNick(bool);

impl CacheModel<CachedMember> for HasNick {
    fn from_full(member: &CachedMember) -> Self {
        Self(member.nick.is_some())
    }
}

fn slim_cache(select: MemberPolicy) -> Cache {
    let cache = Cache::with_policy(CachePolicy::default().member_model::<SlimMember>(select));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    cache
}

fn member_update(user: u64, roles: &str) -> DispatchEvent {
    event(
        EventKind::GuildMemberUpdate,
        &format!(
            r#"{{"guild_id":"{GUILD}","roles":{roles},"user":{},"nick":null,"avatar":null,"premium_since":null,"pending":false,"deaf":false,"mute":false,"flags":0}}"#,
            user_json(user)
        ),
    )
}

fn user(id: u64) -> UserId {
    UserId::new(id).unwrap()
}

#[test]
fn models_follow_member_events_without_full_members_or_users() {
    let cache = slim_cache(MemberPolicy::all());
    let guild = cache.guild(guild_id()).unwrap();
    cache.apply(&member_add(GUILD, 5, "null"));
    let slim = guild.member_model::<SlimMember>(user(5)).unwrap();
    assert_eq!(slim.user_id, user(5));
    assert!(slim.roles.is_empty());
    assert!(
        guild.member(user(5)).is_none(),
        "full members stay own-only"
    );
    assert_eq!(cache.user_count(), 0, "models hold no global user");

    cache.apply(&member_update(5, r#"["10","11"]"#));
    let slim = cache
        .member_model::<SlimMember>(guild_id(), user(5))
        .unwrap();
    assert_eq!(
        &*slim.roles,
        &[RoleId::new(10).unwrap(), RoleId::new(11).unwrap()]
    );
    assert!(
        guild.member_model::<HasNick>(user(5)).is_none(),
        "an unregistered model type has no entries"
    );
    assert_eq!(guild.member_models::<SlimMember>().len(), 1);

    let stats = cache.model_stats();
    assert_eq!(stats.len(), 1);
    assert_eq!(stats[0].entries, 1);
    assert_eq!(stats[0].source, CacheResource::Members);
    assert!(stats[0].name.ends_with("SlimMember"));
    assert_eq!(stats[0].heap_bytes, 16, "two role IDs");

    cache.apply(&member_remove(GUILD, 5));
    assert!(guild.member_model::<SlimMember>(user(5)).is_none());
    assert_eq!(cache.model_stats()[0].entries, 0);
    assert_eq!(cache.model_stats()[0].heap_bytes, 0);
}

#[test]
fn guild_create_replaces_the_models_and_leaving_drops_them() {
    let cache =
        Cache::with_policy(CachePolicy::default().member_model::<SlimMember>(MemberPolicy::all()));
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    let guild = cache.guild(guild_id()).unwrap();
    // The fixture's only member is the bot: full (own) and modelled.
    assert!(guild.member_model::<SlimMember>(user(BOT)).is_some());
    assert!(guild.member(user(BOT)).is_some());
    cache.apply(&member_add(GUILD, 5, "null"));
    assert_eq!(guild.member_models::<SlimMember>().len(), 2);

    // A new GUILD_CREATE replaces, it does not merge.
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    assert_eq!(guild.member_models::<SlimMember>().len(), 1);
    assert!(guild.member_model::<SlimMember>(user(5)).is_none());

    cache.apply(&event(
        EventKind::GuildDelete,
        &format!(r#"{{"id":"{GUILD}"}}"#),
    ));
    assert_eq!(cache.model_stats()[0].entries, 0);
}

#[test]
fn each_model_has_its_own_selection() {
    let policy = CachePolicy::default()
        .member_model::<SlimMember>(MemberPolicy::voice())
        .member_model::<HasNick>(MemberPolicy::filter(|member| member.nick.is_some()));
    assert!(policy.voice_states, "a voice selection needs voice states");
    let cache = Cache::with_policy(policy);
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(
        EventKind::GuildCreate,
        &format!(r#"{{"id":"{GUILD}","unavailable":true}}"#),
    ));
    let guild = cache.guild(guild_id()).unwrap();
    cache.apply(&member_add(GUILD, 5, r#""nick""#));
    assert!(guild.member_model::<HasNick>(user(5)).unwrap().0);
    assert!(guild.member_model::<SlimMember>(user(5)).is_none());

    cache.apply(&voice_update(5, Some(VOICE), true));
    assert!(guild.member_model::<SlimMember>(user(5)).is_some());
    // The voice state's member has no nickname: the filter drops it.
    assert!(guild.member_model::<HasNick>(user(5)).is_none());
    cache.apply(&member_add(GUILD, 5, r#""nick""#));
    assert!(guild.member_model::<HasNick>(user(5)).is_some());

    // Leaving voice brings no member data: the voice selection is judged
    // by the facts, the filter's last decision stands.
    cache.apply(&voice_update(5, None, false));
    assert!(guild.member_model::<SlimMember>(user(5)).is_none());
    assert!(guild.member_model::<HasNick>(user(5)).is_some());
    assert_eq!(cache.model_stats().len(), 2);
}

#[test]
fn chunks_add_models_and_never_remove_them() {
    let cache = slim_cache(MemberPolicy::filter(|member| member.nick.is_some()));
    let guild = cache.guild(guild_id()).unwrap();
    cache.apply(&member_add(GUILD, 7, r#""n""#));
    let chunk = format!(
        r#"{{"guild_id":"{GUILD}","chunk_index":0,"chunk_count":1,"members":[{},{}]}}"#,
        member_json(7, "null"),
        member_json(8, r#""n""#)
    );
    cache.apply(&event(EventKind::GuildMembersChunk, &chunk));
    assert!(guild.member_model::<SlimMember>(user(7)).is_some());
    assert!(guild.member_model::<SlimMember>(user(8)).is_some());
}

#[test]
fn registering_a_model_again_replaces_its_selection() {
    let policy = CachePolicy::default()
        .member_model::<SlimMember>(MemberPolicy::all())
        .member_model::<SlimMember>(MemberPolicy::voice());
    assert_eq!(policy.member_models.len(), 1);
    assert_eq!(
        policy.required_intents(),
        rda_model::gateway::Intents::GUILDS | rda_model::gateway::Intents::GUILD_VOICE_STATES
    );
    let members = CachePolicy::default().member_model::<SlimMember>(MemberPolicy::all());
    assert!(
        members
            .required_intents()
            .contains(rda_model::gateway::Intents::GUILD_MEMBERS)
    );
}

#[cfg(feature = "memstats")]
#[test]
fn a_slim_model_costs_a_fraction_of_a_full_member() {
    assert!(size_of::<SlimMember>() * 4 <= size_of::<CachedMember>());
    let cache = slim_cache(MemberPolicy::all());
    for id in 10..1_010 {
        cache.apply(&member_add(GUILD, id, "null"));
        cache.apply(&member_update(id, r#"["10"]"#));
    }
    let stats = &cache.model_stats()[0];
    assert_eq!(stats.entries, 1_000);
    assert_eq!(stats.bytes(), 1_000 * (stats.entry_bytes() + 8));
    // A full member also keeps its user (about 400 bytes) in the user map.
    let full = 1_000 * (CacheResource::Members.entry_bytes() + CacheResource::Users.entry_bytes());
    assert!(stats.bytes() * 5 < full, "{} vs {full}", stats.bytes());
    assert_eq!(cache.stats().members, 0);
    assert_eq!(cache.stats().users, 0);
}

#[cfg(feature = "snapshot")]
#[test]
fn a_cache_with_models_refuses_snapshots() {
    let source = bot_cache();
    let bytes = source.snapshot(0, 1).encode();
    let cache =
        Cache::with_policy(CachePolicy::default().member_model::<SlimMember>(MemberPolicy::all()));
    let refused = cache.restore(&bytes, 0, 1).unwrap_err();
    assert_eq!(refused, snapshot::SnapshotError::CustomModels);
    assert!(refused.to_string().contains("fresh gateway session"));
    assert_eq!(cache.guild_count(), 0, "nothing loaded");
    assert_eq!(
        cache.restore_partition(&bytes, 0, 1).unwrap_err(),
        snapshot::SnapshotError::CustomModels
    );
    // A cache without models still restores it.
    assert!(Cache::new().restore(&bytes, 0, 1).is_ok());
}
