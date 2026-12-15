//! [`RedisConsumer`]: the worker side of the broker, an [`EventSource`].

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Mono};
use rda_gateway::pipeline::watermark::SeqToken;
use rda_gateway::source::command::CommandSink;
use rda_gateway::source::{
    Deliveries, Delivery, EventEnvelope, EventSource, PartitionHooks, SourceError, codec,
};
use rda_rt::tokio::{Cancellation, RealClock};
use rda_store::{Lease, LeaseStore, StoreError, StoreErrorKind};
use redis::aio::ConnectionManager;
use redis::{Script, Value};
use tokio::sync::mpsc;

use super::command::{Owned, RedisCommands};
use super::{EntryId, FIELD, RedisBroker};
use crate::{corrupt, millis, reply, script, unavailable};

/// `KEYS[1]` members; `ARGV[2]` this consumer, `ARGV[3]` TTL in ms. Marks
/// the consumer alive, drops the ones that stopped, and returns the live
/// ones.
static HEARTBEAT: LazyLock<Script> = LazyLock::new(|| {
    script(
        r"
local t = now()
redis.call('ZADD', KEYS[1], t + tonumber(ARGV[3]), ARGV[2])
redis.call('ZREMRANGEBYSCORE', KEYS[1], '-inf', t)
redis.call('PEXPIRE', KEYS[1], tonumber(ARGV[3]) * 4)
return redis.call('ZRANGE', KEYS[1], 0, -1)
",
    )
});

/// How long a stopping consumer waits for the acknowledgements of events
/// still being handled.
const ACK_GRACE: Duration = Duration::from_secs(10);
/// How long to wait before retrying after Redis failed.
const RETRY: Duration = Duration::from_secs(1);
/// How often a stopping consumer looks whether every token was dropped.
const SETTLE: Duration = Duration::from_millis(20);
/// Acknowledgements sent in one round trip at most.
const ACK_BATCH: usize = 256;

/// Counters of a [`RedisConsumer`], for metrics and tests; see
/// [`RedisConsumer::stats`].
#[derive(Debug, Default)]
pub struct ConsumerStats {
    delivered: AtomicU64,
    acknowledged: AtomicU64,
    duplicates: AtomicU64,
    rejected: AtomicU64,
    quarantined: AtomicU64,
    claimed: AtomicU64,
    rechecked: AtomicU64,
    fenced: AtomicU64,
    partitions: AtomicUsize,
}

impl ConsumerStats {
    /// Events handed to the pipeline (redeliveries included).
    pub fn delivered(&self) -> u64 {
        self.delivered.load(Ordering::Relaxed)
    }

    /// Events acknowledged to Redis after they were handled.
    pub fn acknowledged(&self) -> u64 {
        self.acknowledged.load(Ordering::Relaxed)
    }

    /// Events dropped because the group had handled them already.
    pub fn duplicates(&self) -> u64 {
        self.duplicates.load(Ordering::Relaxed)
    }

    /// Entries dropped because they were not valid envelopes or their MAC
    /// was missing or wrong. Anything above zero needs a look: a publisher
    /// with other keys, or someone writing to the streams.
    pub fn rejected(&self) -> u64 {
        self.rejected.load(Ordering::Relaxed)
    }

    /// Events moved to quarantine after failing too often.
    pub fn quarantined(&self) -> u64 {
        self.quarantined.load(Ordering::Relaxed)
    }

    /// Events claimed from a consumer that stopped or lost its partition.
    pub fn claimed(&self) -> u64 {
        self.claimed.load(Ordering::Relaxed)
    }

    /// Events delivered again from this consumer's own pending list,
    /// after their acknowledgement failed.
    pub fn rechecked(&self) -> u64 {
        self.rechecked.load(Ordering::Relaxed)
    }

    /// How often a partition stopped being read because its lease could
    /// not be renewed in time (self-fencing).
    pub fn fenced(&self) -> u64 {
        self.fenced.load(Ordering::Relaxed)
    }

    /// The partitions this consumer holds now.
    pub fn partitions(&self) -> usize {
        self.partitions.load(Ordering::Relaxed)
    }
}

/// A worker's consumer of the broker in one consumer group: an
/// [`EventSource`] for a client. Make it with [`RedisBroker::consumer`].
///
/// While it runs, the consumer
///
/// 1. announces itself in the group every third of the
///    [lease TTL](Self::lease_ttl) and takes the leases of its share of the
///    partitions (partition `p` goes to the `p mod n`-th of the `n` live
///    consumers, ordered by name), renewing them, and giving up those that
///    now belong to another consumer once its events there are handled;
/// 2. on taking a partition, claims the events another consumer left
///    pending there, quarantining those delivered
///    [too often](Self::max_attempts);
/// 3. reads new events of its partitions and hands them to the pipeline;
/// 4. acknowledges each event once its token is dropped, and records it as
///    handled for the [dedup window](Self::dedup_window). When an
///    acknowledgement cannot be written, it reads its own pending entries
///    of that partition again (those it is not handling) and delivers them
///    once more; the dedup record drops those already handled.
///
/// A partition whose lease was not renewed within 60% of the TTL (Redis
/// slow or unreachable, the process paused) is not read until a renewal
/// succeeds: before the lease can run out and move to another consumer,
/// this one stops reading it (self-fencing). The lease's fence token
/// increases with every new owner.
///
/// When stopped, it waits up to 10 seconds for the events still being
/// handled, then gives up its partitions and leaves the group, so the
/// other consumers take over at once. The partitions of a consumer that
/// crashed move after one lease TTL.
///
/// Clones share their counters; each clone joins as a consumer of its own
/// when run.
#[derive(Clone)]
pub struct RedisConsumer {
    broker: RedisBroker,
    group: Box<str>,
    name: Option<Box<str>>,
    lease_ttl: Duration,
    dedup_window: Duration,
    max_attempts: u32,
    batch: usize,
    block: Duration,
    clock: Option<Arc<dyn Clock>>,
    stats: Arc<ConsumerStats>,
    /// Told when partitions are taken and given up.
    hooks: Option<Arc<dyn PartitionHooks>>,
    /// The partitions held now, for the command sink's reply routing.
    owned: Owned,
    /// Acknowledgement round trips still to fail, to test the recovery.
    #[cfg(test)]
    fail_acks: Arc<std::sync::atomic::AtomicU32>,
    /// Whether lease renewals fail, to test self-fencing.
    #[cfg(test)]
    fail_renewals: Arc<std::sync::atomic::AtomicBool>,
}

impl RedisConsumer {
    pub(super) fn new(broker: RedisBroker, group: &str) -> Self {
        Self {
            broker,
            group: group.into(),
            name: None,
            lease_ttl: Duration::from_secs(15),
            dedup_window: Duration::from_secs(15 * 60),
            max_attempts: 3,
            batch: 128,
            block: Duration::from_millis(500),
            clock: None,
            stats: Arc::default(),
            hooks: None,
            owned: Owned::default(),
            #[cfg(test)]
            fail_acks: Arc::default(),
            #[cfg(test)]
            fail_renewals: Arc::default(),
        }
    }

    /// Names the consumer in the group (by default `consumer-<n>` with a
    /// number unique on the server). Names must be unique among the live
    /// consumers of a group; a restarted worker gets a new name by default,
    /// which is what you want.
    ///
    /// # Panics
    ///
    /// Panics when `name` is empty.
    #[must_use]
    pub fn name(mut self, name: &str) -> Self {
        assert!(!name.is_empty(), "a consumer name must not be empty");
        self.name = Some(name.into());
        self
    }

    /// How long a partition lease and the consumer's membership last
    /// without renewal (default 15 s, at least 1 s). The consumer renews
    /// every third of it; the partitions of a crashed consumer move after
    /// this long.
    #[must_use]
    pub fn lease_ttl(mut self, ttl: Duration) -> Self {
        self.lease_ttl = ttl.max(Duration::from_secs(1));
        self
    }

    /// How long a handled event is remembered, to drop repeats (default 15
    /// minutes, at least 1 s).
    #[must_use]
    pub fn dedup_window(mut self, window: Duration) -> Self {
        self.dedup_window = window.max(Duration::from_secs(1));
        self
    }

    /// After how many deliveries that were never acknowledged an event is
    /// moved to quarantine instead of being delivered again (default 3, at
    /// least 1): a poison event that crashes every worker handling it must
    /// not take the whole group down. The quarantine stream of a partition
    /// is `<prefix>{broker:<partition>}:quarantine`.
    #[must_use]
    pub fn max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = attempts.max(1);
        self
    }

    /// How long one read waits for new events (default 500 ms, between
    /// 10 ms and 5 s). Shorter notices new partitions sooner; it does not
    /// delay events.
    #[must_use]
    pub fn poll(mut self, block: Duration) -> Self {
        self.block = block.clamp(Duration::from_millis(10), Duration::from_secs(5));
        self
    }

    /// Calls `hooks` when the consumer takes a partition (and waits for it
    /// before reading the partition) and when it gives one up. A worker's
    /// client uses them to load the partition's guilds into its cache from
    /// the gateway process's snapshot, and to drop them again.
    #[must_use]
    pub fn hooks(mut self, hooks: Arc<dyn PartitionHooks>) -> Self {
        self.hooks = Some(hooks);
        self
    }

    /// Takes the time of its waits from `clock` (default: the real clock).
    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// The consumer's counters; take the `Arc` before handing the consumer
    /// to a client.
    pub fn stats(&self) -> Arc<ConsumerStats> {
        Arc::clone(&self.stats)
    }

    /// The sink for this consumer's gateway commands: it publishes them to
    /// the command streams of the gateway processes, and has the chunks of
    /// a member request published to a partition this consumer holds (see
    /// [`RedisCommands`]). The client takes it through
    /// [`EventSource::commands`] by itself.
    pub fn commands(&self) -> RedisCommands {
        RedisCommands::new(self.broker.clone(), Arc::clone(&self.owned))
    }
}

impl fmt::Debug for RedisConsumer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisConsumer")
            .field("broker", &self.broker)
            .field("group", &self.group)
            .field("name", &self.name)
            .field("lease_ttl", &self.lease_ttl)
            .finish_non_exhaustive()
    }
}

impl EventSource for RedisConsumer {
    fn run(
        self: Box<Self>,
        deliveries: Deliveries,
        cancel: Cancellation,
    ) -> BoxFuture<'static, Result<(), SourceError>> {
        Box::pin(async move {
            let clock = self
                .clock
                .clone()
                .unwrap_or_else(|| Arc::new(RealClock::new()));
            let Some((run, received)) = Run::start(*self, clock, &cancel).await else {
                return Ok(());
            };
            tokio::join!(
                run.assign(&cancel),
                run.read(&deliveries, &cancel),
                run.acknowledge(received, &cancel),
            );
            run.leave().await;
            Ok(())
        })
    }

    fn commands(&self) -> Option<Arc<dyn CommandSink>> {
        Some(Arc::new(RedisConsumer::commands(self)))
    }
}

/// A partition this consumer holds.
struct Held {
    lease: Lease,
    /// Events delivered and not yet acknowledged.
    in_flight: Arc<AtomicUsize>,
    /// Whether the events other consumers left pending were claimed.
    claimed: bool,
    /// Whether this consumer's own pending entries must be read again: an
    /// acknowledgement failed, so handled events may still be pending.
    recheck: bool,
    /// When the lease was last taken or renewed. Past 0.6 of the TTL
    /// without a renewal, the partition is not read (self-fencing): another
    /// consumer may take it once the lease runs out.
    renewed: Mono,
    /// Whether the partition is fenced now (counted once per fencing).
    fenced: bool,
    /// Whether the hooks were told about the partition (always, without
    /// hooks): only then is it read.
    warm: bool,
    /// Set when the partition belongs to another consumer now: no more
    /// reads; released once its events are handled, or at this time.
    leaving: Option<Mono>,
}

/// One acknowledgement for the acknowledging loop.
struct Ack {
    partition: u32,
    id: String,
    /// The handled record to write; `None` for an entry not handled (a
    /// repeat, or one that was dropped).
    seen: Option<String>,
}

/// Handled records of events in flight here, or handled and not yet
/// written: repeats of them are dropped before Redis knows.
type Recent = Arc<Mutex<HashSet<String>>>;

/// The entries (partition, ID) handed to the pipeline and not yet
/// finished: a recheck of the pending list skips them.
type Delivered = Arc<Mutex<HashSet<(u32, String)>>>;

/// Counts one delivered event as in flight, in its partition and in
/// total, until dropped: when its token is dropped, handled or not.
struct InFlight {
    /// The entry, in `delivered` while in flight.
    entry: (u32, String),
    delivered: Delivered,
    partition: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    /// The event's handled record, in `recent` until the event is handled
    /// and the record written, or until the event is left unfinished.
    record: Option<String>,
    recent: Recent,
}

impl InFlight {
    fn new(
        entry: (u32, String),
        delivered: Delivered,
        partition: Arc<AtomicUsize>,
        total: Arc<AtomicUsize>,
        record: String,
        recent: Recent,
    ) -> Self {
        delivered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(entry.clone());
        partition.fetch_add(1, Ordering::AcqRel);
        total.fetch_add(1, Ordering::AcqRel);
        recent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(record.clone());
        Self {
            entry,
            delivered,
            partition,
            total,
            record: Some(record),
            recent,
        }
    }

    /// The record, to be written and then forgotten by the acknowledging
    /// loop.
    fn handled(mut self) -> Option<String> {
        self.record.take()
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.delivered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.entry);
        self.partition.fetch_sub(1, Ordering::AcqRel);
        self.total.fetch_sub(1, Ordering::AcqRel);
        if let Some(record) = self.record.take() {
            self.recent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&record);
        }
    }
}

/// A stream entry read or claimed; its data is `None` when the entry was
/// trimmed meanwhile.
struct Entry {
    partition: u32,
    id: String,
    data: Option<Vec<u8>>,
    attempt: u32,
}

/// A running consumer.
struct Run {
    config: RedisConsumer,
    name: String,
    clock: Arc<dyn Clock>,
    held: Mutex<BTreeMap<u32, Held>>,
    acks: mpsc::UnboundedSender<Ack>,
    /// Tokens not yet dropped, over all partitions.
    outstanding: Arc<AtomicUsize>,
    recent: Recent,
    delivered: Delivered,
    /// A connection of its own: blocking reads would hold up the shared
    /// one.
    reader: ConnectionManager,
}

impl Run {
    /// Names the consumer, creates the group on every partition and opens
    /// the reading connection, retrying until Redis answers; `None` when
    /// cancelled first.
    async fn start(
        config: RedisConsumer,
        clock: Arc<dyn Clock>,
        cancel: &Cancellation,
    ) -> Option<(Self, mpsc::UnboundedReceiver<Ack>)> {
        loop {
            let attempt = async {
                let name = match &config.name {
                    Some(name) => name.to_string(),
                    None => {
                        let number: u64 = redis::cmd("INCR")
                            .arg(config.broker.shared("consumers"))
                            .query_async(&mut config.broker.store.connection())
                            .await
                            .map_err(unavailable)?;
                        format!("consumer-{number}")
                    }
                };
                create_groups(&config.broker, &config.group).await?;
                let reader = config
                    .broker
                    .store
                    .dedicated(config.block + Duration::from_secs(5))
                    .await?;
                Ok::<_, StoreError>((name, reader))
            };
            let result = tokio::select! {
                () = cancel.cancelled() => return None,
                result = attempt => result,
            };
            match result {
                Ok((name, reader)) => {
                    tracing::info!(consumer = %name, group = %config.group, "joined the broker");
                    let (acks, received) = mpsc::unbounded_channel();
                    let run = Self {
                        config,
                        name,
                        clock,
                        held: Mutex::default(),
                        acks,
                        outstanding: Arc::default(),
                        recent: Recent::default(),
                        delivered: Delivered::default(),
                        reader,
                    };
                    return Some((run, received));
                }
                Err(error) => {
                    tracing::warn!(%error, "cannot join the broker yet; retrying");
                    tokio::select! {
                        () = cancel.cancelled() => return None,
                        () = clock.sleep(RETRY) => {}
                    }
                }
            }
        }
    }

    fn held(&self) -> MutexGuard<'_, BTreeMap<u32, Held>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn members_key(&self) -> String {
        self.config
            .broker
            .shared(&format!("members:{}", self.config.group))
    }

    fn lease_key(&self, partition: u32) -> String {
        format!("broker:{}:partition:{partition}", self.config.group)
    }

    /// The membership and lease loop.
    async fn assign(&self, cancel: &Cancellation) {
        let every = self.config.lease_ttl / 3;
        while !cancel.is_cancelled() {
            if let Err(error) = self.rebalance().await {
                tracing::warn!(%error, "assigning the broker's partitions failed; retrying");
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.clock.sleep(every) => {}
            }
        }
    }

    /// Renews the membership and the leases, and moves partitions towards
    /// this consumer's share.
    async fn rebalance(&self) -> Result<(), StoreError> {
        let store = &self.config.broker.store;
        let ttl = self.config.lease_ttl;
        let members: Value = HEARTBEAT
            .key(self.members_key())
            .arg(store.now_arg())
            .arg(&self.name)
            .arg(millis(ttl))
            .invoke_async(&mut store.connection())
            .await
            .map_err(unavailable)?;
        let mut members = reply::array(members, "members")?
            .into_iter()
            .map(|member| reply::text(member, "members"))
            .collect::<Result<Vec<_>, _>>()?;
        members.sort_unstable();
        let Some(index) = members.iter().position(|member| *member == self.name) else {
            return Ok(());
        };
        let count = u32::try_from(members.len()).unwrap_or(u32::MAX);
        let index = u32::try_from(index).unwrap_or(0);
        let mine = |partition: u32| partition % count == index;
        let now = self.clock.mono();
        let held: Vec<(u32, Lease, usize, Option<Mono>)> = self
            .held()
            .iter()
            .map(|(&partition, held)| {
                let in_flight = held.in_flight.load(Ordering::Acquire);
                (partition, held.lease.clone(), in_flight, held.leaving)
            })
            .collect();
        for (partition, lease, in_flight, leaving) in held {
            let leaving = match leaving {
                None if !mine(partition) => {
                    // Stop reading, and give it up once its events are
                    // handled (or after half a TTL).
                    let deadline = now.saturating_add(ttl / 2);
                    if let Some(held) = self.held().get_mut(&partition) {
                        held.leaving = Some(deadline);
                    }
                    Some(deadline)
                }
                leaving => leaving,
            };
            if let Some(deadline) = leaving
                && (in_flight == 0 || now >= deadline)
            {
                self.held().remove(&partition);
                self.released(partition);
                store.release(&lease).await?;
                continue;
            }
            #[cfg(test)]
            if self.config.fail_renewals.load(Ordering::Acquire) {
                return Err(StoreError::unavailable("redis: injected failure"));
            }
            match store.renew(&lease, ttl).await {
                Ok(lease) => {
                    if let Some(held) = self.held().get_mut(&partition) {
                        held.lease = lease;
                        held.renewed = now;
                    }
                }
                Err(error) if error.kind() == StoreErrorKind::Conflict => {
                    tracing::warn!(partition, "lost a broker partition's lease; stopping there");
                    self.held().remove(&partition);
                    self.released(partition);
                }
                Err(error) => return Err(error),
            }
        }
        for partition in (0..self.config.broker.partitions).filter(|&p| mine(p)) {
            if self.held().contains_key(&partition) {
                continue;
            }
            let lease = store
                .acquire(&self.lease_key(partition), &self.name, ttl)
                .await?;
            if let Some(lease) = lease {
                tracing::debug!(partition, fence = lease.fence, "took a broker partition");
                self.held().insert(
                    partition,
                    Held {
                        lease,
                        in_flight: Arc::default(),
                        claimed: false,
                        recheck: false,
                        renewed: self.clock.mono(),
                        fenced: false,
                        warm: self.config.hooks.is_none(),
                        leaving: None,
                    },
                );
            }
        }
        self.publish_owned();
        Ok(())
    }

    /// Tells the hooks that `partition` is no longer read.
    fn released(&self, partition: u32) {
        if let Some(hooks) = &self.config.hooks {
            hooks.released(partition, self.config.broker.partitions);
        }
    }

    /// Runs the hooks of the partitions taken since the last read, side by
    /// side, and marks them readable; whether there were any.
    async fn warm_up(&self, now: Mono) -> bool {
        let Some(hooks) = &self.config.hooks else {
            return false;
        };
        let cold: Vec<u32> = self
            .held()
            .iter()
            .filter(|(_, held)| !held.warm && self.live(held, now))
            .map(|(&partition, _)| partition)
            .collect();
        if cold.is_empty() {
            return false;
        }
        let partitions = self.config.broker.partitions;
        let mut warming = tokio::task::JoinSet::new();
        for &partition in &cold {
            warming.spawn(hooks.acquired(partition, partitions));
        }
        while warming.join_next().await.is_some() {}
        let mut held = self.held();
        for partition in cold {
            if let Some(held) = held.get_mut(&partition) {
                held.warm = true;
            }
        }
        true
    }

    /// Whether `held` may be read now: [live](Self::live), and the hooks
    /// were told about it.
    fn readable(&self, held: &Held, now: Mono) -> bool {
        held.warm && self.live(held, now)
    }

    /// Whether `held` may be read: not being given up, and its lease
    /// renewed recently enough that no other consumer can have it.
    fn live(&self, held: &Held, now: Mono) -> bool {
        // 0.6 of the TTL, as shard leases use: the rest is margin for
        // clock drift between this process and Redis.
        let fence_at = held
            .renewed
            .saturating_add(self.config.lease_ttl.mul_f64(0.6));
        held.leaving.is_none() && now < fence_at
    }

    /// Shares the partitions held now with the command sink and the stats.
    fn publish_owned(&self) {
        let now = self.clock.mono();
        let (count, live) = {
            let held = self.held();
            let live: BTreeSet<u32> = held
                .iter()
                .filter(|(_, held)| self.live(held, now))
                .map(|(&partition, _)| partition)
                .collect();
            (held.len(), live)
        };
        self.config.stats.partitions.store(count, Ordering::Relaxed);
        *self
            .config
            .owned
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = live;
    }

    /// The reading loop.
    async fn read(&self, deliveries: &Deliveries, cancel: &Cancellation) {
        while !cancel.is_cancelled() && !deliveries.is_closed() {
            // Cancelling a read loses nothing: entries it may have taken
            // stay pending and are claimed by the partition's next owner.
            let result = tokio::select! {
                () = cancel.cancelled() => return,
                result = self.read_once() => result,
            };
            let entries = match result {
                Ok(Some(entries)) => entries,
                Ok(None) => {
                    tokio::select! {
                        () = cancel.cancelled() => return,
                        () = self.clock.sleep(self.config.block) => {}
                    }
                    continue;
                }
                Err(error) => {
                    tracing::warn!(%error, "reading from the broker failed; retrying");
                    tokio::select! {
                        () = cancel.cancelled() => return,
                        () = self.clock.sleep(RETRY) => {}
                    }
                    continue;
                }
            };
            if !self.deliver(entries, deliveries).await {
                return;
            }
        }
    }

    /// Claims what other consumers left pending in a newly held partition,
    /// or reads new events of the held partitions; `None` when no
    /// partition is held.
    async fn read_once(&self) -> Result<Option<Vec<Entry>>, StoreError> {
        let now = self.clock.mono();
        for (&partition, held) in self.held().iter_mut() {
            let fenced = held.leaving.is_none() && !self.live(held, now);
            if fenced && !held.fenced {
                tracing::warn!(
                    partition,
                    "a broker partition's lease was not renewed in time; not reading it until it is"
                );
                self.config.stats.fenced.fetch_add(1, Ordering::Relaxed);
            }
            held.fenced = fenced;
        }
        // A partition taken over is read only once the consumer's state
        // (its cache) has caught up with it.
        if self.warm_up(now).await {
            return Ok(Some(Vec::new()));
        }
        let unclaimed = self
            .held()
            .iter()
            .find(|(_, held)| (!held.claimed || held.recheck) && self.readable(held, now))
            .map(|(&partition, held)| (partition, held.claimed));
        if let Some((partition, claimed)) = unclaimed {
            // First what other consumers left; later, after a failed
            // acknowledgement, what this one left.
            let own = claimed;
            if let Some(held) = self.held().get_mut(&partition) {
                held.recheck = false;
            }
            let entries = match self.claim(partition, own).await {
                Ok(entries) => entries,
                Err(error) => {
                    if own && let Some(held) = self.held().get_mut(&partition) {
                        held.recheck = true;
                    }
                    return Err(error);
                }
            };
            if let Some(held) = self.held().get_mut(&partition) {
                held.claimed = true;
            }
            return Ok(Some(entries));
        }
        let partitions: Vec<u32> = self
            .held()
            .iter()
            .filter(|(_, held)| self.readable(held, now))
            .map(|(&partition, _)| partition)
            .collect();
        if partitions.is_empty() {
            return Ok(None);
        }
        let broker = &self.config.broker;
        let mut command = redis::cmd("XREADGROUP");
        command
            .arg("GROUP")
            .arg(&*self.config.group)
            .arg(&self.name)
            .arg("COUNT")
            .arg(self.config.batch)
            .arg("BLOCK")
            .arg(millis(self.config.block))
            .arg("STREAMS");
        for &partition in &partitions {
            command.arg(broker.stream(partition));
        }
        for _ in &partitions {
            command.arg(">");
        }
        let value: Value = command
            .query_async(&mut self.reader.clone())
            .await
            .map_err(unavailable)?;
        let mut entries = Vec::new();
        for (stream, items) in streams(value)? {
            let Some(&partition) = partitions
                .iter()
                .find(|&&partition| broker.stream(partition) == stream)
            else {
                continue;
            };
            entries.extend(items.into_iter().map(|(id, data)| Entry {
                partition,
                id,
                data,
                attempt: 0,
            }));
        }
        Ok(Some(entries))
    }

    /// Claims the events of `partition` that other consumers left pending,
    /// or with `own`, those this consumer left pending and is not handling
    /// (their acknowledgement failed); moves those delivered too often to
    /// quarantine.
    async fn claim(&self, partition: u32, own: bool) -> Result<Vec<Entry>, StoreError> {
        let broker = &self.config.broker;
        let stream = broker.stream(partition);
        let mut connection = broker.store.connection();
        let mut out = Vec::new();
        let mut start = "-".to_owned();
        loop {
            let value: Value = redis::cmd("XPENDING")
                .arg(&stream)
                .arg(&*self.config.group)
                .arg(&start)
                .arg("+")
                .arg(256)
                .query_async(&mut connection)
                .await
                .map_err(unavailable)?;
            let pending = pending(value)?;
            let Some((last, _, _)) = pending.last() else {
                break;
            };
            start = format!("({last}");
            let foreign: Vec<&(String, String, u64)> = {
                let delivered = self
                    .delivered
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                pending
                    .iter()
                    .filter(|(id, owner, _)| {
                        if own {
                            *owner == self.name && !delivered.contains(&(partition, id.clone()))
                        } else {
                            *owner != self.name
                        }
                    })
                    .collect()
            };
            if foreign.is_empty() {
                continue;
            }
            let mut command = redis::cmd("XCLAIM");
            command
                .arg(&stream)
                .arg(&*self.config.group)
                .arg(&self.name)
                .arg(0);
            for (id, _, _) in &foreign {
                command.arg(id);
            }
            let claimed: Value = command
                .query_async(&mut connection)
                .await
                .map_err(unavailable)?;
            for (id, data) in entries(claimed)? {
                let attempts = foreign
                    .iter()
                    .find(|(pending, _, _)| *pending == id)
                    .map_or(0, |(_, _, count)| *count);
                let counter = if own {
                    &self.config.stats.rechecked
                } else {
                    &self.config.stats.claimed
                };
                counter.fetch_add(1, Ordering::Relaxed);
                if attempts >= u64::from(self.config.max_attempts) {
                    self.quarantine(partition, &id, data, attempts).await?;
                    continue;
                }
                out.push(Entry {
                    partition,
                    id,
                    data,
                    attempt: u32::try_from(attempts).unwrap_or(u32::MAX),
                });
            }
        }
        Ok(out)
    }

    /// Moves an entry to the quarantine stream of its partition.
    async fn quarantine(
        &self,
        partition: u32,
        id: &str,
        data: Option<Vec<u8>>,
        attempts: u64,
    ) -> Result<(), StoreError> {
        let broker = &self.config.broker;
        tracing::error!(
            partition,
            id,
            attempts,
            "a broker event failed too often and was quarantined"
        );
        let mut pipe = redis::pipe();
        pipe.cmd("XADD")
            .arg(broker.quarantine(partition))
            .arg("MAXLEN")
            .arg("~")
            .arg(broker.max_len)
            .arg("*")
            .arg(FIELD)
            .arg(data.unwrap_or_default())
            .arg("id")
            .arg(id)
            .arg("attempts")
            .arg(attempts)
            .ignore();
        pipe.cmd("XACK")
            .arg(broker.stream(partition))
            .arg(&*self.config.group)
            .arg(id)
            .ignore();
        pipe.query_async::<()>(&mut broker.store.connection())
            .await
            .map_err(unavailable)?;
        self.config
            .stats
            .quarantined
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Decodes `entries`, drops repeats and invalid ones, and delivers the
    /// rest. Returns `false` once the pipeline stopped.
    async fn deliver(&self, entries: Vec<Entry>, deliveries: &Deliveries) -> bool {
        let broker = &self.config.broker;
        let mut decoded = Vec::with_capacity(entries.len());
        for entry in entries {
            let envelope = entry
                .data
                .as_deref()
                .ok_or(codec::DecodeError::Malformed)
                .and_then(|data| codec::decode(data, broker.keys.as_ref()));
            match envelope {
                Ok(mut envelope) => {
                    envelope.partition = entry.partition;
                    envelope.attempt = entry.attempt;
                    decoded.push((entry.id, envelope));
                }
                Err(error) => {
                    tracing::warn!(
                        partition = entry.partition,
                        id = %entry.id,
                        %error,
                        "dropped a broker entry"
                    );
                    self.config.stats.rejected.fetch_add(1, Ordering::Relaxed);
                    let _ = self.acks.send(Ack {
                        partition: entry.partition,
                        id: entry.id,
                        seen: None,
                    });
                }
            }
        }
        // In flight here, or handled and not yet recorded in Redis. Looked
        // at before Redis: a record leaves `recent` only after it was
        // written, so an event is caught by one check or the other.
        let recent: Vec<bool> = {
            let recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
            decoded
                .iter()
                .map(|(_, envelope)| recent.contains(&broker.seen(&self.config.group, envelope)))
                .collect()
        };
        let seen = self.seen(&decoded).await;
        for (((id, envelope), seen), recent) in decoded.into_iter().zip(seen).zip(recent) {
            let partition = envelope.partition;
            let record = broker.seen(&self.config.group, &envelope);
            let seen = seen
                || recent
                || self
                    .recent
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .contains(&record);
            if seen {
                self.config.stats.duplicates.fetch_add(1, Ordering::Relaxed);
                let _ = self.acks.send(Ack {
                    partition,
                    id,
                    seen: None,
                });
                continue;
            }
            let Some(in_flight) = self
                .held()
                .get(&partition)
                .map(|held| Arc::clone(&held.in_flight))
            else {
                // Lost meanwhile: the new owner claims it.
                continue;
            };
            let in_flight = InFlight::new(
                (partition, id.clone()),
                Arc::clone(&self.delivered),
                in_flight,
                Arc::clone(&self.outstanding),
                record,
                Arc::clone(&self.recent),
            );
            let acks = self.acks.clone();
            // The entry ID orders the guild's events for the cache: a
            // snapshot from the publisher records the same IDs.
            let order = EntryId::parse(&id);
            let mut token = SeqToken::external(envelope.session_epoch, envelope.seq, move || {
                let seen = in_flight.handled();
                let _ = acks.send(Ack {
                    partition,
                    id,
                    seen,
                });
            });
            if let Some(order) = order {
                token = token.ordered_at(order.millis, order.seq);
            }
            self.config.stats.delivered.fetch_add(1, Ordering::Relaxed);
            if let Err(delivery) = deliveries.send(Delivery::new(envelope, token)).await {
                delivery.leave_unfinished();
                return false;
            }
        }
        true
    }

    /// Whether the group handled each envelope already; when Redis fails,
    /// none counts as handled (delivery is at least once).
    async fn seen(&self, decoded: &[(String, EventEnvelope)]) -> Vec<bool> {
        if decoded.is_empty() {
            return Vec::new();
        }
        let broker = &self.config.broker;
        let mut pipe = redis::pipe();
        for (_, envelope) in decoded {
            pipe.cmd("EXISTS")
                .arg(broker.seen(&self.config.group, envelope));
        }
        match pipe
            .query_async::<Vec<i64>>(&mut broker.store.connection())
            .await
        {
            Ok(found) => found.into_iter().map(|count| count > 0).collect(),
            Err(error) => {
                tracing::warn!(%error, "cannot check which broker events were handled");
                vec![false; decoded.len()]
            }
        }
    }

    /// The acknowledging loop. After cancellation it goes on until every
    /// token was dropped, for at most [`ACK_GRACE`].
    async fn acknowledge(&self, mut received: mpsc::UnboundedReceiver<Ack>, cancel: &Cancellation) {
        let mut deadline: Option<Mono> = None;
        loop {
            if deadline.is_none() && cancel.is_cancelled() {
                deadline = Some(self.clock.mono().saturating_add(ACK_GRACE));
            }
            let first = match deadline {
                None => tokio::select! {
                    ack = received.recv() => ack,
                    () = cancel.cancelled() => continue,
                },
                Some(at) => {
                    if let Ok(ack) = received.try_recv() {
                        Some(ack)
                    } else if self.outstanding.load(Ordering::Acquire) == 0
                        || self.clock.mono() >= at
                    {
                        return;
                    } else {
                        tokio::select! {
                            ack = received.recv() => ack,
                            () = self.clock.sleep(SETTLE) => continue,
                        }
                    }
                }
            };
            let Some(first) = first else { return };
            let mut batch = vec![first];
            while batch.len() < ACK_BATCH {
                match received.try_recv() {
                    Ok(ack) => batch.push(ack),
                    Err(_) => break,
                }
            }
            for attempt in 1..=3 {
                let sent = self.send_acks(&batch).await;
                if sent.is_ok() || attempt == 3 {
                    let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
                    for seen in batch.iter().filter_map(|ack| ack.seen.as_ref()) {
                        recent.remove(seen);
                    }
                }
                match sent {
                    Ok(()) => break,
                    Err(error) if attempt < 3 => {
                        tracing::warn!(%error, "acknowledging broker events failed; retrying");
                        self.clock.sleep(RETRY).await;
                    }
                    // Left pending: read again from this consumer's pending
                    // list (or claimed by the partition's next owner), and
                    // dropped as a repeat if the handled record was written.
                    Err(error) => {
                        tracing::error!(
                            %error,
                            events = batch.len(),
                            "could not acknowledge broker events; they will be read again"
                        );
                        let mut held = self.held();
                        for ack in &batch {
                            if let Some(held) = held.get_mut(&ack.partition) {
                                held.recheck = true;
                            }
                        }
                    }
                }
            }
        }
    }

    async fn send_acks(&self, batch: &[Ack]) -> Result<(), StoreError> {
        #[cfg(test)]
        if self
            .config
            .fail_acks
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            return Err(StoreError::unavailable("redis: injected failure"));
        }
        let broker = &self.config.broker;
        let mut pipe = redis::pipe();
        for ack in batch {
            // The record first: if the acknowledgement is lost, the event
            // comes back and is dropped as a repeat.
            if let Some(seen) = &ack.seen {
                pipe.cmd("SET")
                    .arg(seen)
                    .arg(1)
                    .arg("PX")
                    .arg(millis(self.config.dedup_window))
                    .ignore();
            }
            pipe.cmd("XACK")
                .arg(broker.stream(ack.partition))
                .arg(&*self.config.group)
                .arg(&ack.id)
                .ignore();
        }
        pipe.query_async::<()>(&mut broker.store.connection())
            .await
            .map_err(unavailable)?;
        let handled = batch.iter().filter(|ack| ack.seen.is_some()).count();
        self.config.stats.acknowledged.fetch_add(
            u64::try_from(handled).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        Ok(())
    }

    /// Gives up every partition and leaves the group.
    async fn leave(&self) {
        let store = &self.config.broker.store;
        let leases: Vec<Lease> = std::mem::take(&mut *self.held())
            .into_values()
            .map(|held| held.lease)
            .collect();
        for lease in leases {
            if let Err(error) = store.release(&lease).await {
                tracing::warn!(%error, "cannot release a broker partition; it moves after its TTL");
            }
        }
        self.config.stats.partitions.store(0, Ordering::Relaxed);
        self.config
            .owned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let left: Result<(), _> = redis::cmd("ZREM")
            .arg(self.members_key())
            .arg(&self.name)
            .query_async(&mut store.connection())
            .await;
        if left.is_err() {
            tracing::warn!("cannot leave the broker group; the membership ends after its TTL");
        }
        tracing::info!(consumer = %self.name, "left the broker");
    }
}

/// Creates the consumer group on every partition stream, reading from the
/// start of the stream; groups that exist are kept.
async fn create_groups(broker: &RedisBroker, group: &str) -> Result<(), StoreError> {
    let mut connection = broker.store.connection();
    for partition in 0..broker.partitions {
        let created: Result<(), _> = redis::cmd("XGROUP")
            .arg("CREATE")
            .arg(broker.stream(partition))
            .arg(group)
            .arg("0")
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

/// Stream entries of one stream and their data.
type Items = Vec<(String, Option<Vec<u8>>)>;

/// An `XREADGROUP` reply: each stream's name and entries.
pub(super) fn streams(value: Value) -> Result<Vec<(String, Items)>, StoreError> {
    let pairs: Vec<(Value, Value)> = match value {
        Value::Nil => return Ok(Vec::new()),
        Value::Map(pairs) => pairs,
        value => reply::array(value, "XREADGROUP")?
            .into_iter()
            .map(|stream| {
                let mut parts = reply::array(stream, "XREADGROUP")?.into_iter();
                match (parts.next(), parts.next()) {
                    (Some(name), Some(items)) => Ok((name, items)),
                    _ => Err(corrupt("XREADGROUP")),
                }
            })
            .collect::<Result<_, StoreError>>()?,
    };
    pairs
        .into_iter()
        .map(|(name, items)| Ok((reply::text(name, "XREADGROUP")?, entries(items)?)))
        .collect()
}

/// Stream entries `[[id, [field, value, ..]], ..]`; an entry without a body
/// (trimmed) has no data.
fn entries(value: Value) -> Result<Items, StoreError> {
    let mut out = Vec::new();
    for entry in reply::array(value, "stream entries")? {
        let mut parts = reply::array(entry, "stream entry")?.into_iter();
        let Some(id) = parts.next() else { continue };
        let id = reply::text(id, "stream entry")?;
        let data = match parts.next() {
            Some(Value::Nil) | None => None,
            Some(fields) => {
                let mut fields = reply::array(fields, "stream entry")?.into_iter();
                let mut data = None;
                while let (Some(name), Some(value)) = (fields.next(), fields.next()) {
                    if reply::bytes(name, "stream entry")? == FIELD.as_bytes() {
                        data = Some(reply::bytes(value, "stream entry")?);
                    }
                }
                data
            }
        };
        out.push((id, data));
    }
    Ok(out)
}

/// An extended `XPENDING` reply as `(id, consumer, deliveries)`.
fn pending(value: Value) -> Result<Vec<(String, String, u64)>, StoreError> {
    reply::array(value, "XPENDING")?
        .into_iter()
        .map(|item| {
            let mut parts = reply::array(item, "XPENDING")?.into_iter();
            match (parts.next(), parts.next(), parts.next(), parts.next()) {
                (Some(id), Some(owner), Some(_idle), Some(count)) => Ok((
                    reply::text(id, "XPENDING")?,
                    reply::text(owner, "XPENDING")?,
                    u64::try_from(reply::int(&count, "XPENDING")?).unwrap_or(0),
                )),
                _ => Err(corrupt("XPENDING")),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    //! Against a real Redis server, when `RDA_TEST_REDIS_URL` is set (for
    //! example `redis://127.0.0.1:6379/15`); they pass trivially otherwise.

    use bytes::Bytes;
    use rda_base::time::Wall;
    use tokio::time::timeout;

    use super::*;
    use crate::RedisStore;

    const LIMIT: Duration = Duration::from_secs(30);

    async fn eventually(mut condition: impl FnMut() -> bool) {
        let clock = RealClock::new();
        timeout(LIMIT, async {
            while !condition() {
                clock.sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the condition holds in time");
    }

    #[tokio::test]
    async fn a_partition_whose_lease_is_not_renewed_is_not_read() {
        let Ok(url) = std::env::var("RDA_TEST_REDIS_URL") else {
            return;
        };
        let clock = RealClock::new();
        let prefix = format!(
            "rda-test:broker-fence:{}:",
            rda_base::time::Clock::wall(&clock).as_unix_millis()
        );
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let broker = RedisBroker::new(store.clone()).partitions(1);
        let consumer = broker
            .consumer("bot")
            .name("a")
            .lease_ttl(Duration::from_secs(3))
            .poll(Duration::from_millis(50));
        let stats = consumer.stats();
        let fail = Arc::clone(&consumer.fail_renewals);
        let (deliveries, mut received) = Deliveries::channel(8);
        let cancel = Cancellation::new();
        let task = tokio::spawn({
            let cancel = cancel.clone();
            async move { Box::new(consumer).run(deliveries, cancel).await }
        });
        eventually(|| stats.partitions() == 1).await;
        fail.store(true, Ordering::Release);
        eventually(|| stats.fenced() == 1).await;
        let raw = Bytes::from_static(br#"{"op":0,"s":1,"t":"TYPING_START","d":{}}"#);
        let envelope = EventEnvelope::new(0, "s", 1, 1, 0, "TYPING_START", raw, Wall::UNIX_EPOCH);
        broker.publish(&[envelope]).await.unwrap();
        assert!(
            timeout(Duration::from_millis(300), received.recv())
                .await
                .is_err(),
            "a fenced partition is not read"
        );
        // Renewed again: reading resumes.
        fail.store(false, Ordering::Release);
        let delivery = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
        assert_eq!(delivery.envelope.seq, 1);
        drop(delivery);
        eventually(|| stats.acknowledged() == 1).await;
        cancel.cancel();
        task.await.unwrap().unwrap();
        delete(&store, &prefix).await;
    }

    async fn delete(store: &RedisStore, prefix: &str) {
        let keys: Vec<String> = redis::cmd("KEYS")
            .arg(format!("{prefix}*"))
            .query_async(&mut store.connection())
            .await
            .unwrap();
        if !keys.is_empty() {
            let _: () = redis::cmd("DEL")
                .arg(keys)
                .query_async(&mut store.connection())
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn events_whose_acknowledgement_failed_are_read_again() {
        let Ok(url) = std::env::var("RDA_TEST_REDIS_URL") else {
            return;
        };
        let clock = RealClock::new();
        let prefix = format!(
            "rda-test:broker-recheck:{}:",
            rda_base::time::Clock::wall(&clock).as_unix_millis()
        );
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let broker = RedisBroker::new(store.clone()).partitions(1);
        let consumer = broker
            .consumer("bot")
            .name("a")
            .lease_ttl(Duration::from_secs(3))
            .poll(Duration::from_millis(50));
        let stats = consumer.stats();
        // Every attempt of the first acknowledgement fails.
        consumer.fail_acks.store(3, Ordering::Release);
        let (deliveries, mut received) = Deliveries::channel(8);
        let cancel = Cancellation::new();
        let task = tokio::spawn({
            let cancel = cancel.clone();
            async move { Box::new(consumer).run(deliveries, cancel).await }
        });
        eventually(|| stats.partitions() == 1).await;
        let raw = Bytes::from_static(br#"{"op":0,"s":1,"t":"TYPING_START","d":{}}"#);
        let envelope = EventEnvelope::new(0, "s", 1, 1, 0, "TYPING_START", raw, Wall::UNIX_EPOCH);
        broker.publish(&[envelope]).await.unwrap();

        let first = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
        assert_eq!(first.envelope.seq, 1);
        drop(first);
        // The acknowledgement failed, so the event comes back from this
        // consumer's own pending list, and is acknowledged this time.
        let again = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
        assert_eq!((again.envelope.seq, again.envelope.attempt), (1, 1));
        assert_eq!(stats.rechecked(), 1);
        drop(again);
        eventually(|| stats.acknowledged() == 1).await;
        let pending: Value = redis::cmd("XPENDING")
            .arg(broker.stream(0))
            .arg("bot")
            .query_async(&mut store.connection())
            .await
            .unwrap();
        let count = reply::array(pending, "XPENDING")
            .unwrap()
            .into_iter()
            .next()
            .map(|count| reply::int(&count, "XPENDING").unwrap());
        assert_eq!(count, Some(0), "nothing is left pending");

        cancel.cancel();
        task.await.unwrap().unwrap();
        delete(&store, &prefix).await;
    }
}
