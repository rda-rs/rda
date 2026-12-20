//! `micro-mem`: the steady-state memory of the cache, counted by the
//! counting global allocator of `rda_bench::measure` (no Valgrind).
//!
//! Each benchmark builds a cache from gateway events inside the counted
//! closure and returns it, so what stays allocated when the closure
//! returns is the cache and nothing else: events are parsed, applied and
//! dropped one by one. The reported `allocations` and `bytes` are the
//! allocations and bytes still live, not the ones made on the way. Every
//! benchmark runs twice and only the second run counts, so lazily
//! initialized statics and thread-local state do not show up.
//!
//! Prints one JSON object per benchmark (`name`, `allocations`, `bytes`,
//! and for some a derived `bytes_per_member` or `bytes_per_message`);
//! `cargo xtask bench-gate` compares `allocations` and `bytes` with the
//! baseline like the allocation counts of `micro-alloc`.

// The results go to standard output for the gate to read.
#![allow(clippy::print_stdout)]

#[allow(dead_code)]
mod fixtures;

use rda_bench::measure::heap;
use rda_cache::{Cache, CachePolicy, MemberPolicy, MessagePolicy};
use rda_model::gateway::{DispatchEvent, EventKind};

use crate::fixtures::{FIRST_MEMBER_ID, GUILD_ID, GuildSize};

/// Guilds of the bot in the member benchmarks.
const GUILDS: usize = 100;
/// Members per guild, one `GUILD_MEMBERS_CHUNK` each.
const MEMBERS_PER_GUILD: usize = 1_000;
/// The structure of each of those guilds: a community server with 20
/// roles, 30 text channels with two overwrites each and 10 emojis. Its
/// members come in a chunk, not with the guild.
const COMMUNITY: GuildSize = GuildSize {
    roles: 20,
    channels: 30,
    members: 0,
    emojis: 10,
    overwrites: 2,
};
/// Text channels of the medium guild the message benchmarks send to.
const MESSAGE_CHANNELS: usize = 50;
/// The per-channel window of the message cache.
const WINDOW: usize = 100;

/// The live heap of a built cache.
#[derive(Clone, Copy, Debug)]
struct Live {
    allocations: u64,
    bytes: u64,
}

/// Parses one event and applies it to `cache`; the event is dropped.
fn apply(cache: &Cache, kind: EventKind, mut data: Vec<u8>) {
    let event = DispatchEvent::from_json(kind, &mut data).expect("a valid fixture");
    cache.apply(&event);
}

/// Runs `build` twice and returns what the cache of the second run keeps
/// allocated.
fn live(build: impl Fn() -> Cache) -> Live {
    let mut last = None;
    for _ in 0..2 {
        let (cache, used) = heap(&build);
        drop(cache);
        last = Some(Live {
            allocations: u64::try_from(used.live_allocations).unwrap_or(0),
            bytes: used.retained(),
        });
    }
    last.expect("two runs")
}

/// A cache that keeps every member.
fn member_cache() -> Cache {
    Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()))
}

/// The bot's guilds, structure only.
fn guilds(cache: &Cache) {
    for index in 0..GUILDS {
        apply(
            cache,
            EventKind::GuildCreate,
            fixtures::numbered_guild_create(index, COMMUNITY),
        );
    }
}

/// A cache that keeps every member and the newest [`WINDOW`] messages of
/// each channel, with the medium guild (100 members, 50 roles, 50
/// channels).
fn message_cache() -> Cache {
    let cache = Cache::with_policy(
        CachePolicy::default()
            .members(MemberPolicy::all())
            .messages(MessagePolicy::lru(WINDOW)),
    );
    apply(
        &cache,
        EventKind::GuildCreate,
        fixtures::guild_create(GUILD_ID, GuildSize::MEDIUM),
    );
    cache
}

/// Sends `per_channel` typical messages to each of the medium guild's
/// first [`MESSAGE_CHANNELS`] channels, round robin, from its members.
fn messages(cache: &Cache, per_channel: usize) {
    let mut id = 1_150_000_000_200_000_000;
    for round in 0..per_channel {
        for channel in 0..MESSAGE_CHANNELS {
            id += 1;
            let author = FIRST_MEMBER_ID + ((round * 7 + channel) % 100) as u64;
            apply(
                cache,
                EventKind::MessageCreate,
                fixtures::typical_message(id, fixtures::CHANNEL_ID + channel as u64, author),
            );
        }
    }
}

/// `(total - base) / entries`, rounded to whole bytes.
fn per_entry(total: Live, base: Live, entries: usize) -> u64 {
    let entries = entries as u64;
    (total.bytes.saturating_sub(base.bytes) + entries / 2) / entries
}

fn main() {
    // 100 community guilds without members.
    let guilds_only = live(|| {
        let cache = member_cache();
        guilds(&cache);
        cache
    });
    // The same guilds with 1,000 members each (100,000 members of
    // 100,000 different users).
    let with_members = live(|| {
        let cache = member_cache();
        guilds(&cache);
        for index in 0..GUILDS {
            apply(
                &cache,
                EventKind::GuildMembersChunk,
                fixtures::members_chunk(index, COMMUNITY, MEMBERS_PER_GUILD),
            );
        }
        cache
    });
    // The medium guild with the message cache on and no message yet: the
    // message store's fixed cost.
    let no_messages = live(message_cache);
    // A full window: 100 typical messages in each of 50 channels.
    let full_window = live(|| {
        let cache = message_cache();
        messages(&cache, WINDOW);
        cache
    });
    // Three windows' worth sent: the oldest two thirds were evicted, the
    // cache holds the same 5,000 messages' worth.
    let after_eviction = live(|| {
        let cache = message_cache();
        messages(&cache, 3 * WINDOW);
        cache
    });

    let members = GUILDS * MEMBERS_PER_GUILD;
    let window = MESSAGE_CHANNELS * WINDOW;
    let reports = [
        ("cache::guilds_100", guilds_only, None),
        (
            "cache::guilds_100_members_1k",
            with_members,
            Some((
                "bytes_per_member",
                per_entry(with_members, guilds_only, members),
            )),
        ),
        ("cache::messages_none", no_messages, None),
        (
            "cache::messages_window_50x100",
            full_window,
            Some((
                "bytes_per_message",
                per_entry(full_window, no_messages, window),
            )),
        ),
        (
            "cache::messages_window_after_eviction",
            after_eviction,
            Some((
                "bytes_per_message",
                per_entry(after_eviction, no_messages, window),
            )),
        ),
    ];
    for (name, used, derived) in reports {
        let mut line = serde_json::json!({
            "name": format!("micro_mem::{name}"),
            "allocations": used.allocations,
            "bytes": used.bytes,
        });
        if let Some((key, value)) = derived {
            line[key] = value.into();
        }
        println!("{line}");
    }
}
