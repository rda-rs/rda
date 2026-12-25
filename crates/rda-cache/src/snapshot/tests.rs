use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::id::{ChannelId, GuildId, UserId};

use super::*;
use crate::{CachePolicy, MemberPolicy};

const GUILD: u64 = 197_038_439_483_310_086;
const TEXT: u64 = 41_771_983_423_143_937;
const THREAD: u64 = 41_771_983_423_143_939;
const MEMBER: u64 = 80_351_110_224_678_912;
const FIXTURE: &str = include_str!("../../../rda-model/tests/fixtures/guild_create.json");

fn event(kind: EventKind, json: &str) -> DispatchEvent {
    DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
}

fn policy() -> CachePolicy {
    CachePolicy::default()
        .members(MemberPolicy::all())
        .voice_states(true)
}

fn role(id: u64) -> String {
    format!(
        r#"{{"id":"{id}","name":"r{id}","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":0,"permissions":"3072","managed":false,"mentionable":false,"flags":0}}"#
    )
}

/// The fixture guild under `id`, with a role.
fn guild_create(id: u64) -> DispatchEvent {
    let json = FIXTURE
        .replacen(
            "\n  \"roles\": [],",
            &format!("\n  \"roles\": [{}],", role(id)),
            1,
        )
        .replace(&GUILD.to_string(), &id.to_string());
    event(EventKind::GuildCreate, &json)
}

fn filled() -> Cache {
    let cache = Cache::with_policy(policy());
    cache.apply_at(&guild_create(GUILD), EventPosition::new(1, 5));
    cache
}

#[test]
fn a_restored_cache_has_the_guild_as_it_was() {
    let cache = filled();
    let bytes = cache.snapshot(0, 1).encode();
    assert_eq!(&bytes[..8], b"RDACACHE");

    let restored = Cache::with_policy(policy());
    let report = restored.restore(&bytes, 0, 1).unwrap();
    assert_eq!((report.guilds, report.members), (1, 1));
    assert_eq!(report.applied, Some(EventPosition::new(1, 5)));
    let guild = restored.guild(GuildId::new(GUILD).unwrap()).unwrap();
    assert_eq!(guild.state(), GuildCacheState::Ready);
    assert_eq!(guild.applied(), Some(EventPosition::new(1, 5)));
    assert_eq!(guild.member_count(), Some(1));
    let (before, after) = (
        cache
            .guild(GuildId::new(GUILD).unwrap())
            .unwrap()
            .structure(),
        guild.structure(),
    );
    assert_eq!(after.guild(), before.guild(), "metadata");
    assert_eq!(after.roles().count(), 1);
    assert_eq!(after.channels().count(), 2);
    assert_eq!(
        after
            .channel(ChannelId::new(TEXT).unwrap())
            .and_then(CachedChannel::visible),
        before
            .channel(ChannelId::new(TEXT).unwrap())
            .and_then(CachedChannel::visible)
    );
    assert!(guild.thread(ChannelId::new(THREAD).unwrap()).is_some());
    let member = guild.member(UserId::new(MEMBER).unwrap()).unwrap();
    assert_eq!(&*member.user().username, "nelly");
    assert_eq!(restored.user_count(), 1, "the user is shared and counted");
    assert!(guild.voice_state(UserId::new(MEMBER).unwrap()).is_some());
    assert!(
        guild.presence(UserId::new(MEMBER).unwrap()).is_none(),
        "never saved"
    );

    // A replayed event the snapshot already contains is a repeat.
    let delete = format!(
        r#"{{"id":"{TEXT}","guild_id":"{GUILD}","name":"c","type":0,"position":0,"permission_overwrites":[],"flags":0}}"#
    );
    assert!(
        restored
            .apply_at(
                &event(EventKind::ChannelDelete, &delete),
                EventPosition::new(1, 5)
            )
            .is_none()
    );
    assert!(
        guild
            .structure()
            .channel(ChannelId::new(TEXT).unwrap())
            .is_some()
    );
    restored.apply_at(
        &event(EventKind::ChannelDelete, &delete),
        EventPosition::new(1, 6),
    );
    assert!(
        guild
            .structure()
            .channel(ChannelId::new(TEXT).unwrap())
            .is_none()
    );
}

#[test]
fn a_snapshot_without_member_counts_restores_the_rest() {
    // As RDA 0.1.0 and 0.1.1 wrote them.
    let cache = filled();
    let id = GuildId::new(GUILD).unwrap();
    cache.guild(id).unwrap().set_member_count(None);
    let restored = Cache::with_policy(policy());
    let report = restored
        .restore(&cache.snapshot(0, 1).encode(), 0, 1)
        .unwrap();
    assert_eq!((report.guilds, report.members), (1, 1));
    assert_eq!(restored.guild(id).unwrap().member_count(), None);
}

#[test]
fn obfuscated_channels_and_other_shards_round_trip() {
    let cache = filled();
    let hidden = format!(
        r#"{{"id":"{TEXT}","guild_id":"{GUILD}","name":"c","type":0,"position":3,"permission_overwrites":[],"flags":131072}}"#
    );
    cache.apply_at(
        &event(EventKind::ChannelUpdate, &hidden),
        EventPosition::new(1, 6),
    );
    // A guild of shard 1 of 2 stays out of shard 0's snapshot.
    let other = (1u64 << 22) | 7;
    cache.apply_at(&guild_create(other), EventPosition::new(1, 7));
    let shard = |id: u64| u32::try_from((id >> 22) % 2).unwrap();
    let ours = shard(GUILD);
    assert_ne!(ours, shard(other));
    let snapshot = cache.snapshot(ours, 2);
    assert_eq!(snapshot.guild_count(), 1);

    let restored = Cache::with_policy(policy());
    restored.restore(&snapshot.encode(), ours, 2).unwrap();
    let structure = restored
        .guild(GuildId::new(GUILD).unwrap())
        .unwrap()
        .structure();
    let Some(CachedChannel::Obfuscated(channel)) = structure.channel(ChannelId::new(TEXT).unwrap())
    else {
        panic!("expected an obfuscated channel");
    };
    assert_eq!(channel.position, 3);
    assert!(restored.guild(GuildId::new(other).unwrap()).is_none());
}

#[test]
fn damaged_or_foreign_snapshots_are_refused_whole() {
    let bytes = filled().snapshot(0, 1).encode();
    let restored = Cache::with_policy(policy());
    let mut damaged = bytes.clone();
    let last = damaged.len() - 1;
    damaged[last] ^= 0x55;
    assert_eq!(
        restored.restore(&damaged, 0, 1),
        Err(SnapshotError::Checksum)
    );
    assert_eq!(
        restored.restore(&bytes, 0, 2),
        Err(SnapshotError::WrongShard { shard: 0, total: 1 })
    );
    let mut newer = bytes.clone();
    newer[8] = 99;
    assert!(matches!(
        restored.restore(&newer, 0, 1),
        Err(SnapshotError::UnknownFormat(_))
    ));
    assert!(matches!(
        restored.restore(&bytes[..bytes.len() / 2], 0, 1),
        Err(SnapshotError::Checksum)
    ));
    assert_eq!(restored.guild_count(), 0, "nothing loaded");
}

#[test]
fn a_damaged_body_length_is_refused_without_allocating_it() {
    let bytes = filled().snapshot(0, 1).encode();
    let restored = Cache::with_policy(policy());
    // The body length sits after magic, version, codec, scope, shard and
    // total, outside the checksum.
    let at = 8 + 2 + 1 + 1 + 4 + 4;
    for len in [1u64 << 40, u64::MAX >> 1] {
        let mut damaged = bytes.clone();
        damaged[at..at + 8].copy_from_slice(&len.to_le_bytes());
        assert!(
            matches!(
                restored.restore(&damaged, 0, 1),
                Err(SnapshotError::Corrupt(_))
            ),
            "length {len}"
        );
    }
    assert_eq!(restored.guild_count(), 0, "nothing loaded");
}

#[test]
fn damaged_counts_inside_the_body_are_refused() {
    let restored = Cache::with_policy(policy());
    // A guild count as large as the rest of the body, which holds no guild.
    let mut body = format::Writer::default();
    body.u64(1);
    body.u32(4096);
    body.0.extend_from_slice(&[0; 4096]);
    let sealed = format::seal(&body.0, format::SCOPE_SHARD, 0, 1);
    assert!(matches!(
        restored.restore(&sealed, 0, 1),
        Err(SnapshotError::Corrupt(_))
    ));
    assert_eq!(restored.guild_count(), 0, "nothing loaded");
}

#[test]
fn partition_snapshots_hold_the_selected_guilds_and_their_positions() {
    let cache = filled();
    let other = (1u64 << 22) | 7;
    cache.apply_at(&guild_create(other), EventPosition::new(1, 7));
    let snapshot = cache.snapshot_partition(3, 8, |guild| guild.get() == GUILD);
    assert_eq!(snapshot.guild_count(), 1);
    let bytes = snapshot.encode();

    let restored = Cache::with_policy(policy());
    // A shard snapshot is not a partition snapshot, and the other way round.
    assert!(matches!(
        restored.restore(&bytes, 3, 8),
        Err(SnapshotError::UnknownFormat(_))
    ));
    assert!(matches!(
        restored.restore_partition(&cache.snapshot(0, 1).encode(), 0, 1),
        Err(SnapshotError::UnknownFormat(_))
    ));
    assert_eq!(
        restored.restore_partition(&bytes, 4, 8),
        Err(SnapshotError::WrongPartition {
            partition: 3,
            partitions: 8
        })
    );
    let report = restored.restore_partition(&bytes, 3, 8).unwrap();
    assert_eq!(report.guilds, 1);
    let guild = restored.guild(GuildId::new(GUILD).unwrap()).unwrap();
    assert_eq!(guild.applied(), Some(EventPosition::new(1, 5)));
    assert_eq!(guild.structure().roles().count(), 1);
    assert!(restored.guild(GuildId::new(other).unwrap()).is_none());
    assert_eq!(restored.current_user_id(), cache.current_user_id());

    assert_eq!(restored.remove_guilds(|guild| guild.get() == GUILD), 1);
    assert_eq!(restored.guild_count(), 0);
    assert_eq!(restored.user_count(), 0, "the members' users went with it");
}

#[test]
fn a_shard_guild_list_prunes_and_adds_only_the_selected_guilds() {
    let cache = Cache::with_policy(policy());
    // Shard 0 of 1: every guild belongs to it.
    let (kept, gone, foreign, new) = (GUILD, GUILD + 1, GUILD + 2, GUILD + 3);
    for id in [kept, gone, foreign] {
        cache.apply_at(&guild_create(id), EventPosition::new(1, 1));
    }
    // Applied after the list: newer than it, so untouched.
    let later = GUILD + 4;
    cache.apply_at(&guild_create(later), EventPosition::new(9, 0));
    let selected = |guild: GuildId| guild.get() != foreign;
    let listed = [kept, new, foreign].map(|id| GuildId::new(id).unwrap());
    cache.sync_shard_guilds(
        UserId::new(MEMBER).unwrap(),
        (0, 1),
        &listed,
        Some(EventPosition::new(5, 0)),
        selected,
    );
    let state = |id: u64| {
        cache
            .guild(GuildId::new(id).unwrap())
            .map(|guild| guild.state())
    };
    assert_eq!(state(kept), Some(GuildCacheState::Stale));
    assert_eq!(state(gone), None, "selected and not listed: removed");
    assert_eq!(state(new), Some(GuildCacheState::Loading));
    assert_eq!(
        state(foreign),
        Some(GuildCacheState::Ready),
        "not selected: untouched"
    );
    assert_eq!(
        state(later),
        Some(GuildCacheState::Ready),
        "newer than the list"
    );
    assert_eq!(cache.current_user_id(), UserId::new(MEMBER));
}

/// The bytes of `cache`'s snapshot as a version without the policy in it
/// wrote them.
fn without_policy(cache: &Cache) -> Vec<u8> {
    let mut snapshot = cache.snapshot(0, 1);
    snapshot.kept = None;
    snapshot.encode()
}

#[test]
fn a_snapshot_that_lacks_what_the_policy_now_keeps_is_refused() {
    let refused = |old: CachePolicy, new: CachePolicy| {
        let cache = Cache::with_policy(old);
        cache.apply_at(&guild_create(GUILD), EventPosition::new(1, 5));
        let bytes = cache.snapshot(0, 1).encode();
        let restored = Cache::with_policy(new);
        match restored.restore(&bytes, 0, 1) {
            Ok(_) => false,
            Err(SnapshotError::OtherPolicy) => {
                assert_eq!(restored.guild_count(), 0, "nothing was loaded");
                true
            }
            Err(error) => panic!("{error}"),
        }
    };
    let base = CachePolicy::default;
    let members = |policy: MemberPolicy| base().members(policy);
    let named = || MemberPolicy::filter(|member| member.nick.is_some());
    assert!(!refused(base(), base()));
    assert!(refused(base(), base().voice_states(true)));
    assert!(refused(base(), base().soundboard_sounds(true)));
    assert!(refused(base(), members(MemberPolicy::all())));
    assert!(!refused(members(MemberPolicy::all()), base()));
    assert!(!refused(policy(), members(named())), "all covers a filter");
    assert!(refused(members(named()), members(MemberPolicy::all())));
    assert!(!refused(members(named()), members(named())), "unchanged");
    let owners = || MemberPolicy::own().or(MemberPolicy::owner());
    assert!(refused(base(), members(owners())));
    assert!(!refused(members(owners()), members(MemberPolicy::owner())));
    // Snapshots never hold these, and a new session does not bring them.
    assert!(!refused(base(), base().bans(true).automod_rules(true)));
}

#[test]
fn a_snapshot_of_an_earlier_version_loads() {
    let bytes = without_policy(&filled());
    let restored = Cache::with_policy(policy());
    assert_eq!(restored.restore(&bytes, 0, 1).unwrap().guilds, 1);
    let guild = restored.guild(GuildId::new(GUILD).unwrap()).unwrap();
    assert_eq!(guild.member_count(), Some(1));
}

#[test]
fn a_restore_leaves_out_what_the_policy_no_longer_keeps() {
    let cache = Cache::with_policy(policy().soundboard_sounds(true));
    cache.apply_at(&guild_create(GUILD), EventPosition::new(1, 5));
    let sound = format!(
        r#"{{"name":"s","sound_id":"9","volume":1.0,"emoji_id":null,"emoji_name":null,"guild_id":"{GUILD}","available":true}}"#
    );
    cache.apply(&event(EventKind::GuildSoundboardSoundCreate, &sound));
    let guild = cache.guild(GuildId::new(GUILD).unwrap()).unwrap();
    assert_eq!(guild.structure().soundboard_sounds().count(), 1);

    let restored = Cache::new();
    let report = restored
        .restore(&cache.snapshot(0, 1).encode(), 0, 1)
        .unwrap();
    assert_eq!((report.guilds, report.members), (1, 0));
    let guild = restored.guild(GuildId::new(GUILD).unwrap()).unwrap();
    assert!(guild.members().is_empty());
    assert_eq!(restored.user_count(), 0);
    assert!(guild.voice_states().is_empty());
    assert_eq!(guild.structure().soundboard_sounds().count(), 0);
}

/// Prints the size and timing of a snapshot of 2,000 guilds with 50 members
/// each. Run with `--ignored --nocapture`, ideally with `--release`.
#[test]
#[ignore = "measurement"]
// Measures real elapsed time; nothing in the cache depends on it.
#[allow(clippy::disallowed_methods, clippy::print_stdout)]
fn measure_a_large_snapshot() {
    use std::time::Instant;

    let cache = Cache::with_policy(policy());
    for guild in 0..2_000u64 {
        let id = (guild + 1) << 22;
        let members: Vec<String> = (0..50u64)
            .map(|member| {
                format!(
                    r#"{{"user": {{"id": "{}", "username": "user{member}", "discriminator": "0", "avatar": null, "global_name": null}},
                    "roles": ["{id}"], "joined_at": "2026-01-02T03:04:05.678+00:00", "deaf": false, "mute": false, "flags": 0}}"#,
                    guild * 100 + member + 1
                )
            })
            .collect();
        let json = FIXTURE
            .replacen(
                "\n  \"roles\": [],",
                &format!("\n  \"roles\": [{}],", role(GUILD)),
                1,
            )
            .replace(&GUILD.to_string(), &id.to_string())
            .replacen(
                "\"members\": [",
                &format!("\"members\": [{},", members.join(",")),
                1,
            );
        cache.apply_at(
            &event(EventKind::GuildCreate, &json),
            EventPosition::new(1, guild + 1),
        );
    }
    let start = Instant::now();
    let snapshot = cache.snapshot(0, 1);
    let cut = start.elapsed();
    let bytes = snapshot.encode();
    let encoded = start.elapsed();
    let restored = Cache::with_policy(policy());
    let start = Instant::now();
    let report = restored.restore(&bytes, 0, 1).unwrap();
    let loaded = start.elapsed();
    println!(
        "{} guilds, {} members: {} bytes; cut {cut:?}, cut+encode {encoded:?}, restore {loaded:?}",
        report.guilds,
        report.members,
        bytes.len()
    );
}

/// The bodies of a snapshot of [`one_of_each`]: as RDA 0.1.1 wrote it, and
/// as it is written today, with what the policy kept and the member count
/// at the end of the guild's JSON.
///
/// A bot that is updated resumes its sessions with the snapshot of the
/// version before, so the first file is never edited. When the second one
/// no longer matches, keep it too if it was released, and see to it that
/// both are read.
const RELEASED: &[u8] = include_bytes!("fixtures/body-0.1.1.bin");
const TODAY: &[u8] = include_bytes!("fixtures/body.bin");

/// The fixture guild with one role, channel, thread, member and voice
/// state: a map with one entry has only one order.
fn one_of_each() -> Cache {
    let start = FIXTURE
        .find(",\n    {\"id\": \"41771983423143938\"")
        .unwrap();
    let end = start + FIXTURE[start..].find("\n  ],").unwrap();
    let json = [&FIXTURE[..start], &FIXTURE[end..]].concat().replacen(
        "\n  \"roles\": [],",
        &format!("\n  \"roles\": [{}],", role(GUILD)),
        1,
    );
    let cache = Cache::with_policy(policy());
    cache.apply_at(
        &event(EventKind::GuildCreate, &json),
        EventPosition::new(1, 5),
    );
    cache
}

#[test]
fn snapshots_of_the_released_version_are_restored() {
    let expected = one_of_each();
    let expected = expected.guild(GuildId::new(GUILD).unwrap()).unwrap();
    for (body, members) in [(RELEASED, None), (TODAY, Some(1))] {
        let bytes = format::seal(body, format::SCOPE_SHARD, 0, 1);
        let restored = Cache::with_policy(policy());
        let report = restored.restore(&bytes, 0, 1).unwrap();
        assert_eq!((report.guilds, report.members), (1, 1));
        assert_eq!(report.applied, Some(EventPosition::new(1, 5)));
        let guild = restored.guild(GuildId::new(GUILD).unwrap()).unwrap();
        assert_eq!(guild.state(), GuildCacheState::Ready);
        assert_eq!(guild.member_count(), members);
        let (before, after) = (expected.structure(), guild.structure());
        assert_eq!(after.guild(), before.guild());
        assert_eq!(after.roles().count(), 1);
        let text = ChannelId::new(TEXT).unwrap();
        assert_eq!(
            after.channel(text).and_then(CachedChannel::visible),
            before.channel(text).and_then(CachedChannel::visible)
        );
        assert!(guild.thread(ChannelId::new(THREAD).unwrap()).is_some());
        let member = guild.member(UserId::new(MEMBER).unwrap()).unwrap();
        assert_eq!(&*member.user().username, "nelly");
        assert!(guild.voice_state(UserId::new(MEMBER).unwrap()).is_some());
    }
}

#[test]
fn a_snapshot_is_written_in_the_known_form() {
    let bytes = one_of_each().snapshot(0, 1).encode();
    let body = format::open(&bytes, format::SCOPE_SHARD, 0, 1).unwrap();
    // As text first: a failure then shows what differs.
    assert_eq!(
        String::from_utf8_lossy(&body),
        String::from_utf8_lossy(TODAY)
    );
    assert_eq!(body, TODAY);

    // Nothing else changed since 0.1.1.
    let mut old = one_of_each().snapshot(0, 1);
    old.kept = None;
    old.guilds[0].member_count = None;
    let body = format::open(&old.encode(), format::SCOPE_SHARD, 0, 1).unwrap();
    assert_eq!(body, RELEASED);
}

#[test]
fn the_frame_of_a_snapshot_stays_the_same() {
    // An empty snapshot of shard 1 of 4, as RDA 0.1.1 wrote it: header,
    // checksum and an uncompressed body.
    const EMPTY: &[u8] = b"\
        RDACACHE\
        \x01\0\0\0\
        \x01\0\0\0\x04\0\0\0\
        \x10\0\0\0\0\0\0\0\
        ed\xff`\xb9\x1f \x88\
        \0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
    assert_eq!(Cache::new().snapshot(1, 4).encode(), EMPTY);
    assert_eq!(Cache::new().restore(EMPTY, 1, 4).unwrap().guilds, 0);

    // A compressed body is a plain LZ4 block. This one, `abc` two hundred
    // times, was made with the reference implementation of LZ4.
    const COMPRESSED: &[u8] = b"\
        RDACACHE\
        \x01\0\x01\0\
        \x01\0\0\0\x04\0\0\0\
        X\x02\0\0\0\0\0\x00\
        1\xca'\x1f|\xb7\xe9\x9c\
        ?abc\x03\0\xff\xff?Pbcabc";
    let body = format::open(COMPRESSED, format::SCOPE_SHARD, 1, 4).unwrap();
    assert_eq!(body, b"abc".repeat(200));
}

/// Everything a snapshot keeps of the fixture guild, in a fixed order.
fn contents(cache: &Cache) -> String {
    let guild = cache.guild(GuildId::new(GUILD).unwrap()).unwrap();
    let structure = guild.structure();
    let mut lines: Vec<String> = structure
        .roles()
        .map(|role| format!("{role:?}"))
        .chain(structure.channels().map(|channel| format!("{channel:?}")))
        .chain(guild.threads().iter().map(|thread| format!("{thread:?}")))
        .chain(guild.members().iter().map(|member| format!("{member:?}")))
        .chain(
            guild
                .voice_states()
                .iter()
                .map(|state| format!("{state:?}")),
        )
        .collect();
    lines.sort_unstable();
    lines.push(format!(
        "{:?} members {:?} users {} at {:?}",
        structure.guild(),
        guild.member_count(),
        cache.user_count(),
        guild.applied(),
    ));
    lines.join("\n")
}

/// What Discord could send after the guild itself, from random `steps`:
/// something new is created, something known is changed or deleted.
fn story(steps: &[(u8, u8, bool)]) -> Vec<DispatchEvent> {
    let mut known = std::collections::HashSet::new();
    let mut events = Vec::new();
    for (number, &(what, which, delete)) in steps.iter().enumerate() {
        let id = 1000 + u64::from(what) * 10 + u64::from(which);
        let known_before = known.contains(&id);
        let name = format!("n{number}");
        let delete = delete && known_before;
        if delete {
            known.remove(&id);
        } else {
            known.insert(id);
        }
        let user = format!(
            r#"{{"id":"{id}","username":"u{which}","discriminator":"0","global_name":null,"avatar":null}}"#
        );
        let pick = |create, update, remove| match (delete, known_before) {
            (true, _) => remove,
            (false, true) => update,
            (false, false) => create,
        };
        let (kind, json) = match what {
            0 => (
                pick(
                    EventKind::GuildRoleCreate,
                    EventKind::GuildRoleUpdate,
                    EventKind::GuildRoleDelete,
                ),
                if delete {
                    format!(r#"{{"guild_id":"{GUILD}","role_id":"{id}"}}"#)
                } else {
                    let role = role(id).replace(&format!("r{id}"), &name);
                    format!(r#"{{"guild_id":"{GUILD}","role":{role}}}"#)
                },
            ),
            1 => (
                pick(
                    EventKind::ChannelCreate,
                    EventKind::ChannelUpdate,
                    EventKind::ChannelDelete,
                ),
                format!(
                    r#"{{"id":"{id}","guild_id":"{GUILD}","name":"{name}","type":0,"position":{number},"permission_overwrites":[],"flags":0}}"#
                ),
            ),
            2 => (
                pick(
                    EventKind::GuildMemberAdd,
                    EventKind::GuildMemberUpdate,
                    EventKind::GuildMemberRemove,
                ),
                if delete {
                    format!(r#"{{"guild_id":"{GUILD}","user":{user}}}"#)
                } else {
                    format!(
                        r#"{{"guild_id":"{GUILD}","roles":["1000"],"user":{user},"nick":"{name}","avatar":null,"premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,"deaf":false,"mute":false,"flags":0}}"#
                    )
                },
            ),
            _ => (
                pick(
                    EventKind::ThreadCreate,
                    EventKind::ThreadUpdate,
                    EventKind::ThreadDelete,
                ),
                if delete {
                    format!(
                        r#"{{"id":"{id}","guild_id":"{GUILD}","parent_id":"{TEXT}","type":11}}"#
                    )
                } else {
                    format!(
                        r#"{{"id":"{id}","guild_id":"{GUILD}","parent_id":"{TEXT}","owner_id":"5","name":"{name}","type":11,"last_message_id":null,"rate_limit_per_user":0,"message_count":0,"member_count":1,"total_message_sent":0,"flags":0,"thread_metadata":{{"archived":false,"auto_archive_duration":1440,"archive_timestamp":"2026-01-02T03:04:05.678+00:00","locked":false}}}}"#
                    )
                },
            ),
        };
        events.push(event(kind, &json));
    }
    events
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig {
        cases: 300,
        failure_persistence: None,
        ..Default::default()
    })]

    #[test]
    fn a_restart_at_any_event_ends_with_the_same_cache(
        steps in proptest::collection::vec((0u8..4, 0u8..3, proptest::bool::weighted(0.3)), 1..40),
        cut in proptest::prelude::any::<proptest::sample::Index>(),
        again in proptest::prelude::any::<proptest::sample::Index>(),
    ) {
        let events = story(&steps);
        let at = |index: usize| EventPosition::new(1, 6 + index as u64);
        let cut = cut.index(events.len() + 1);
        // The snapshot may be newer than the event the session resumes at.
        let resumed = again.index(cut + 1);

        let old = filled();
        for (index, event) in events[..cut].iter().enumerate() {
            old.apply_at(event, at(index));
        }
        let new = Cache::with_policy(policy());
        new.restore(&old.snapshot(0, 1).encode(), 0, 1).unwrap();
        proptest::prop_assert_eq!(contents(&new), contents(&old), "right after the restart");
        for (index, event) in events.iter().enumerate().skip(resumed) {
            new.apply_at(event, at(index));
        }
        for (index, event) in events.iter().enumerate().skip(cut) {
            old.apply_at(event, at(index));
        }
        proptest::prop_assert_eq!(contents(&new), contents(&old));
    }
}
