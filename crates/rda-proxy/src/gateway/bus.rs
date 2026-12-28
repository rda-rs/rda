//! The broker the gateway proxy publishes to: Redis Streams or a log
//! broker (NATS JetStream, Kafka), behind one interface.

use std::ops::Range;

use rda_gateway::source::EventEnvelope;
use rda_gateway::source::command::ShardCommand;
use rda_gateway::source::log::{LogBroker, LogCommandReader};
use rda_redis::broker::{CommandReader, EntryId, RedisBroker};
use rda_store::StoreError;

/// The proxy's broker. Cheap to clone.
#[derive(Clone, Debug)]
pub(crate) enum Bus {
    /// Redis Streams.
    Redis(RedisBroker),
    /// A log broker, such as NATS JetStream.
    Log(LogBroker),
}

impl Bus {
    /// The partition count.
    pub(crate) fn partition_count(&self) -> u32 {
        match self {
            Self::Redis(broker) => broker.partition_count(),
            Self::Log(broker) => broker.partition_count(),
        }
    }

    /// The partition of the dispatch frame `frame` received by `shard`.
    pub(crate) fn partition_of(&self, shard: u32, frame: &[u8]) -> u32 {
        match self {
            Self::Redis(broker) => broker.partition_of(shard, frame),
            Self::Log(broker) => broker.partition_of(shard, frame),
        }
    }

    /// Publishes `envelopes` and returns the position of each, as the
    /// workers order the cache by: the stream entry ID on Redis, `(offset,
    /// 0)` on a log.
    pub(crate) async fn publish(
        &self,
        envelopes: &[EventEnvelope],
    ) -> Result<Vec<EntryId>, StoreError> {
        match self {
            Self::Redis(broker) => broker.publish(envelopes).await,
            Self::Log(broker) => Ok(broker
                .publish(envelopes)
                .await?
                .into_iter()
                .map(|offset| EntryId::new(offset, 0))
                .collect()),
        }
    }

    /// Records the partition count, so that workers and proxies with another
    /// one notice; fails when another proxy of the bot has another one.
    pub(crate) async fn announce_partitions(&self) -> Result<(), StoreError> {
        match self {
            Self::Redis(broker) => broker.announce_partitions().await,
            Self::Log(broker) => broker.announce_partitions().await,
        }
    }

    /// Fails when the running proxies of the bot have another partition count.
    pub(crate) async fn check_partitions(&self) -> Result<(), StoreError> {
        match self {
            Self::Redis(broker) => broker.check_partitions().await,
            Self::Log(broker) => broker.check_partitions().await,
        }
    }

    /// Records the total shard count for the workers.
    pub(crate) async fn announce_shards(&self, total: u32) -> Result<(), StoreError> {
        match self {
            Self::Redis(broker) => broker.announce_shards(total).await,
            Self::Log(broker) => broker.announce_shards(total).await,
        }
    }

    /// The shard count announced last; `None` before any was.
    pub(crate) async fn shard_count(&self) -> Result<Option<u32>, StoreError> {
        match self {
            Self::Redis(broker) => broker.shard_count().await,
            Self::Log(broker) => broker.shard_count().await,
        }
    }

    /// Publishes `command` to its shard; a presence is also kept as the
    /// shard's last one.
    pub(crate) async fn send_command(&self, command: &ShardCommand) -> Result<(), StoreError> {
        match self {
            Self::Redis(broker) => broker.send_command(command).await,
            Self::Log(broker) => broker.send_command(command).await,
        }
    }

    /// The last presence a worker sent to `shard`.
    pub(crate) async fn last_presence(
        &self,
        shard: u32,
    ) -> Result<Option<ShardCommand>, StoreError> {
        match self {
            Self::Redis(broker) => broker.last_presence(shard).await,
            Self::Log(broker) => broker.last_presence(shard).await,
        }
    }

    /// A reader of the commands of `shards`.
    pub(crate) async fn command_reader(&self, shards: Range<u32>) -> Result<Reader, StoreError> {
        match self {
            Self::Redis(broker) => broker.command_reader(shards).await.map(Reader::Redis),
            Self::Log(broker) => broker.command_reader(shards).await.map(Reader::Log),
        }
    }
}

/// Reads the workers' commands of a range of shards.
#[derive(Debug)]
pub(crate) enum Reader {
    Redis(CommandReader),
    Log(LogCommandReader),
}

impl Reader {
    /// The next commands, waiting up to half a second for one.
    pub(crate) async fn read(&mut self) -> Result<Vec<ShardCommand>, StoreError> {
        match self {
            Self::Redis(reader) => reader.read().await,
            Self::Log(reader) => reader.read().await,
        }
    }

    /// How many entries were dropped because they did not decode.
    pub(crate) fn rejected(&self) -> u64 {
        match self {
            Self::Redis(reader) => reader.rejected(),
            Self::Log(reader) => reader.rejected(),
        }
    }
}
