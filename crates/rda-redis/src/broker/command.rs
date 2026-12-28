//! Gateway commands from workers to the gateway processes.
//!
//! Each shard has a command stream (`cmd.shard.{id}`). Workers publish
//! [`ShardCommand`]s to it ([`RedisCommands`], the worker's
//! [`CommandSink`]); the gateway process that runs the shard reads them
//! with a [`CommandReader`] and sends them on the shard. The gateway
//! processes also record the total shard count, which workers need to
//! find a guild's shard, and the last presence of each shard, so a shard
//! that identifies again keeps the presence a worker set.

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::ops::Range;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_gateway::shard::outbound::GatewayCommandError;
use rda_gateway::source::command::{self, CommandKind, CommandSink, ShardCommand};
use rda_gateway::source::partition::{COUNT_TTL, PartitionKey, check_count};
use rda_store::StoreError;
use redis::{Script, Value};

use super::consumer::{StreamEntry, streams};
use super::{FIELD, RedisBroker};
use crate::connection::Connection;
use crate::{millis, unavailable};

/// How many commands each shard's stream keeps; commands are read within
/// moments, so only a gateway process that is down lets them pile up.
const COMMAND_MAX_LEN: u64 = 1_000;
/// The consumer group (and consumer) of the gateway processes. One process
/// runs a shard at a time, so one name serves them all, and a restarted
/// process picks up what its predecessor read but did not finish.
const GROUP: &str = "gateway";

/// `KEYS[1]` where the partition count is recorded; `ARGV[1]` this process's
/// count, `[2]` how long the record lasts in ms. Returns the recorded count and
/// writes only when it is the same or there is none: two processes with
/// different counts that start together must not both pass.
static ANNOUNCE: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"
local recorded = redis.call('GET', KEYS[1])
if recorded and recorded ~= ARGV[1] then return recorded end
redis.call('SET', KEYS[1], ARGV[1], 'PX', ARGV[2])
return ARGV[1]
",
    )
});

/// The partitions a consumer holds now, shared with its command sink.
pub(super) type Owned = Arc<Mutex<BTreeSet<u32>>>;

impl RedisBroker {
    /// Records this broker's [partition count](Self::partitions) for
    /// [`COUNT_TTL`], so that workers and other gateway processes with
    /// another count notice. A gateway process calls it before it publishes
    /// anything, and again every third of that time.
    ///
    /// # Errors
    ///
    /// [`StoreError`]: `Invalid` when another gateway process of the bot uses
    /// another count, as [`check_count`] says; `Unavailable` when Redis cannot
    /// be reached.
    pub async fn announce_partitions(&self) -> Result<(), StoreError> {
        let recorded: Option<u32> = ANNOUNCE
            .key(self.shared("partitions"))
            .arg(self.partitions)
            .arg(millis(COUNT_TTL))
            .invoke_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        check_count(self.partitions, recorded)
    }

    /// Compares this broker's partition count with the one the gateway
    /// processes [recorded](Self::announce_partitions). A
    /// [consumer](Self::consumer) does it by itself, when it starts and while
    /// it runs, and stops with the error.
    ///
    /// # Errors
    ///
    /// [`StoreError`]: `Invalid` when they differ, as [`check_count`] says;
    /// `Unavailable` when Redis cannot be reached.
    pub async fn check_partitions(&self) -> Result<(), StoreError> {
        let recorded: Option<u32> = redis::cmd("GET")
            .arg(self.shared("partitions"))
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        check_count(self.partitions, recorded)
    }

    /// Records that the gateway processes run `total` shards, for workers
    /// to route their commands; a gateway process calls it on start.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached.
    pub async fn announce_shards(&self, total: u32) -> Result<(), StoreError> {
        redis::cmd("SET")
            .arg(self.shared("shards"))
            .arg(total)
            .query_async::<()>(&mut self.store.connection())
            .await
            .map_err(unavailable)
    }

    /// The shard count the gateway processes announced; `None` before any
    /// did.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached.
    pub async fn shard_count(&self) -> Result<Option<u32>, StoreError> {
        let count: Option<u32> = redis::cmd("GET")
            .arg(self.shared("shards"))
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(count.filter(|&count| count > 0))
    }

    /// Publishes `command` to its shard's command stream, signed with the
    /// broker's keys. A presence is also kept as the shard's last presence
    /// ([`last_presence`](Self::last_presence)).
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached; the
    /// command was then probably not stored.
    pub async fn send_command(&self, command: &ShardCommand) -> Result<(), StoreError> {
        let encoded = command::encode(command, self.keys.as_ref());
        let mut pipe = redis::pipe();
        if command.kind == CommandKind::Presence {
            pipe.cmd("SET")
                .arg(self.presence(command.shard))
                .arg(&encoded)
                .ignore();
        }
        pipe.cmd("XADD")
            .arg(self.commands(command.shard))
            .arg("MAXLEN")
            .arg("~")
            .arg(COMMAND_MAX_LEN)
            .arg("*")
            .arg(FIELD)
            .arg(encoded)
            .ignore();
        pipe.query_async::<()>(&mut self.store.connection())
            .await
            .map_err(unavailable)
    }

    /// The last presence a worker sent to `shard`, for the shard to
    /// identify with; `None` when there is none, or it does not decode
    /// (wrong keys).
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached.
    pub async fn last_presence(&self, shard: u32) -> Result<Option<ShardCommand>, StoreError> {
        let stored: Option<Vec<u8>> = redis::cmd("GET")
            .arg(self.presence(shard))
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(stored.and_then(|bytes| command::decode(&bytes, self.keys.as_ref()).ok()))
    }

    /// A reader of the command streams of `shards`, for the gateway process
    /// that runs them. Creates the streams' consumer group if needed:
    /// commands sent before the first gateway process started are not
    /// read.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached.
    pub async fn command_reader(&self, shards: Range<u32>) -> Result<CommandReader, StoreError> {
        let block = Duration::from_millis(500);
        self.create_command_groups(shards.clone(), "$").await?;
        let reader = self.store.dedicated(block + Duration::from_secs(5)).await?;
        Ok(CommandReader {
            broker: self.clone(),
            shards,
            reader,
            block,
            pending: true,
            unacknowledged: HashSet::new(),
            rejected: 0,
        })
    }

    /// Creates the consumer group of the command streams of `shards`, which
    /// reads from the entry `from` on; groups that exist are kept.
    async fn create_command_groups(
        &self,
        shards: Range<u32>,
        from: &str,
    ) -> Result<(), StoreError> {
        let mut connection = self.store.connection();
        for shard in shards {
            let created: Result<(), _> = redis::cmd("XGROUP")
                .arg("CREATE")
                .arg(self.commands(shard))
                .arg(GROUP)
                .arg(from)
                .arg("MKSTREAM")
                .query_async(&mut connection)
                .await;
            match created {
                Ok(()) => {}
                Err(error) if error.code() == Some("BUSYGROUP") => {}
                Err(error) => return Err(unavailable(error)),
            }
        }
        Ok(())
    }

    /// The command stream of `shard`.
    fn commands(&self, shard: u32) -> String {
        self.shared(&format!("cmd.shard.{shard}"))
    }

    /// The last presence of `shard`.
    fn presence(&self, shard: u32) -> String {
        self.shared(&format!("presence.shard.{shard}"))
    }
}

/// Reads the commands workers send to a range of shards; see
/// [`RedisBroker::command_reader`].
pub struct CommandReader {
    broker: RedisBroker,
    shards: Range<u32>,
    reader: Connection,
    block: Duration,
    /// Whether the entries an earlier process read but did not finish are
    /// still to be read.
    pending: bool,
    /// Entries (stream and ID) that were returned, but whose
    /// acknowledgement failed: acknowledged with the next read, and not
    /// returned again.
    unacknowledged: HashSet<(String, String)>,
    rejected: u64,
}

impl CommandReader {
    /// The next commands, waiting up to half a second for one; an empty
    /// list when none came. Commands are acknowledged as they are read:
    /// one lost in a crash right after is not sent (a worker sends it
    /// again when its wait for the answer runs out).
    ///
    /// Entries that do not decode (no valid MAC with keys set, or not a
    /// command a shard may send) are dropped and counted in
    /// [`rejected`](Self::rejected).
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached.
    pub async fn read(&mut self) -> Result<Vec<ShardCommand>, StoreError> {
        let broker = self.broker.clone();
        let mut read = redis::cmd("XREADGROUP");
        read.arg("GROUP").arg(GROUP).arg(GROUP).arg("COUNT").arg(64);
        if !self.pending {
            read.arg("BLOCK").arg(crate::millis(self.block));
        }
        read.arg("STREAMS");
        for shard in self.shards.clone() {
            read.arg(broker.commands(shard));
        }
        let from = if self.pending { "0" } else { ">" };
        for _ in self.shards.clone() {
            read.arg(from);
        }
        let value: Value = match read.query_async(&mut self.reader.clone()).await {
            Ok(value) => value,
            // Redis lost its data. What is in the streams now was sent
            // after that.
            Err(error) if error.code() == Some("NOGROUP") => {
                tracing::warn!("the broker lost the command streams; creating them again");
                broker
                    .create_command_groups(self.shards.clone(), "0")
                    .await?;
                return Ok(Vec::new());
            }
            Err(error) => return Err(unavailable(error)),
        };
        let streams = streams(value)?;
        let mut acknowledged = std::mem::take(&mut self.unacknowledged);
        let mut out = Vec::new();
        let mut any = false;
        for (stream, items) in streams {
            for StreamEntry { id, data, .. } in items {
                any = true;
                if !acknowledged.insert((stream.clone(), id.clone())) {
                    continue;
                }
                match data.map(|data| command::decode(&data, broker.keys.as_ref())) {
                    Some(Ok(command)) if self.shards.contains(&command.shard) => out.push(command),
                    Some(Ok(_)) => self.reject(&id, "a command for another shard"),
                    Some(Err(error)) => self.reject(&id, &error.to_string()),
                    // Trimmed before it was read.
                    None => {}
                }
            }
        }
        if !any && self.pending {
            // Nothing was left over; from now on only new commands.
            self.pending = false;
        }
        if !acknowledged.is_empty() {
            let mut pipe = redis::pipe();
            for (stream, id) in &acknowledged {
                pipe.cmd("XACK").arg(stream).arg(GROUP).arg(id).ignore();
            }
            // The entries were read: an error here must not lose them. They
            // stay pending and are acknowledged with the next read.
            if let Err(error) = pipe.query_async::<()>(&mut broker.store.connection()).await {
                tracing::warn!(%error, "cannot acknowledge gateway commands yet");
                self.unacknowledged = acknowledged;
            }
        }
        Ok(out)
    }

    /// How many entries were dropped because they did not decode.
    pub fn rejected(&self) -> u64 {
        self.rejected
    }

    fn reject(&mut self, id: &str, reason: &str) {
        self.rejected += 1;
        tracing::warn!(id, reason, "dropped a gateway command from the broker");
    }
}

impl fmt::Debug for CommandReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CommandReader")
            .field("shards", &self.shards)
            .field("rejected", &self.rejected)
            .finish_non_exhaustive()
    }
}

/// A worker's [`CommandSink`] on the Redis broker: made by
/// [`RedisConsumer::commands`](super::RedisConsumer::commands). Cheap to
/// clone.
///
/// A member request is answered to the worker that sent it: when the
/// worker does not hold the guild's partition, the request names one it
/// holds as the reply partition, and the gateway process publishes the
/// chunks there. A worker that holds no partition gets no chunks (they go
/// to the guild's owner).
#[derive(Clone)]
pub struct RedisCommands {
    broker: RedisBroker,
    owned: Owned,
}

impl RedisCommands {
    pub(super) fn new(broker: RedisBroker, owned: Owned) -> Self {
        Self { broker, owned }
    }

    /// Where the chunks of a member request should go: `None` (the guild's
    /// partition) when this consumer holds it or holds nothing, else the
    /// lowest partition it holds.
    fn reply_partition(&self, command: &ShardCommand) -> Option<u32> {
        let guild = command.guild_id()?;
        let partition = PartitionKey::Guild(guild).partition(self.broker.partitions);
        let owned = self.owned.lock().unwrap_or_else(PoisonError::into_inner);
        if owned.contains(&partition) {
            return None;
        }
        owned.first().copied()
    }
}

impl fmt::Debug for RedisCommands {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisCommands")
            .field("broker", &self.broker)
            .finish_non_exhaustive()
    }
}

impl CommandSink for RedisCommands {
    fn shard_count(&self) -> BoxFuture<'_, Option<u32>> {
        Box::pin(async move { self.broker.shard_count().await.ok().flatten() })
    }

    fn send(&self, mut command: ShardCommand) -> BoxFuture<'_, Result<(), GatewayCommandError>> {
        Box::pin(async move {
            if command.kind == CommandKind::RequestMembers && command.reply_partition.is_none() {
                command.reply_partition = self.reply_partition(&command);
            }
            self.broker.send_command(&command).await.map_err(|error| {
                tracing::warn!(%error, "cannot publish a gateway command to the broker");
                GatewayCommandError::Unavailable
            })
        })
    }
}
