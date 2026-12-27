//! `micro-cache`: instruction counts of the cache's hot operations under
//! Valgrind's Callgrind (with gungraun): member insert, update and
//! delete, the shared user entries' reference counting, storing messages,
//! the copy-on-write rebuild of a guild's structure, snapshots, permission
//! computation and the lookups handlers make (by ID, by name, role
//! hierarchy).
//!
//! Linux only (Valgrind); elsewhere this builds to a stub. Run it through
//! the gate, `cargo xtask bench-gate` (see `benches/README.md`).

#[cfg(target_os = "linux")]
#[allow(dead_code)]
mod fixtures;

#[cfg(target_os = "linux")]
mod linux {
    use std::hint::black_box;
    use std::sync::Arc;

    use gungraun::{library_benchmark, library_benchmark_group};
    use rda_base::time::Wall;
    use rda_cache::snapshot::CacheSnapshot;
    use rda_cache::{
        Cache, CacheEvent, CachePolicy, CachedChannel, CachedMember, MemberPolicy, MessagePolicy,
    };
    use rda_model::gateway::{DispatchEvent, EventKind};
    use rda_model::id::{ChannelId, GuildId, UserId};
    use rda_model::permissions::ChannelPermissions;

    use crate::fixtures::{self, CHANNEL_ID, FIRST_MEMBER_ID, GUILD_ID, GuildSize, OTHER_GUILD_ID};

    /// A user that is in no guild yet.
    const NEW_USER: u64 = FIRST_MEMBER_ID + 10_000;

    fn parse(kind: EventKind, mut data: Vec<u8>) -> DispatchEvent {
        DispatchEvent::from_json(kind, &mut data).expect("a valid fixture")
    }

    /// A cache that keeps every member, with a medium guild (100 members,
    /// 50 roles, 50 channels) and a small one; the small guild's 10 members
    /// are members of the medium guild too, so their users are shared.
    fn cache() -> Cache {
        let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
        cache.apply(&parse(
            EventKind::GuildCreate,
            fixtures::guild_create(GUILD_ID, GuildSize::MEDIUM),
        ));
        cache.apply(&parse(
            EventKind::GuildCreate,
            fixtures::guild_create(OTHER_GUILD_ID, GuildSize::SMALL),
        ));
        cache
    }

    fn with_event(event: DispatchEvent) -> (Cache, DispatchEvent) {
        (cache(), event)
    }

    fn member_add_new_user() -> (Cache, DispatchEvent) {
        with_event(parse(
            EventKind::GuildMemberAdd,
            fixtures::member_add(GUILD_ID, NEW_USER),
        ))
    }

    fn member_update() -> (Cache, DispatchEvent) {
        with_event(parse(
            EventKind::GuildMemberUpdate,
            fixtures::member_update(GUILD_ID, FIRST_MEMBER_ID + 40),
        ))
    }

    /// The member's user is in no other guild, so its entry is dropped.
    fn member_remove_last_guild() -> (Cache, DispatchEvent) {
        with_event(parse(
            EventKind::GuildMemberRemove,
            fixtures::member_remove(GUILD_ID, FIRST_MEMBER_ID + 60),
        ))
    }

    /// The user is already cached through the medium guild: the entry is
    /// shared and only its reference count changes.
    fn member_add_shared_user() -> (Cache, DispatchEvent) {
        with_event(parse(
            EventKind::GuildMemberAdd,
            fixtures::member_add(OTHER_GUILD_ID, FIRST_MEMBER_ID + 50),
        ))
    }

    /// The user stays cached through the medium guild.
    fn member_remove_shared_user() -> (Cache, DispatchEvent) {
        with_event(parse(
            EventKind::GuildMemberRemove,
            fixtures::member_remove(OTHER_GUILD_ID, FIRST_MEMBER_ID + 3),
        ))
    }

    // One member event applied to the cache.
    #[library_benchmark]
    #[bench::insert(args = (), setup = member_add_new_user)]
    #[bench::update(args = (), setup = member_update)]
    #[bench::delete(args = (), setup = member_remove_last_guild)]
    fn member(input: (Cache, DispatchEvent)) -> (Cache, DispatchEvent, Option<CacheEvent>) {
        let (cache, event) = input;
        let applied = cache.apply(black_box(&event));
        (cache, event, applied)
    }

    // A member event whose user is shared with another guild.
    #[library_benchmark]
    #[bench::acquire(args = (), setup = member_add_shared_user)]
    #[bench::release(args = (), setup = member_remove_shared_user)]
    fn user_refcount(input: (Cache, DispatchEvent)) -> (Cache, DispatchEvent, Option<CacheEvent>) {
        let (cache, event) = input;
        let applied = cache.apply(black_box(&event));
        (cache, event, applied)
    }

    /// How many messages the message cache keeps of a channel.
    const WINDOW: u64 = 100;

    /// A cache with the message cache on whose window for the channel is
    /// full, and as many new messages, each of which pushes out the oldest.
    fn messages_into_full_window() -> (Cache, Vec<DispatchEvent>) {
        const FIRST_ID: u64 = 1_150_000_000_200_000_000;
        let cache = Cache::with_policy(
            CachePolicy::default()
                .members(MemberPolicy::all())
                .messages(MessagePolicy::lru(WINDOW as usize)),
        );
        cache.apply(&parse(
            EventKind::GuildCreate,
            fixtures::guild_create(GUILD_ID, GuildSize::MEDIUM),
        ));
        let message = |index: u64| {
            let author = FIRST_MEMBER_ID + index % 100;
            parse(
                EventKind::MessageCreate,
                fixtures::typical_message(FIRST_ID + index, CHANNEL_ID, author),
            )
        };
        for index in 0..WINDOW {
            cache.apply(&message(index));
        }
        (cache, (WINDOW..2 * WINDOW).map(message).collect())
    }

    // 100 messages stored in a channel whose window is full. The place of a
    // message in the store's tables depends on the hasher's seed, which
    // changes the count of a single one by some percent from build to build.
    #[library_benchmark]
    #[bench::window_100(args = (), setup = messages_into_full_window)]
    fn messages(input: (Cache, Vec<DispatchEvent>)) -> (Cache, Vec<DispatchEvent>) {
        let (cache, events) = input;
        for event in &events {
            black_box(cache.apply(black_box(event)));
        }
        (cache, events)
    }

    fn role_update() -> (Cache, DispatchEvent) {
        with_event(parse(
            EventKind::GuildRoleUpdate,
            fixtures::role_update(GUILD_ID, 7),
        ))
    }

    // A role update: the guild's structure (roles and channels) is
    // copied, changed and swapped in.
    #[library_benchmark]
    #[bench::role_update(args = (), setup = role_update)]
    fn structure_rebuild(
        input: (Cache, DispatchEvent),
    ) -> (Cache, DispatchEvent, Option<CacheEvent>) {
        let (cache, event) = input;
        let applied = cache.apply(black_box(&event));
        (cache, event, applied)
    }

    // The snapshot cut of both guilds (copies of their `Arc`s).
    #[library_benchmark]
    #[bench::two_guilds(args = (), setup = cache)]
    fn snapshot_cut(cache: Cache) -> (Cache, CacheSnapshot) {
        let snapshot = cache.snapshot(black_box(0), black_box(1));
        (cache, snapshot)
    }

    fn cut() -> (Cache, CacheSnapshot) {
        let cache = cache();
        let snapshot = cache.snapshot(0, 1);
        (cache, snapshot)
    }

    // The cut serialized and compressed to bytes.
    #[library_benchmark]
    #[bench::two_guilds(args = (), setup = cut)]
    fn snapshot_encode(input: (Cache, CacheSnapshot)) -> (Cache, CacheSnapshot, Vec<u8>) {
        let (cache, snapshot) = input;
        let bytes = black_box(&snapshot).encode();
        (cache, snapshot, bytes)
    }

    /// A cache with the permission guild (50 roles, channels with 20
    /// overwrites), a member with 10 roles and the channel to check.
    fn permission_input() -> (Cache, Arc<CachedMember>, ChannelId) {
        let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
        cache.apply(&parse(
            EventKind::GuildCreate,
            fixtures::guild_create(GUILD_ID, GuildSize::PERMISSIONS),
        ));
        let guild = GuildId::new(GUILD_ID).expect("not zero");
        let user = UserId::new(FIRST_MEMBER_ID + 1).expect("not zero");
        let member = cache.member(guild, user).expect("a cached member");
        assert_eq!(member.roles.len(), 10);
        let channel = ChannelId::new(CHANNEL_ID + 3).expect("not zero");
        // A thread's first read of a structure sets up its bookkeeping
        // once; the benchmarks count the reads after it.
        black_box(cache.guild(guild).expect("a cached guild").structure());
        (cache, member, channel)
    }

    // A member's permissions in a channel: guild lookup, base
    // permissions from 10 of 50 roles, then 20 overwrites.
    #[library_benchmark]
    #[bench::roles_50_overwrites_20(args = (), setup = permission_input)]
    fn permissions(
        input: (Cache, Arc<CachedMember>, ChannelId),
    ) -> (Cache, Arc<CachedMember>, ChannelPermissions) {
        let (cache, member, channel) = input;
        let guild = GuildId::new(GUILD_ID).expect("not zero");
        let permissions = cache.permissions_in(
            black_box(guild),
            &member.view(),
            black_box(channel),
            Wall::from_unix_millis(1_773_500_966_535),
        );
        assert!(matches!(permissions, ChannelPermissions::Known(_)));
        (cache, member, permissions)
    }

    fn guild_id() -> GuildId {
        GuildId::new(GUILD_ID).expect("not zero")
    }

    // A member by ID: the guild, then its member map.
    #[library_benchmark]
    #[bench::medium_guild(args = (), setup = cache)]
    fn member_lookup(cache: Cache) -> (Cache, Option<Arc<CachedMember>>) {
        let user = UserId::new(black_box(FIRST_MEMBER_ID + 40)).expect("not zero");
        let member = cache.member(guild_id(), user);
        assert!(member.is_some());
        (cache, member)
    }

    // A channel by ID alone: the channel index, then the guild's
    // structure.
    #[library_benchmark]
    #[bench::medium_guild(args = (), setup = cache)]
    fn channel_lookup(cache: Cache) -> (Cache, Option<CachedChannel>) {
        let channel = cache.channel(ChannelId::new(black_box(CHANNEL_ID + 7)).expect("not zero"));
        assert!(channel.is_some());
        (cache, channel)
    }

    // A member by name, matched by the last of the three kinds of name
    // (global display name): three passes over the guild's 100 members.
    #[library_benchmark]
    #[bench::global_name_100_members(args = (), setup = cache)]
    fn member_named(cache: Cache) -> (Cache, Option<Arc<CachedMember>>) {
        let guild = cache.guild(guild_id()).expect("a cached guild");
        let member = guild.member_named(black_box("Member 40"));
        assert!(member.is_some());
        (cache, member)
    }

    /// The permission guild and two of its members with 10 roles each.
    fn two_members() -> (Cache, Arc<CachedMember>, Arc<CachedMember>) {
        let (cache, moderator, _) = permission_input();
        let target = cache
            .member(
                guild_id(),
                UserId::new(FIRST_MEMBER_ID + 2).expect("not zero"),
            )
            .expect("a cached member");
        (cache, moderator, target)
    }

    // Whether one member outranks another (the moderation check): the
    // highest of each member's 10 roles among the guild's 50.
    #[library_benchmark]
    #[bench::roles_50(args = (), setup = two_members)]
    fn member_outranks(
        input: (Cache, Arc<CachedMember>, Arc<CachedMember>),
    ) -> (Cache, Arc<CachedMember>, Arc<CachedMember>, bool) {
        let (cache, moderator, target) = input;
        let guild = cache.guild(guild_id()).expect("a cached guild");
        let outranks = guild.structure().member_outranks(
            moderator.user_id,
            black_box(&moderator.roles),
            target.user_id,
            black_box(&target.roles),
        );
        (cache, moderator, target, outranks)
    }

    // The guilds a user shares with the bot: a member lookup in every
    // cached guild (2 here).
    #[library_benchmark]
    #[bench::two_guilds(args = (), setup = cache)]
    fn mutual_guilds(cache: Cache) -> (Cache, Vec<GuildId>) {
        let user = UserId::new(black_box(FIRST_MEMBER_ID + 3)).expect("not zero");
        let guilds = cache.mutual_guilds(user);
        assert_eq!(guilds.len(), 2);
        (cache, guilds)
    }

    library_benchmark_group!(
        name = cache;
        benchmarks = member, user_refcount, messages, structure_rebuild, snapshot_cut, snapshot_encode,
            permissions, member_lookup, channel_lookup, member_named, member_outranks,
            mutual_guilds
    );
}

#[cfg(target_os = "linux")]
use linux::cache;

#[cfg(target_os = "linux")]
gungraun::main!(library_benchmark_groups = cache);

#[cfg(not(target_os = "linux"))]
fn main() {
    // Valgrind runs on Linux only; `cargo xtask bench-gate` runs these
    // benchmarks there (WSL works).
}
