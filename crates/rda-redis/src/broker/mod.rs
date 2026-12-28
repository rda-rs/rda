//! Gateway events over Redis Streams (feature `unstable-broker`; may change
//! in a minor release, as it builds on the unstable event source API of
//! `rda-gateway`). Workers use it through the stable `redis-broker` feature of
//! `rda` (`rda::broker::Broker::redis`), whose API hides this module; what
//! it writes to Redis is covered by RDA's stored data promise.
//!
//! In a split deployment, gateway processes run the shards and
//! [publish](RedisBroker::publish) every dispatch; worker processes
//! [consume](RedisBroker::consumer) them and run the handlers. The bot's
//! code is the same in both: a worker's client takes its events from a
//! [`RedisConsumer`] instead of its own shards.
//!
//! # Layout
//!
//! The event stream is split into a fixed number of
//! [partitions](RedisBroker::partitions) (256 by default), one Redis
//! Stream each. An event goes to the partition of its guild (or DM
//! channel, or shard; see [`PartitionKey`]), so all events of a guild are
//! in one stream, in the order the shard received them.
//!
//! Workers of one bot form a consumer group. Each partition is leased to
//! exactly one worker at a time (a fenced lease in the store), so a
//! guild's events are handled by one worker, in order. Leases are spread
//! evenly over the live workers and move when workers come and go.
//!
//! # Delivery
//!
//! At least once. A worker acknowledges an event (`XACK`) only once every
//! handler finished with it; a worker that crashes leaves its events
//! pending, and the next owner of the partition claims and handles them.
//! An event whose handling failed this way [three times](RedisConsumer::max_attempts)
//! is moved to the partition's quarantine stream instead; once the cause is
//! fixed, [`RedisBroker::replay`] publishes it again. A handled event
//! is remembered for a [while](RedisConsumer::dedup_window) by its shard,
//! session and sequence number, so a repeat (a publisher that retried, a
//! claim racing a slow worker) is acknowledged without running the
//! handlers again.
//!
//! A partition's events are delivered in stream order, also when the
//! partition moves to another worker: a worker gives a partition up once
//! no read of it is outstanding and its events were acknowledged, or
//! after half a lease TTL so a stuck handler cannot hold the handover up,
//! and the new owner delivers what the old one left pending before what
//! it reads itself. An event still being handled when half a TTL has
//! passed is handled again by the new owner, at the same time: keep
//! handlers idempotent, or set a [lease TTL](RedisConsumer::lease_ttl) of
//! more than twice the longest handler. See
//! [`RedisConsumer`'s handover](RedisConsumer#handing-a-partition-over)
//! and [order](RedisConsumer#order) sections for the details.
//!
//! # Trace context
//!
//! An envelope that carries a W3C trace context (the gateway process
//! starts a trace for every event) is stored with a second field,
//! `traceparent`, next to the encoded envelope (field `e`), as NATS and
//! Kafka carry it in a message header: tools that read the streams see
//! the trace without decoding the envelope. A consumer takes the trace
//! from that field when it holds a valid `traceparent`, and from the
//! envelope otherwise, so publishers and workers of different versions
//! work together either way.
//!
//! # Gateway commands
//!
//! Workers have no gateway connection; their presence updates, voice
//! states and requests for members, channel info and soundboard sounds go
//! the other way, through a command stream
//! per shard (`cmd.shard.{id}`), to the gateway process that runs the
//! shard. A consumer's [`commands`](RedisConsumer::commands) sink publishes
//! them; the gateway process reads them with a [`CommandReader`] and
//! records the shard count workers route by
//! ([`announce_shards`](RedisBroker::announce_shards)). The chunks of a
//! member request are published to a partition the requesting worker
//! holds, so they come back to it. See
//! [`rda_gateway::source::command`] for the command format.
//!
//! Each stream is trimmed to about [`max_len`](RedisBroker::max_len)
//! entries. Workers that fall further behind than that lose the oldest
//! events: size it for the longest worker outage to ride out.
//!
//! # Interaction claims
//!
//! A gateway process may defer interactions that no worker has read in
//! time (`rda-proxy gateway --auto-defer-after`). Workers and the gateway
//! process then agree on who sends an interaction's initial response
//! through a claim key per interaction; see [`claims`].
//!
//! # Security
//!
//! Anyone who can write to the streams can make the workers handle events
//! of their choosing. Give publishers and workers the same
//! [`EnvelopeKeys`]: envelopes are then signed (HMAC-SHA256) and workers
//! drop any envelope without a valid MAC; commands are signed and checked
//! with the same keys. Also restrict the Redis accounts to the keys of the
//! store's prefix (`~<prefix>*`) and to the commands they use:
//!
//! - Publishers: `XADD`, `XREADGROUP`, `XACK`, `XGROUP`, `GET`, `SET`.
//! - Workers: those, and `XPENDING`, `XCLAIM`, `XRANGE`, `XINFO`, `EXISTS`,
//!   `DEL`, `INCR`, `PEXPIRE`, `HGETALL`, `HSET`, `HMGET`, `ZADD`, `ZRANGE`,
//!   `ZREM` and `ZREMRANGEBYSCORE`.
//! - A process that looks after the quarantine
//!   ([`RedisBroker::quarantined`], [`RedisBroker::replay`],
//!   [`RedisBroker::discard`]): `XRANGE`, `XADD` and `XDEL`.
//! - Both: `EVALSHA`, `SCRIPT` and `TIME` for the scripts, and `CLUSTER` and
//!   `READONLY` on a Redis Cluster.
//!
//! A gateway process keeps more than events in the same database (sessions,
//! leases, the identify queue), so give it what the workers have.
//!
//! # Limits
//!
//! On one server a worker reads all its partitions with one blocking
//! `XREADGROUP`. On a Redis Cluster the partitions lie on several nodes, so
//! a worker asks for each one by itself and an event may arrive a little
//! later. Streams need Redis 7.0 or later (or Valkey).

pub mod claims;
mod command;
mod consumer;
mod quarantine;

pub use claims::InteractionClaims;
pub use command::{CommandReader, RedisCommands};
pub use consumer::{ConsumerStats, RedisConsumer};
pub use rda_gateway::source::EnvelopeKeys;
pub use rda_gateway::source::partition::{DEFAULT_PARTITIONS, PartitionKey};

use std::fmt;

use rda_base::trace::TRACEPARENT;
use rda_gateway::source::{EventEnvelope, codec};
use rda_store::StoreError;

use crate::{RedisStore, unavailable};

/// How many entries each partition stream keeps by default.
pub const DEFAULT_MAX_LEN: u64 = 10_000;

/// The field of a stream entry that holds the encoded envelope.
const FIELD: &str = "e";

/// Gateway events over Redis Streams; see the [module docs](self). Cheap
/// to clone.
#[derive(Clone)]
pub struct RedisBroker {
    store: RedisStore,
    partitions: u32,
    max_len: u64,
    keys: Option<EnvelopeKeys>,
}

impl RedisBroker {
    /// A broker on `store`'s server and key prefix, with
    /// [`DEFAULT_PARTITIONS`] partitions of at most [`DEFAULT_MAX_LEN`]
    /// entries each and unsigned envelopes.
    ///
    /// ```no_run
    /// # async fn demo() -> Result<(), rda_store::StoreError> {
    /// use rda_redis::RedisStore;
    /// use rda_redis::broker::RedisBroker;
    ///
    /// let store = RedisStore::connect("redis://127.0.0.1:6379").await?;
    /// let broker = RedisBroker::new(store).partitions(512);
    /// # let _ = broker;
    /// # Ok(()) }
    /// ```
    pub fn new(store: RedisStore) -> Self {
        Self {
            store,
            partitions: DEFAULT_PARTITIONS,
            max_len: DEFAULT_MAX_LEN,
            keys: None,
        }
    }

    /// Splits the events into `partitions` streams (default 256; 256 to
    /// 1024 suit most bots). More partitions spread the work over more
    /// workers; every publisher and worker of a bot must use the same
    /// number (they check it, see
    /// [`announce_partitions`](Self::announce_partitions)), and changing it
    /// reorders guilds, so pick it once.
    ///
    /// # Panics
    ///
    /// Panics when `partitions` is 0 or above 65,536.
    #[must_use]
    pub fn partitions(mut self, partitions: u32) -> Self {
        assert!(
            (1..=65_536).contains(&partitions),
            "a broker needs between 1 and 65,536 partitions; got {partitions}"
        );
        self.partitions = partitions;
        self
    }

    /// Trims each partition stream to about `max_len` entries (default
    /// 10,000; Redis trims in whole blocks, so a stream may hold a little
    /// more). Events trimmed before a worker read them are lost.
    #[must_use]
    pub fn max_len(mut self, max_len: u64) -> Self {
        self.max_len = max_len.max(1);
        self
    }

    /// Signs published envelopes with `keys` and makes consumers drop
    /// envelopes without a valid MAC.
    #[must_use]
    pub fn keys(mut self, keys: EnvelopeKeys) -> Self {
        self.keys = Some(keys);
        self
    }

    /// The partition count.
    pub fn partition_count(&self) -> u32 {
        self.partitions
    }

    /// The partition of the dispatch frame `frame` received by `shard`.
    pub fn partition_of(&self, shard: u32, frame: &[u8]) -> u32 {
        PartitionKey::of(shard, frame).partition(self.partitions)
    }

    /// Publishes `envelopes`, each to the stream of its
    /// [`partition`](EventEnvelope::partition), in one round trip, and
    /// returns the stream entry ID of each, in the same order. Returns once
    /// Redis has stored all of them: only then may the publisher count them
    /// as delivered (for a gateway process: advance its watermark).
    ///
    /// Envelopes of one partition are stored in the order given. Workers
    /// order the cache by the entry IDs (see [`EntryId`]), so a publisher
    /// that keeps a cache of its own records the same IDs in it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached or
    /// refuses a write; some envelopes may have been stored, so publish them
    /// all again (workers drop the repeats).
    pub async fn publish(&self, envelopes: &[EventEnvelope]) -> Result<Vec<EntryId>, StoreError> {
        if envelopes.is_empty() {
            return Ok(Vec::new());
        }
        let mut pipe = redis::pipe();
        for envelope in envelopes {
            let partition = envelope.partition % self.partitions;
            pipe.cmd("XADD")
                .arg(self.stream(partition))
                .arg("MAXLEN")
                .arg("~")
                .arg(self.max_len)
                .arg("*")
                .arg(FIELD)
                .arg(codec::encode(envelope, self.keys.as_ref()));
            // Also a field of its own, like a NATS or Kafka header, so
            // tools that read the stream see the trace without decoding.
            if let Some(traceparent) = &envelope.traceparent {
                pipe.arg(TRACEPARENT).arg(&**traceparent);
            }
        }
        let ids: Vec<String> = pipe
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        ids.iter()
            .map(|id| {
                EntryId::parse(id)
                    .ok_or_else(|| crate::corrupt("XADD returned an invalid entry ID"))
            })
            .collect()
    }

    /// A consumer in the group `group`, to give a worker's client as its
    /// event source; see [`RedisConsumer`].
    ///
    /// # Panics
    ///
    /// Panics when `group` is empty or contains `{` or `}`.
    pub fn consumer(&self, group: &str) -> RedisConsumer {
        assert!(
            !group.is_empty() && !group.contains(['{', '}']),
            "a consumer group name must not be empty or contain `{{` or `}}`; got `{group}`"
        );
        RedisConsumer::new(self.clone(), group)
    }

    /// The stream of `partition`. Each partition has its own hash tag, so
    /// its stream, quarantine and dedup records share a cluster slot.
    fn stream(&self, partition: u32) -> String {
        format!("{}{{broker:{partition}}}:events", self.store.prefix())
    }

    /// The quarantine stream of `partition`.
    fn quarantine(&self, partition: u32) -> String {
        format!("{}{{broker:{partition}}}:quarantine", self.store.prefix())
    }

    /// The record that `group` handled an event.
    fn seen(&self, group: &str, envelope: &EventEnvelope) -> String {
        format!(
            "{}{{broker:{}}}:seen:{group}:{}:{}:{}",
            self.store.prefix(),
            envelope.partition % self.partitions,
            envelope.shard,
            envelope.session_id,
            envelope.seq
        )
    }

    /// A key of the whole broker (members, consumer numbers).
    fn shared(&self, name: &str) -> String {
        format!("{}{{broker}}:{name}", self.store.prefix())
    }
}

/// The ID of a stream entry, Redis's `<milliseconds>-<sequence>`.
///
/// Redis makes the IDs of a stream grow with every entry, and all events
/// of a guild go to one stream, so a guild's events are ordered by their
/// entry IDs across every publisher and every restart. Consumers give each
/// event's token this position
/// ([`SeqToken::ordered_at`](rda_gateway::pipeline::watermark::SeqToken::ordered_at)),
/// and a publisher's cache records it, so a worker that loads a cache
/// snapshot skips the events the snapshot already holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub struct EntryId {
    /// The milliseconds part.
    pub millis: u64,
    /// The sequence part, within the millisecond.
    pub seq: u64,
}

impl EntryId {
    /// The ID `millis-seq`.
    pub fn new(millis: u64, seq: u64) -> Self {
        Self { millis, seq }
    }

    /// Parses `text`, such as `1718000000000-3`; `None` when it is not an
    /// entry ID.
    pub fn parse(text: &str) -> Option<Self> {
        let (millis, seq) = text.split_once('-')?;
        Some(Self {
            millis: millis.parse().ok()?,
            seq: seq.parse().ok()?,
        })
    }
}

impl fmt::Display for EntryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.millis, self.seq)
    }
}

impl fmt::Debug for RedisBroker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisBroker")
            .field("prefix", &self.store.prefix())
            .field("partitions", &self.partitions)
            .field("max_len", &self.max_len)
            .field("signed", &self.keys.is_some())
            .finish()
    }
}
