//! [`LogBroker`]: the publishing side, and worker commands.

use std::collections::BTreeSet;
use std::fmt;
use std::future::{Future, poll_fn};
use std::ops::Range;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Mono};
use rda_rt::tokio::RealClock;
use rda_store::{Expect, Kv, LeaseStore, StoreError};

use super::consumer::LogConsumer;
use super::{Append, LogEntry, LogReader, PartitionLog, Topic};
use crate::shard::outbound::GatewayCommandError;
use crate::source::command::{self, CommandKind, CommandSink, ShardCommand};
use crate::source::partition::{COUNT_TTL, DEFAULT_PARTITIONS, PartitionKey, check_count};
use crate::source::{EnvelopeKeys, EventEnvelope, codec};

/// How long [`LogCommandReader::read`] waits for a command.
const COMMAND_WAIT: Duration = Duration::from_millis(500);
/// How long no command comes before [`LogCommandReader::read`] looks whether
/// the log still goes on where it was.
const COMMAND_CHECK: Duration = Duration::from_secs(30);
/// Commands read in one go per shard at most.
const COMMAND_BATCH: usize = 64;

/// The partitions a consumer holds now, shared with its command sink.
pub(super) type Owned = Arc<Mutex<BTreeSet<u32>>>;

/// A broker over a [`PartitionLog`]: the publisher of a gateway process,
/// and the maker of [consumers](Self::consumer) for workers. See the
/// [module docs](super). Cheap to clone.
///
/// The log carries the events and commands; the `Kv` store and the
/// `LeaseStore` (usually one backend, such as Redis or Postgres) carry the
/// coordination: partition leases, each group's progress, the member list,
/// the shard count and each shard's last presence. Every gateway process
/// and worker of a bot must use the same log, store,
/// [prefix](Self::prefix), [partition count](Self::partitions) and
/// [keys](Self::keys).
#[derive(Clone)]
pub struct LogBroker {
    pub(super) log: Arc<dyn PartitionLog>,
    pub(super) kv: Arc<dyn Kv>,
    pub(super) leases: Arc<dyn LeaseStore>,
    pub(super) prefix: Arc<str>,
    pub(super) partitions: u32,
    pub(super) keys: Option<EnvelopeKeys>,
    pub(super) clock: Arc<dyn Clock>,
}

impl LogBroker {
    /// A broker on `log`, coordinated through `kv` and `leases`, with
    /// [`DEFAULT_PARTITIONS`] partitions, no key prefix of its own (keys
    /// start with `broker:`, after the store's own prefix) and unsigned
    /// envelopes.
    pub fn new(log: Arc<dyn PartitionLog>, kv: Arc<dyn Kv>, leases: Arc<dyn LeaseStore>) -> Self {
        Self {
            log,
            kv,
            leases,
            prefix: "".into(),
            partitions: DEFAULT_PARTITIONS,
            keys: None,
            clock: Arc::new(RealClock::new()),
        }
    }

    /// Prefixes the broker's keys in the store with `prefix` (default
    /// none), so several bots can share a store that has no prefix of its
    /// own (a Redis store usually has one).
    #[must_use]
    pub fn prefix(mut self, prefix: &str) -> Self {
        self.prefix = prefix.into();
        self
    }

    /// Splits the events into `partitions` partitions (default 256). Every
    /// publisher and worker of a bot must use the same number (they check it,
    /// see [`announce_partitions`](Self::announce_partitions)), and the log
    /// must have at least as many partitions where it fixes them (Kafka).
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

    /// Signs published envelopes and commands with `keys` and makes
    /// consumers and command readers drop entries without a valid MAC.
    #[must_use]
    pub fn keys(mut self, keys: EnvelopeKeys) -> Self {
        self.keys = Some(keys);
        self
    }

    /// Takes the time of the broker's waits from `clock` (default: the
    /// real clock).
    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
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

    /// Appends `envelopes`, each to the partition of its
    /// [`partition`](EventEnvelope::partition), and returns the offset of
    /// each, in the same order. Returns once the log stored all of them:
    /// only then may a gateway process advance its watermark.
    ///
    /// Each record carries the ID `<partition>:<shard>:<session>:<seq>`, so
    /// a log that deduplicates by message ID stores a retried event once.
    /// The offsets order the cache like a Redis stream's entry IDs: a
    /// publisher's cache records `(offset, 0)`.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when the log fails; some envelopes may
    /// have been stored, so publish them all again.
    pub async fn publish(&self, envelopes: &[EventEnvelope]) -> Result<Vec<u64>, StoreError> {
        if envelopes.is_empty() {
            return Ok(Vec::new());
        }
        let encoded: Vec<(u32, String, Vec<u8>)> = envelopes
            .iter()
            .map(|envelope| {
                let partition = envelope.partition % self.partitions;
                let id = format!(
                    "{partition}:{}:{}:{}",
                    envelope.shard, envelope.session_id, envelope.seq
                );
                (partition, id, codec::encode(envelope, self.keys.as_ref()))
            })
            .collect();
        let records: Vec<Append<'_>> = encoded
            .iter()
            .zip(envelopes)
            .map(|((partition, id, data), envelope)| {
                Append::new(*partition, Some(id), data)
                    .with_traceparent(envelope.traceparent.as_deref())
            })
            .collect();
        self.log.append(Topic::Events, &records).await
    }

    /// A consumer in the group `group`, for a worker; see [`LogConsumer`].
    ///
    /// # Panics
    ///
    /// Panics when `group` is empty or contains `:`.
    pub fn consumer(&self, group: &str) -> LogConsumer {
        assert!(
            !group.is_empty() && !group.contains(':'),
            "a consumer group name must not be empty or contain `:`; got `{group}`"
        );
        LogConsumer::new(self.clone(), group)
    }

    /// Records this broker's [partition count](Self::partitions) for
    /// [`COUNT_TTL`], so that workers and other gateway processes with
    /// another count notice. A gateway process calls it before it publishes
    /// anything, and again every third of that time.
    ///
    /// # Errors
    ///
    /// [`StoreError`]: `Invalid` when another gateway process of the bot uses
    /// another count, as [`check_count`] says; another kind when the store
    /// fails.
    pub async fn announce_partitions(&self) -> Result<(), StoreError> {
        let key = self.key("partitions");
        loop {
            let entry = self.kv.get(&key).await?;
            let expect = entry
                .as_ref()
                .map_or(Expect::Absent, |entry| Expect::Version(entry.version));
            self.check(entry)?;
            let value = self.partitions.to_be_bytes().to_vec();
            match self.kv.put(&key, value, Some(COUNT_TTL), expect).await {
                Ok(_) => return Ok(()),
                // Another process was quicker: look at its number.
                Err(error) if error.is_conflict() => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Compares this broker's partition count with the one the gateway
    /// processes [recorded](Self::announce_partitions). A
    /// [consumer](Self::consumer) does it by itself, when it starts and while
    /// it runs, and stops with the error.
    ///
    /// # Errors
    ///
    /// [`StoreError`]: `Invalid` when they differ, as [`check_count`] says;
    /// another kind when the store fails.
    pub async fn check_partitions(&self) -> Result<(), StoreError> {
        self.check(self.kv.get(&self.key("partitions")).await?)
    }

    /// Compares the partition count recorded in `entry` with this broker's.
    fn check(&self, entry: Option<rda_store::KvEntry>) -> Result<(), StoreError> {
        let recorded = entry
            .and_then(|entry| entry.value.try_into().ok())
            .map(u32::from_be_bytes);
        check_count(self.partitions, recorded)
    }

    /// Records that the gateway processes run `total` shards, for workers
    /// to route their commands; a gateway process calls it on start.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the store fails.
    pub async fn announce_shards(&self, total: u32) -> Result<(), StoreError> {
        let key = self.key("shards");
        let value = total.to_be_bytes().to_vec();
        self.kv.put(&key, value, None, Expect::Any).await.map(drop)
    }

    /// The shard count the gateway processes announced; `None` before any
    /// did.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the store fails.
    pub async fn shard_count(&self) -> Result<Option<u32>, StoreError> {
        let entry = self.kv.get(&self.key("shards")).await?;
        Ok(entry
            .and_then(|entry| entry.value.try_into().ok())
            .map(u32::from_be_bytes)
            .filter(|&total| total > 0))
    }

    /// Appends `command` to its shard's command partition, signed with the
    /// broker's keys. A presence is also kept as the shard's
    /// [last presence](Self::last_presence).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the log or the store fails; the command was then
    /// probably not stored.
    pub async fn send_command(&self, command: &ShardCommand) -> Result<(), StoreError> {
        let encoded = command::encode(command, self.keys.as_ref());
        if command.kind == CommandKind::Presence {
            let key = self.key(&format!("presence.shard.{}", command.shard));
            self.kv
                .put(&key, encoded.clone(), None, Expect::Any)
                .await?;
        }
        let record = [Append::new(command.shard, None, &encoded)];
        self.log.append(Topic::Commands, &record).await.map(drop)
    }

    /// The last presence a worker sent to `shard`; `None` when there is
    /// none or it does not decode (wrong keys).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the store fails.
    pub async fn last_presence(&self, shard: u32) -> Result<Option<ShardCommand>, StoreError> {
        let entry = self
            .kv
            .get(&self.key(&format!("presence.shard.{shard}")))
            .await?;
        Ok(entry.and_then(|entry| command::decode(&entry.value, self.keys.as_ref()).ok()))
    }

    /// A reader of the commands of `shards`, for the gateway process that
    /// runs them. It continues where the last reader of each shard
    /// stopped; a shard read for the first time starts with the commands
    /// sent from now on.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the log or the store fails.
    pub async fn command_reader(&self, shards: Range<u32>) -> Result<LogCommandReader, StoreError> {
        let mut readers = Vec::new();
        for shard in shards.clone() {
            let position = self.command_position(shard).await?;
            let reader = self.log.open(Topic::Commands, shard, position).await?;
            readers.push((shard, Some(reader)));
        }
        Ok(LogCommandReader {
            broker: self.clone(),
            shards,
            readers,
            rejected: 0,
            checked: self.clock.mono(),
        })
    }

    /// Where to read the commands of `shard` on; 0 when the log started
    /// counting again, which is saved then.
    async fn command_position(&self, shard: u32) -> Result<Option<u64>, StoreError> {
        let (position, started_over) = self.look_at_commands(shard).await?;
        if started_over {
            let key = self.key(&format!("cmd.position.{shard}"));
            let start = 0_u64.to_be_bytes().to_vec();
            self.kv.put(&key, start, None, Expect::Any).await?;
        }
        Ok(position)
    }

    /// The saved position of `shard`, and whether the log started counting
    /// again since.
    async fn look_at_commands(&self, shard: u32) -> Result<(Option<u64>, bool), StoreError> {
        let entry = self
            .kv
            .get(&self.key(&format!("cmd.position.{shard}")))
            .await?;
        let position = entry
            .and_then(|entry| entry.value.try_into().ok())
            .map(u64::from_be_bytes);
        // The log started counting again: what it holds is new.
        if let Some(saved) = position
            && let Some(next) = self.log.next_offset(Topic::Commands, shard).await?
            && next < saved
        {
            tracing::warn!(
                shard,
                "the log of the workers' commands was deleted or lost its data; reading it from \
                 its beginning"
            );
            return Ok((Some(0), true));
        }
        Ok((position, false))
    }

    /// The store key `name` of the broker.
    pub(super) fn key(&self, name: &str) -> String {
        format!("{}broker:{name}", self.prefix)
    }
}

impl fmt::Debug for LogBroker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogBroker")
            .field("prefix", &self.prefix)
            .field("partitions", &self.partitions)
            .field("signed", &self.keys.is_some())
            .finish_non_exhaustive()
    }
}

/// A shard's next records, as one of the futures a read waits on.
type Pending<'a> =
    Pin<Box<dyn Future<Output = (usize, Result<Vec<LogEntry>, StoreError>)> + Send + 'a>>;

/// Reads the commands workers send to a range of shards; see
/// [`LogBroker::command_reader`].
pub struct LogCommandReader {
    broker: LogBroker,
    shards: Range<u32>,
    /// A reader per shard; `None` after it failed, until it is opened
    /// again.
    readers: Vec<(u32, Option<Box<dyn LogReader>>)>,
    rejected: u64,
    /// When a command came last, or the log was looked at.
    checked: Mono,
}

impl LogCommandReader {
    /// The next commands, waiting up to half a second for one; an empty
    /// list when none came. Each shard's position is saved as its commands
    /// are read: a command lost in a crash right after is not sent (a
    /// worker sends it again when its wait for the answer runs out). When
    /// the position cannot be saved, the commands are returned all the same;
    /// a restart may then read them once more, unless they are too old by
    /// then.
    ///
    /// Records that do not decode (no valid MAC with keys set, or not a
    /// command a shard may send) are dropped and counted in
    /// [`rejected`](Self::rejected).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the log or the store fails.
    pub async fn read(&mut self) -> Result<Vec<ShardCommand>, StoreError> {
        for index in 0..self.readers.len() {
            if self.readers[index].1.is_none() {
                let shard = self.readers[index].0;
                let position = self.broker.command_position(shard).await?;
                let reader = self
                    .broker
                    .log
                    .open(Topic::Commands, shard, position)
                    .await?;
                self.readers[index].1 = Some(reader);
            }
        }
        let wait = self.broker.clock.sleep(COMMAND_WAIT);
        let results = {
            let mut pending: Vec<Option<Pending<'_>>> = self
                .readers
                .iter_mut()
                .enumerate()
                .map(|(index, (_, reader))| {
                    let reader = reader.as_mut()?;
                    let next: Pending<'_> =
                        Box::pin(async move { (index, reader.next(COMMAND_BATCH).await) });
                    Some(next)
                })
                .collect();
            let mut wait = std::pin::pin!(wait);
            poll_fn(|cx| {
                let mut ready = Vec::new();
                for slot in &mut pending {
                    if let Some(future) = slot
                        && let Poll::Ready(result) = future.as_mut().poll(cx)
                    {
                        ready.push(result);
                        *slot = None;
                    }
                }
                if !ready.is_empty() || wait.as_mut().poll(cx).is_ready() {
                    Poll::Ready(ready)
                } else {
                    Poll::Pending
                }
            })
            .await
        };
        let now = self.broker.clock.mono();
        if !results.is_empty() {
            self.checked = now;
        } else if now.saturating_duration_since(self.checked) >= COMMAND_CHECK {
            // A reader waits for ever where a log that counts from its
            // beginning again has nothing yet.
            self.checked = now;
            for (shard, reader) in &mut self.readers {
                if self.broker.look_at_commands(*shard).await?.1 {
                    *reader = None;
                }
            }
        }
        let mut out = Vec::new();
        let mut failed = None;
        for (index, result) in results {
            let shard = self.readers[index].0;
            let entries = match result {
                Ok(entries) => entries,
                Err(error) => {
                    self.readers[index].1 = None;
                    failed = Some(error);
                    continue;
                }
            };
            let Some(last) = entries.last().map(|entry| entry.offset) else {
                continue;
            };
            for entry in entries {
                match command::decode(&entry.data, self.broker.keys.as_ref()) {
                    Ok(command) if command.shard == shard => out.push(command),
                    Ok(_) => self.reject(entry.offset, "a command for another shard"),
                    Err(error) => self.reject(entry.offset, &error.to_string()),
                }
            }
            let key = self.broker.key(&format!("cmd.position.{shard}"));
            let position = (last + 1).to_be_bytes().to_vec();
            // The reader is past these commands: an error here must not lose
            // them, nor the ones of the other shards.
            if let Err(error) = self.broker.kv.put(&key, position, None, Expect::Any).await {
                tracing::warn!(%error, shard, "cannot save how far a shard's commands were read");
            }
        }
        match failed {
            Some(error) if out.is_empty() => Err(error),
            _ => Ok(out),
        }
    }

    /// How many records were dropped because they did not decode.
    pub fn rejected(&self) -> u64 {
        self.rejected
    }

    fn reject(&mut self, offset: u64, reason: &str) {
        self.rejected += 1;
        tracing::warn!(offset, reason, "dropped a gateway command from the broker");
    }
}

impl fmt::Debug for LogCommandReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogCommandReader")
            .field("shards", &self.shards)
            .field("rejected", &self.rejected)
            .finish_non_exhaustive()
    }
}

/// A worker's [`CommandSink`] on a [`LogBroker`]: made by
/// [`LogConsumer::commands`]. Cheap to clone.
///
/// A member request is answered to the worker that sent it: when the
/// worker does not hold the guild's partition, the request names one it
/// holds as the reply partition, and the gateway process publishes the
/// chunks there. A worker that holds no partition gets no chunks (they go
/// to the guild's owner).
#[derive(Clone)]
pub struct LogCommands {
    broker: LogBroker,
    owned: Owned,
}

impl LogCommands {
    pub(super) fn new(broker: LogBroker, owned: Owned) -> Self {
        Self { broker, owned }
    }

    /// `None` (the guild's partition) when this consumer holds it or holds
    /// nothing, else the lowest partition it holds.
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

impl fmt::Debug for LogCommands {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogCommands")
            .field("broker", &self.broker)
            .finish_non_exhaustive()
    }
}

impl CommandSink for LogCommands {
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
