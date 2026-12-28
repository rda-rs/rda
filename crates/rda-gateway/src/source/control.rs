//! Control envelopes: messages of the publishing process to the consumers
//! that travel in the partitions, ordered with the events, but are not
//! Discord events and never reach the handlers.
//!
//! Not part of the public API: the other crates of RDA use it, and it may
//! change in any release.
//!
//! There is one so far, [`ShardGuilds`]. A shard's `READY` goes to one
//! partition (it names no guild), but it changes the guilds of every
//! partition: guilds it does not list are gone, for example after the bot
//! was removed while the shard was disconnected. The publisher therefore
//! sends, right after `READY`, one [`ShardGuilds`] to *every* partition
//! with the shard's guilds of that partition; the consumer's processing
//! task applies it to the cache (`Cache::sync_shard_guilds`, with the
//! `cache` feature) and drops it. A worker applies `READY` itself only
//! for the bot's user, not for the guild list, which would add every guild
//! of the shard.
//!
//! A control envelope is a dispatch frame whose event name Discord never
//! uses ([`SHARD_GUILDS`]), with sequence number 0 so its deduplication
//! key never equals an event's.

use bytes::Bytes;
use rda_model::id::{GuildId, UserId};
use serde::Deserialize;

use super::partition::PartitionKey;
use crate::shard::peek::peek;

/// The event name of a [`ShardGuilds`] control envelope. Discord's event
/// names have no lowercase letters, so it never collides with one.
pub const SHARD_GUILDS: &str = "rda.shard_guilds";

/// The guilds a new session of a shard has in one partition; see the
/// [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ShardGuilds {
    /// The bot's user ID, from `READY`.
    pub user_id: UserId,
    /// The shard.
    pub shard: u32,
    /// The shard count.
    pub total: u32,
    /// The partition this list is for.
    pub partition: u32,
    /// The partition count.
    pub partitions: u32,
    /// The guilds of the shard in this partition.
    pub guilds: Vec<GuildId>,
}

/// What a `READY` payload says about the guilds.
// discord: discord-api-docs developers/events/gateway-events.mdx, "Ready":
// `user`, `guilds` (unavailable guilds) and `shard` ([shard_id, num_shards]).
#[derive(Deserialize)]
struct Ready<'a> {
    #[serde(borrow)]
    user: IdOnly<'a>,
    #[serde(borrow, default)]
    guilds: Vec<IdOnly<'a>>,
    #[serde(default)]
    shard: Option<[u32; 2]>,
}

#[derive(Deserialize)]
struct IdOnly<'a> {
    #[serde(borrow)]
    id: &'a str,
}

/// The payload as written: IDs as strings, like Discord's.
#[derive(Deserialize, serde::Serialize)]
struct Wire {
    user_id: String,
    shard: [u32; 2],
    partition: [u32; 2],
    guilds: Vec<String>,
}

impl ShardGuilds {
    /// One list per partition (all `partitions` of them, empty ones too)
    /// for the `READY` frame `frame` received by shard `shard` of `total`.
    /// The shard comes from `READY`'s own `shard` field when it has one.
    /// `None` when the frame is not a `READY` that parses.
    pub fn from_ready(frame: &[u8], shard: u32, total: u32, partitions: u32) -> Option<Vec<Self>> {
        let envelope = peek(frame).ok()?;
        if envelope.event_name(frame)? != b"READY" {
            return None;
        }
        let ready: Ready<'_> = serde_json::from_slice(envelope.data(frame)?).ok()?;
        let user_id = ready.user.id.parse().ok()?;
        let [shard, total] = ready.shard.unwrap_or([shard, total]);
        let partitions = partitions.max(1);
        let mut lists: Vec<Self> = (0..partitions)
            .map(|partition| Self {
                user_id,
                shard,
                total,
                partition,
                partitions,
                guilds: Vec::new(),
            })
            .collect();
        for guild in ready.guilds {
            let Ok(id) = guild.id.parse::<GuildId>() else {
                continue;
            };
            let partition = PartitionKey::Guild(id).partition(partitions);
            if let Some(list) = usize::try_from(partition)
                .ok()
                .and_then(|index| lists.get_mut(index))
            {
                list.guilds.push(id);
            }
        }
        Some(lists)
    }

    /// The control frame: a dispatch named [`SHARD_GUILDS`] without a
    /// sequence number.
    pub fn frame(&self) -> Bytes {
        let wire = Wire {
            user_id: self.user_id.to_string(),
            shard: [self.shard, self.total],
            partition: [self.partition, self.partitions],
            guilds: self.guilds.iter().map(GuildId::to_string).collect(),
        };
        let data = serde_json::to_string(&wire).unwrap_or_default();
        Bytes::from(format!(
            r#"{{"op":0,"s":null,"t":"{SHARD_GUILDS}","d":{data}}}"#
        ))
    }

    /// Reads the payload (`d`) of a [`SHARD_GUILDS`] frame; `None` when it
    /// does not parse.
    pub fn from_data(data: &[u8]) -> Option<Self> {
        let wire: Wire = serde_json::from_slice(data).ok()?;
        Some(Self {
            user_id: wire.user_id.parse().ok()?,
            shard: wire.shard[0],
            total: wire.shard[1],
            partition: wire.partition[0],
            partitions: wire.partition[1],
            guilds: wire
                .guilds
                .iter()
                .map(|id| id.parse().ok())
                .collect::<Option<_>>()?,
        })
    }

    /// Whether the guild `guild` belongs to this list's partition.
    pub fn covers(&self, guild: GuildId) -> bool {
        PartitionKey::Guild(guild).partition(self.partitions) == self.partition
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ready_becomes_one_list_per_partition_that_round_trips() {
        let ready = br#"{"op":0,"s":1,"t":"READY","d":{"v":10,"user":{"id":"42","username":"bot"},"session_id":"s","shard":[3,8],"guilds":[{"id":"1","unavailable":true},{"id":"2","unavailable":true},{"id":"3","unavailable":true}]}}"#;
        let lists = ShardGuilds::from_ready(ready, 0, 1, 4).unwrap();
        assert_eq!(lists.len(), 4);
        let mut all: Vec<u64> = lists
            .iter()
            .flat_map(|list| list.guilds.iter().map(|guild| guild.get()))
            .collect();
        all.sort_unstable();
        assert_eq!(all, [1, 2, 3]);
        for list in &lists {
            assert_eq!((list.user_id.get(), list.shard, list.total), (42, 3, 8));
            assert!(list.guilds.iter().all(|&guild| list.covers(guild)));
            let frame = list.frame();
            let envelope = peek(&frame).unwrap();
            assert_eq!(envelope.event_name(&frame), Some(SHARD_GUILDS.as_bytes()));
            assert_eq!(envelope.seq, None);
            let back = ShardGuilds::from_data(envelope.data(&frame).unwrap()).unwrap();
            assert_eq!(&back, list);
        }
        assert!(
            ShardGuilds::from_ready(br#"{"op":0,"s":2,"t":"RESUMED","d":{}}"#, 0, 1, 4).is_none()
        );
    }

    #[test]
    fn the_frame_of_the_released_version_is_read_and_written() {
        // What RDA 0.1.1 published, for workers that may run another
        // version. New fields must be optional.
        const RELEASED: &[u8] = br#"{"op":0,"s":null,"t":"rda.shard_guilds","d":{"user_id":"42","shard":[3,8],"partition":[1,4],"guilds":["1","22"]}}"#;
        let list = ShardGuilds {
            user_id: UserId::new(42).unwrap(),
            shard: 3,
            total: 8,
            partition: 1,
            partitions: 4,
            guilds: vec![GuildId::new(1).unwrap(), GuildId::new(22).unwrap()],
        };
        assert_eq!(list.frame(), RELEASED);
        let data = peek(RELEASED).unwrap().data(RELEASED).unwrap();
        assert_eq!(ShardGuilds::from_data(data), Some(list));
    }
}
