//! Which partition orders an event.
//!
//! A broker splits the event stream into a fixed number of partitions.
//! Events of one partition are consumed in order by one consumer at a time,
//! so everything that must stay ordered has to land in the same partition:
//! all events of a guild go by its ID, direct-message events by their
//! channel, and events with neither (`READY`, `RESUMED`, `USER_UPDATE`,
//! entitlements without a guild) by the shard that received them.
//!
//! The mapping is a fixed hash of the key modulo the partition count. It
//! must not change between versions, or a rolling upgrade would split a
//! guild over two partitions; the tests pin it.
//!
//! Every process of a bot has to use the same partition count: a worker with
//! a lower one would never read the partitions above it, and the events there
//! would be lost without a word. So the gateway processes record their count
//! in the broker, and every process compares its own with it
//! ([`check_count`]).

use std::time::Duration;

use rda_model::id::{ChannelId, GuildId};
use rda_store::StoreError;
use serde::Deserialize;

use crate::shard::peek::peek;

/// The partition count a broker uses unless configured otherwise.
pub const DEFAULT_PARTITIONS: u32 = 256;

/// How long the partition count a gateway process recorded counts. While it
/// runs, it records the count again every third of this time; so once every
/// gateway process has been stopped for this long, they can start with another
/// count.
pub const COUNT_TTL: Duration = Duration::from_secs(60);

/// Compares the partition count `own` of a process with the one the gateway
/// processes of the bot `recorded`. With none recorded (no gateway process
/// runs, or only ones of a release that did not record it) every count is
/// accepted.
///
/// # Errors
///
/// [`StoreError`] (`Invalid`) when they differ; the message says where to set
/// the count.
pub fn check_count(own: u32, recorded: Option<u32>) -> Result<(), StoreError> {
    match recorded {
        Some(count) if count != own => Err(StoreError::invalid(format!(
            "this process splits the events into {own} partitions, but the gateway proxies of \
             this bot use {count}, so events would be lost: give every gateway proxy \
             (`--partitions`) and every worker (`.partitions(..)`) the same number. To change the \
             number of a running bot, stop all its gateway proxies for {} seconds first",
            COUNT_TTL.as_secs()
        ))),
        _ => Ok(()),
    }
}

/// What an event is ordered by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PartitionKey {
    /// A guild's events.
    Guild(GuildId),
    /// A channel outside guilds (direct messages).
    Channel(ChannelId),
    /// Events of a shard that belong to no guild or channel.
    Shard(u32),
}

impl PartitionKey {
    /// The key of the dispatch frame `frame` (a whole gateway message)
    /// received by `shard`.
    ///
    /// Reads `d.guild_id`, then `d.channel_id`; for `GUILD_CREATE`,
    /// `GUILD_UPDATE` and `GUILD_DELETE`, whose payload is the guild
    /// itself, `d.id`. A frame without either, or one that does not parse,
    /// is keyed by its shard.
    pub fn of(shard: u32, frame: &[u8]) -> Self {
        let Ok(envelope) = peek(frame) else {
            return Self::Shard(shard);
        };
        let Some(data) = envelope.data(frame) else {
            return Self::Shard(shard);
        };
        // discord: developers/events/gateway-events.mdx, "Guild Create", "Guild
        // Update" and "Guild Delete": `d` is the guild (or an unavailable
        // guild), so its `id` is the guild ID.
        let is_guild = matches!(
            envelope.event_name(frame),
            Some(b"GUILD_CREATE" | b"GUILD_UPDATE" | b"GUILD_DELETE")
        );
        let Ok(ids) = serde_json::from_slice::<Ids<'_>>(data) else {
            return Self::Shard(shard);
        };
        if is_guild && let Some(id) = ids.id.and_then(|id| id.parse().ok()) {
            return Self::Guild(id);
        }
        if let Some(id) = ids.guild_id.and_then(|id| id.parse().ok()) {
            return Self::Guild(id);
        }
        if let Some(id) = ids.channel_id.and_then(|id| id.parse().ok()) {
            return Self::Channel(id);
        }
        Self::Shard(shard)
    }

    /// The partition of this key among `partitions` (at least 1).
    pub fn partition(self, partitions: u32) -> u32 {
        let value = match self {
            Self::Guild(id) => id.get(),
            // Distinct from guild IDs, so a DM channel and a guild with the
            // same number need not collide.
            Self::Channel(id) => id.get() ^ 0x5bd1_e995_c3a5_c85c,
            Self::Shard(number) => u64::from(number) ^ 0x9e37_79b9_7f4a_7c15,
        };
        u32::try_from(mix(value) % u64::from(partitions.max(1))).unwrap_or(0)
    }
}

/// The top-level IDs of a payload; every other field is skipped.
#[derive(Deserialize)]
struct Ids<'a> {
    #[serde(default, borrow)]
    id: Option<&'a str>,
    #[serde(default, borrow)]
    guild_id: Option<&'a str>,
    #[serde(default, borrow)]
    channel_id: Option<&'a str>,
}

/// The splitmix64 finalizer: spreads snowflakes, whose low bits are a
/// counter and a worker ID, evenly over the partitions.
fn mix(mut value: u64) -> u64 {
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guild(id: u64) -> PartitionKey {
        PartitionKey::Guild(GuildId::new(id).unwrap())
    }

    fn channel(id: u64) -> PartitionKey {
        PartitionKey::Channel(ChannelId::new(id).unwrap())
    }

    fn frame(t: &str, d: &str) -> Vec<u8> {
        format!(r#"{{"op":0,"s":1,"t":"{t}","d":{d}}}"#).into_bytes()
    }

    #[test]
    fn events_are_keyed_by_guild_then_channel_then_shard() {
        let key = |t, d| PartitionKey::of(4, &frame(t, d));
        assert_eq!(
            key(
                "MESSAGE_CREATE",
                r#"{"id":"9","channel_id":"2","guild_id":"1"}"#
            ),
            guild(1)
        );
        assert_eq!(
            key(
                "GUILD_CREATE",
                r#"{"id":"7","name":"g","channels":[{"id":"8","guild_id":"6"}]}"#
            ),
            guild(7)
        );
        assert_eq!(
            key("GUILD_DELETE", r#"{"id":"7","unavailable":true}"#),
            guild(7)
        );
        assert_eq!(
            key(
                "MESSAGE_CREATE",
                r#"{"id":"9","channel_id":"2","guild_id":null}"#
            ),
            channel(2)
        );
        assert_eq!(
            key("READY", r#"{"v":10,"user":{"id":"3"}}"#),
            PartitionKey::Shard(4)
        );
        assert_eq!(key("RESUMED", "null"), PartitionKey::Shard(4));
        assert_eq!(PartitionKey::of(4, b"not json"), PartitionKey::Shard(4));
    }

    #[test]
    fn the_partition_mapping_is_stable() {
        // Pinned: changing these splits guilds across a rolling upgrade.
        assert_eq!(guild(81_384_788_765_712_384).partition(256), 253);
        assert_eq!(channel(81_384_788_765_712_384).partition(256), 141);
        assert_eq!(PartitionKey::Shard(0).partition(256), 175);
        assert_eq!(guild(1).partition(1), 0);
        assert_eq!(guild(1).partition(0), 0);
        // Spread: consecutive snowflakes do not pile into a few partitions.
        let mut used = std::collections::HashSet::new();
        for n in 0..1024u64 {
            used.insert(guild((n << 22) | 1).partition(64));
        }
        assert_eq!(used.len(), 64);
    }
}
