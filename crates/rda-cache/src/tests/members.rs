//! How events change the cached members of a guild.

use super::*;

fn user(id: u64) -> UserId {
    UserId::new(id).unwrap()
}

/// A cache with `policy` after READY and the fixture guild (one member, the
/// bot, who is also the owner).
fn filled(policy: CachePolicy) -> Cache {
    let cache = Cache::with_policy(policy);
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    cache.apply(&event(EventKind::GuildCreate, FIXTURE));
    cache
}

fn all() -> CachePolicy {
    CachePolicy::default().members(MemberPolicy::all())
}

#[test]
fn a_repeated_join_does_not_count_twice() {
    let cache = filled(all());
    let guild = cache.guild(guild_id()).unwrap();
    assert_eq!(guild.member_count(), Some(1));
    cache.apply(&member_add(GUILD, 5, "null"));
    assert_eq!(guild.member_count(), Some(2));
    cache.apply(&member_add(GUILD, 5, r#""again""#));
    assert_eq!(guild.member_count(), Some(2), "already a member");
    let member = guild.member(user(5)).unwrap();
    assert_eq!(member.nick.as_deref(), Some("again"));

    // A custom model knows the member as well as the full member does.
    struct Id;
    impl crate::CacheModel<CachedMember> for Id {
        fn from_full(_: &CachedMember) -> Self {
            Self
        }
    }
    let cache = filled(CachePolicy::default().member_model::<Id>(MemberPolicy::all()));
    let guild = cache.guild(guild_id()).unwrap();
    cache.apply(&member_add(GUILD, 5, "null"));
    cache.apply(&member_add(GUILD, 5, "null"));
    assert_eq!(guild.member_count(), Some(2));
}

#[test]
fn a_chunk_brings_the_presences_the_policy_keeps() {
    let chunk = event(
        EventKind::GuildMembersChunk,
        &format!(
            r#"{{"guild_id":"{GUILD}","members":[{}],"chunk_index":0,"chunk_count":1,"presences":[{}]}}"#,
            member_json(5, "null"),
            presence_json(
                r#"{"id":"5","username":"renamed","discriminator":"0","global_name":null,"avatar":null}"#,
                "idle"
            )
        ),
    );
    let cache = filled(all().presences(true));
    cache.apply(&chunk);
    let guild = cache.guild(guild_id()).unwrap();
    assert!(guild.presence(user(5)).is_some());
    let member = guild.member(user(5)).unwrap();
    assert_eq!(&*member.user().username, "renamed");

    let off = filled(all());
    off.apply(&chunk);
    let guild = off.guild(guild_id()).unwrap();
    assert!(guild.presence(user(5)).is_none(), "not kept");
}

#[test]
fn leaving_voice_does_not_bring_a_member_back() {
    let cache = filled(all());
    let guild = cache.guild(guild_id()).unwrap();
    cache.apply(&member_add(GUILD, 5, "null"));
    cache.apply(&voice_update(5, Some(VOICE), true));
    cache.apply(&member_remove(GUILD, 5));
    cache.apply(&voice_update(5, None, true));
    assert!(guild.member(user(5)).is_none(), "left the guild before");
    assert_eq!(cache.user_count(), 1, "only the bot");

    // A member the cache has is updated.
    cache.apply(&member_add(GUILD, 6, r#""old""#));
    cache.apply(&voice_update(6, None, true));
    assert_eq!(guild.member(user(6)).unwrap().nick, None);
}

#[test]
fn a_guild_update_with_a_new_owner_lets_the_former_one_go() {
    let policy = CachePolicy::default().members(MemberPolicy::own().or(MemberPolicy::owner()));
    let cache = Cache::with_policy(policy);
    cache.apply(&event(EventKind::Ready, &ready_json(BOT)));
    let json = FIXTURE.replace(r#""owner_id": "80351110224678912""#, r#""owner_id": "5""#);
    cache.apply(&event(EventKind::GuildCreate, &json));
    let guild = cache.guild(guild_id()).unwrap();
    cache.apply(&member_add(GUILD, 5, "null"));
    assert!(guild.member(user(5)).is_some(), "the owner");

    let mut metadata = rda_model::guild::Guild::clone(guild.structure().guild().unwrap());
    metadata.owner_id = user(6);
    cache.apply(&DispatchEvent::GuildUpdate(Box::new(metadata)));
    assert_eq!(guild.structure().owner_id(), Some(user(6)));
    assert!(guild.member(user(5)).is_none(), "not the owner any more");
    assert!(guild.member(user(BOT)).is_some());
}

#[test]
fn a_private_thread_the_bot_was_removed_from_goes() {
    let has = |cache: &Cache, id: u64| {
        let guild = cache.guild(guild_id()).unwrap();
        guild.thread(ChannelId::new(id).unwrap()).is_some()
    };
    let removed = |cache: &Cache, id: u64| {
        cache.apply(&event(
            EventKind::ThreadMembersUpdate,
            &thread_members_json(id, &[], &[BOT]),
        ));
    };
    let cache = bot_cache();
    for (id, kind) in [(61, 12), (62, 11)] {
        cache.apply(&event(
            EventKind::ThreadCreate,
            &thread_json(id, kind, true),
        ));
        removed(&cache, id);
    }
    assert!(!has(&cache, 61), "private: no more events come for it");
    assert!(has(&cache, 62), "public: still visible");

    // MANAGE_THREADS sees private threads without joining them.
    let manages = role(GUILD, 3072 | (1 << 34));
    cache.apply(&event(
        EventKind::GuildRoleUpdate,
        &format!(r#"{{"guild_id":"{GUILD}","role":{manages}}}"#),
    ));
    cache.apply(&event(EventKind::ThreadCreate, &thread_json(63, 12, true)));
    removed(&cache, 63);
    assert!(has(&cache, 63));
}
