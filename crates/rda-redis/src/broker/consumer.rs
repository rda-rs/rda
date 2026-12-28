//! [`RedisConsumer`]: the worker side of the broker, an [`EventSource`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Boot, Clock, Mono};
use rda_base::trace::{TRACEPARENT, TraceContext};
use rda_gateway::pipeline::watermark::SeqToken;
use rda_gateway::source::command::CommandSink;
use rda_gateway::source::{
    Deliveries, Delivery, EventEnvelope, EventSource, PartitionHooks, SourceError, codec,
    is_passing,
};
use rda_rt::tokio::{Cancellation, RealClock};
use rda_store::{Hold, Lease, LeaseStore, Renewal, StoreError};
use redis::{Script, Value};
use tokio::sync::{Notify, mpsc};
use tokio::task::{JoinError, JoinSet};

use super::command::{Owned, RedisCommands};
use super::{EntryId, FIELD, RedisBroker};
use crate::connection::Connection;
use crate::{corrupt, millis, reply, script, script_ttl, unavailable};

/// `KEYS[1]` the quarantine and `[2]` the stream of a partition; `ARGV[1]`
/// the group, `[2]` the entry's ID, `[3]` about how many entries the
/// quarantine keeps, and then the fields of the new entry. Acknowledges the
/// entry only when it was added: Redis refuses `XADD`, but not `XACK`, when it
/// is out of memory or the user may not write to the quarantine, and the script
/// ends at the first command that fails.
static QUARANTINE: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"
redis.call('XADD', KEYS[1], 'MAXLEN', '~', ARGV[3], '*', unpack(ARGV, 4))
return redis.call('XACK', KEYS[2], ARGV[1], ARGV[2])
",
    )
});

/// `KEYS[1]` the stream of a partition; `ARGV[1]` the group, `[2]` the consumer,
/// and then pairs of an entry's ID and the delivery count it gets. Skips
/// entries that are not pending at this consumer. `JUSTID`: claiming an entry
/// this way does not count as a delivery.
static UNCOUNT: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"
for i = 3, #ARGV, 2 do
  local id = ARGV[i]
  if #redis.call('XPENDING', KEYS[1], ARGV[1], id, id, 1, ARGV[2]) > 0 then
    redis.call('XCLAIM', KEYS[1], ARGV[1], ARGV[2], 0, id, 'RETRYCOUNT', ARGV[i + 1], 'JUSTID')
  end
end
",
    )
});
/// How many entries one call of [`UNCOUNT`] looks at.
const RESET_BATCH: usize = 256;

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

/// What a task that renews a partition's lease returns: the partition, when
/// it asked, and the answer of the store.
type Renewed = (u32, Boot, Result<Lease, StoreError>);

/// How long a stopping consumer waits for the acknowledgements of events
/// still being handled.
const ACK_GRACE: Duration = Duration::from_secs(10);
/// How long a stopping consumer waits for Redis to take one lease back, or a
/// group of acknowledgements.
const STORE_GRACE: Duration = Duration::from_secs(2);
/// How long a stopping consumer takes at most to give up its partitions and to
/// leave the group.
const LEAVE_GRACE: Duration = Duration::from_secs(5);
/// How long to wait before retrying after Redis failed.
const RETRY: Duration = Duration::from_secs(1);
/// How often a stopping consumer looks whether every token was dropped.
const SETTLE: Duration = Duration::from_millis(20);
/// Acknowledgements sent in one round trip at most.
const ACK_BATCH: usize = 256;
/// How many leases are renewed or given back at once.
const RENEWALS: usize = 32;
/// The longest a read waits for new events (the upper bound of
/// [`RedisConsumer::poll`]).
const MAX_POLL: Duration = Duration::from_secs(5);
/// On a Redis Cluster, the first wait after a read that found nothing.
const CLUSTER_MIN_POLL: Duration = Duration::from_millis(10);
/// On a Redis Cluster, the longest wait after a read that found nothing:
/// how late an event can be read once the streams were idle.
const CLUSTER_MAX_POLL: Duration = Duration::from_millis(250);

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
///    now belong to another consumer (see
///    [Handing a partition over](#handing-a-partition-over));
/// 2. on taking a partition, claims the events left pending there (by
///    other consumers, or by itself in an earlier hold), quarantining those
///    delivered [too often](Self::max_attempts);
/// 3. reads new events of its partitions and hands them to the pipeline.
///    For a while after taking a partition, it also looks below the first
///    new event of every read for older events still pending at another
///    consumer, and claims and delivers those first: a late read of the
///    previous owner may have taken them (see [Order](#order));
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
/// # Handing a partition over
///
/// When a partition belongs to another consumer after a rebalance, this
/// one stops handing out its events at once, even in the middle of a
/// read's batch and also the event it is waiting to fit into a full
/// pipeline: a slow handler does not hold the handover up. The events of
/// the batch it did not hand out stay pending at this consumer, with
/// their delivery counts set back to what they were before it read them,
/// so the next owner claims them as first deliveries. The partition keeps
/// its lease until no read listing it is outstanding, its entries were
/// handed out or left pending, and every event handed out was
/// acknowledged, or half a TTL has passed; only then is it given up.
///
/// Events still being handled when half a TTL has passed are claimed and
/// delivered again by the next owner: that is the one case in which a
/// partition's events are handled in two places at once. Their late
/// acknowledgements from this consumer are harmless: an event is
/// acknowledged only once it was handled, with its handled record written
/// first, so removing the entry from the pending list while the next owner
/// handles it again loses nothing (the next owner's own acknowledgement
/// then finds nothing to do).
///
/// A fenced partition (see above) likewise stops being handed out at
/// once; its remaining events are read again from this consumer's
/// pending list, before any new one, once its lease is renewed.
///
/// # Order
///
/// The events of a partition are delivered in stream order, also while
/// the partition moves between consumers. Redis hands a new entry to
/// whichever consumer's `XREADGROUP` asks first, and makes it pending at
/// that consumer, so a handover has to make sure that the new owner
/// delivers every entry the old owner took before any entry it reads
/// itself:
///
/// - The old owner gives a partition up only once no read listing it is
///   outstanding and it has stopped handing out the entries such a read
///   returned (see [Handing a partition over](#handing-a-partition-over)).
///   What it did not hand out, and what it handed out without an
///   acknowledgement yet, stays pending at it.
/// - The new owner claims everything left pending in the partition when
///   it takes it, in ID order and before its first read of new entries.
///   This also covers a read that failed or was cancelled while Redis
///   still had it blocked, and an old owner that crashed. For the larger
///   of one lease TTL and 10 seconds after that, it also checks every
///   read: entries of the partition older than the first one read and
///   pending at another consumer are claimed and delivered before the
///   entries read. A read of the old owner blocks at most 5 seconds in
///   Redis, so its late entries are caught this way.
///
/// What is left: a read that reaches Redis later than that window (an old
/// owner whose process stood still between choosing the partitions and
/// sending the read) can take an event that is then delivered late, out
/// of order, when the partition is next claimed. Delivery stays at least
/// once.
///
/// Clones share their counters; each clone joins as a consumer of its own
/// when run, unless it was given a [name](Self::name): clones with one
/// name are one consumer to the group, and both would hold its
/// partitions.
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
    /// Acknowledgement round trips still to fail, to test the recovery;
    /// `u32::MAX` when none is answered.
    #[cfg(test)]
    fail_acks: Arc<std::sync::atomic::AtomicU32>,
    /// Whether lease renewals fail, to test self-fencing.
    #[cfg(test)]
    fail_renewals: Arc<std::sync::atomic::AtomicBool>,
    /// How many milliseconds late a taken lease is answered.
    #[cfg(test)]
    late_leases: Arc<AtomicU64>,
    /// Whether giving a lease back never returns, to test leaving the group.
    #[cfg(test)]
    stuck_releases: Arc<std::sync::atomic::AtomicBool>,
    /// Holds a read back before it is sent, to test reads that are still
    /// outstanding when partitions move.
    #[cfg(test)]
    read_gate: Arc<ReadGate>,
}

/// Holds back the next `XREADGROUP` of new events once armed, until
/// opened: a read outstanding across a rebalance, on demand.
#[cfg(test)]
#[derive(Default)]
struct ReadGate {
    armed: std::sync::atomic::AtomicBool,
    waiting: std::sync::atomic::AtomicBool,
    open: tokio::sync::Notify,
}

#[cfg(test)]
impl ReadGate {
    async fn pass(&self) {
        if self.armed.swap(false, Ordering::AcqRel) {
            self.waiting.store(true, Ordering::Release);
            self.open.notified().await;
            self.waiting.store(false, Ordering::Release);
        }
    }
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
            #[cfg(test)]
            late_leases: Arc::default(),
            #[cfg(test)]
            stuck_releases: Arc::default(),
            #[cfg(test)]
            read_gate: Arc::default(),
        }
    }

    /// Names the consumer in the group (by default `consumer-<n>` with a
    /// number unique on the server). Names must be unique among the live
    /// consumers of a group; a restarted worker gets a new name by default,
    /// which is what you want. Do not run two clones of a named consumer:
    /// a lease belongs to its owner's name, so both would hold the same
    /// partitions and deliver their events twice.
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
    /// minutes, at least 1 s, at most about a hundred years).
    ///
    /// Each handled event is one key with this TTL
    /// (`<prefix>{broker:<partition>}:seen:<group>:<shard>:<session>:<seq>`),
    /// on the order of 150 bytes of Redis memory with the key's overhead:
    /// a group handling 1,000 events a second keeps about 900,000 such keys
    /// with the default window, roughly 130 MB. Size the window, and the
    /// server's memory, for the event rate; a shorter window only drops
    /// fewer late repeats.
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
        self.block = block.clamp(Duration::from_millis(10), MAX_POLL);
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
            let Some((run, received)) = Run::start(*self, clock, &cancel).await? else {
                return Ok(());
            };
            tokio::join!(
                run.assign(&run.stop),
                run.read(&deliveries, &run.stop),
                run.acknowledge(received, &run.stop),
            );
            run.leave().await;
            let failed = run
                .failed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            failed.map_or(Ok(()), |error| Err(error.into()))
        })
    }

    fn commands(&self) -> Option<Arc<dyn CommandSink>> {
        Some(Arc::new(RedisConsumer::commands(self)))
    }
}

/// A partition this consumer holds.
struct Held {
    /// The lease and since when it lasts. Past 0.6 of the TTL without a
    /// renewal, the partition is not read (self-fencing): another consumer
    /// may take it once the lease runs out.
    hold: Hold,
    /// When the lease was taken. For the [handover window](Run::handover)
    /// after it, reads look for entries a late read of the previous owner
    /// took.
    taken: Mono,
    /// Events delivered whose acknowledgement was not yet written (or
    /// given up).
    in_flight: Arc<AtomicUsize>,
    /// Whether the read in progress lists the partition. Until that read
    /// returned and its entries were delivered, the partition is not given
    /// up: Redis may hand it entries of the partition up to then.
    reading: bool,
    /// Whether the events other consumers left pending were claimed.
    claimed: bool,
    /// When to claim again after it failed.
    claim_at: Mono,
    /// Whether this consumer's own pending entries must be read again: an
    /// acknowledgement failed, so handled events may still be pending.
    recheck: bool,
    /// Whether the partition is fenced now (counted once per fencing).
    fenced: bool,
    /// Whether the hooks were told about the partition (always, without
    /// hooks): only then is it read.
    warm: bool,
    /// Whether the hooks are at work on the partition now.
    warming: bool,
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
    /// The delivered event's count in flight, dropped once the
    /// acknowledgement was written (or given up): until then, the
    /// partition is not given up, so its next owner does not claim an
    /// event that was handled already.
    _in_flight: Option<InFlight>,
}

/// Handled records of events in flight here, or handled and not yet
/// written: repeats of them are dropped before Redis knows.
type Recent = Arc<Mutex<HashSet<String>>>;

/// The entries (partition, ID) handed to the pipeline and not yet
/// finished: a recheck of the pending list skips them.
type Delivered = Arc<Mutex<HashSet<(u32, String)>>>;

/// Counts one delivered event as in flight, in its partition and in
/// total, until dropped: once its acknowledgement was written or given up,
/// or when its token is dropped while the acknowledging loop is gone.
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
    fn handled(&mut self) -> Option<String> {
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
    /// The entry's `traceparent` field, if it has one.
    traceparent: Option<String>,
    attempt: u32,
}

/// Which pending entries of a partition [`Run::claim`] takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// On taking the partition: every entry this consumer is not handling,
    /// whoever it is pending at (itself included, from an earlier hold).
    Taken,
    /// After a failed acknowledgement: this consumer's own entries that it
    /// is not handling.
    Own,
    /// During the handover window: the entries pending at other consumers.
    Foreign,
}

/// Marks the partitions listed by the read in progress, and clears the
/// marks when dropped: after the read's entries were delivered, or when
/// the read failed or was cancelled. The delivering loop clears the mark
/// of each partition as soon as it is done with it (see
/// [`finish`](Self::finish)).
struct Reading<'a> {
    run: &'a Run,
    partitions: Vec<u32>,
}

impl Reading<'_> {
    /// Clears the mark of `partition` alone, once the delivering loop has
    /// handed out its last entry of the read or stopped handing out its
    /// entries: from then on, it may be given up.
    fn finish(&mut self, partition: u32) {
        if let Some(index) = self.partitions.iter().position(|&p| p == partition) {
            self.partitions.swap_remove(index);
            if let Some(held) = self.run.held().get_mut(&partition) {
                held.reading = false;
            }
        }
    }
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        let mut held = self.run.held();
        for partition in &self.partitions {
            if let Some(held) = held.get_mut(partition) {
                held.reading = false;
            }
        }
    }
}

/// A decoded entry waiting to be handed out in [`Run::deliver`].
struct Item {
    id: String,
    envelope: EventEnvelope,
    /// Whether the group handled the event already (or it is in flight
    /// here): it is acknowledged, not handed out.
    seen: bool,
}

/// Why [`Run::stop`] stops handing out a partition's entries.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Stop {
    /// The partition belongs to another consumer now.
    Leaving,
    /// Its lease was not renewed in time.
    Fenced,
    /// Its lease went to another consumer.
    Lost,
}

/// What one read produced: entries to deliver, and the marks of the
/// partitions it listed, to clear once they are delivered.
struct Batch<'a> {
    entries: Vec<Entry>,
    reading: Option<Reading<'a>>,
}

impl Batch<'_> {
    fn unmarked(entries: Vec<Entry>) -> Self {
        Self {
            entries,
            reading: None,
        }
    }
}

/// The hooks at work on partitions just taken. Dropping it stops them.
#[derive(Default)]
struct Warming {
    hooks: JoinSet<()>,
    /// The partition of each, and the fence it was taken with.
    of: HashMap<tokio::task::Id, (u32, u64)>,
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
    reader: Connection,
    /// On a Redis Cluster, how long the next read that finds nothing waits,
    /// in milliseconds (see [`Run::read_streams`]).
    cluster_poll: AtomicU64,
    /// Notified when a held partition starts being given up or is lost:
    /// the delivering loop then stops handing out its entries, also while
    /// it waits for room in a full pipeline.
    leaving: Notify,
    /// Stops the run: the client stopping it, or [`passing`](Self::passing).
    stop: Cancellation,
    /// The error that ended the run, when trying again could not help.
    failed: Mutex<Option<StoreError>>,
}

/// What the rounds of [`Run::assign`] pass on to the next one.
struct Round {
    /// When the next renewals are due.
    next: Mono,
    /// When the consumer last joined the group.
    joined: Boot,
    /// The partition to look for free ones from.
    from: u32,
}

/// Waits for the store call `call`, at most until `until`.
///
/// The connection waits two seconds for a reply as it is, but a call also waits
/// for a lost connection to be opened again, which can take longer than a lease
/// lasts.
///
/// # Errors
///
/// Its error, or that the store is unavailable when it did not answer in time.
async fn within<T>(
    clock: &dyn Clock,
    until: Mono,
    call: impl Future<Output = Result<T, StoreError>>,
) -> Result<T, StoreError> {
    // Biased towards the store, so an answer that is there when the time is up
    // still counts.
    tokio::select! {
        biased;
        result = call => result,
        () = clock.sleep_until(until) => Err(StoreError::unavailable(
            "redis: no answer in time",
        )),
    }
}

impl Run {
    /// Names the consumer, creates the group on every partition and opens
    /// the reading connection, retrying until Redis answers; `None` when
    /// cancelled first.
    async fn start(
        config: RedisConsumer,
        clock: Arc<dyn Clock>,
        cancel: &Cancellation,
    ) -> Result<Option<(Self, mpsc::UnboundedReceiver<Ack>)>, StoreError> {
        loop {
            let attempt = async {
                config.broker.check_partitions().await?;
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
                () = cancel.cancelled() => return Ok(None),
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
                        cluster_poll: AtomicU64::new(0),
                        leaving: Notify::new(),
                        stop: cancel.child(),
                        failed: Mutex::default(),
                    };
                    return Ok(Some((run, received)));
                }
                Err(error) if !is_passing(&error) => return Err(error),
                Err(error) => {
                    tracing::warn!(%error, "cannot join the broker yet; retrying");
                    tokio::select! {
                        () = cancel.cancelled() => return Ok(None),
                        () = clock.sleep(RETRY) => {}
                    }
                }
            }
        }
    }

    /// `error` when the caller should try again; otherwise ends the run with
    /// it.
    fn passing(&self, error: StoreError) -> Option<StoreError> {
        if is_passing(&error) {
            return Some(error);
        }
        self.failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert(error);
        self.stop.cancel();
        None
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
        let mut round = Round {
            next: self.clock.mono(),
            joined: self.clock.boot(),
            from: 0,
        };
        while !cancel.is_cancelled() {
            // Renewals are due every third of the TTL, however long the rest
            // of a round takes.
            round.next = self.clock.mono().saturating_add(every);
            let assigned = self.rebalance(&mut round).await;
            self.publish_owned();
            if let Err(error) = assigned {
                let Some(error) = self.passing(error) else {
                    return;
                };
                tracing::warn!(%error, "assigning the broker's partitions failed; retrying");
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.clock.sleep_until(round.next) => {}
            }
        }
    }

    /// Renews the leases and the membership, and moves partitions towards
    /// this consumer's share.
    ///
    /// Nothing here takes longer than until the next renewals are due: each
    /// call is given up in time, so one that waits for a connection does not
    /// cost this consumer the leases it could renew.
    async fn rebalance(&self, round: &mut Round) -> Result<(), StoreError> {
        let next = round.next;
        let store = &self.config.broker.store;
        let ttl = self.config.lease_ttl;
        // Once its membership ran out, the others share this consumer's
        // partitions among them: it lets them have the leases.
        let failed = if self.clock.boot().saturating_duration_since(round.joined) < ttl {
            self.renew_leases().await
        } else {
            None
        };
        let asked = self.clock.boot();
        let members = async {
            // A gateway process may have started, or been set up anew, since.
            self.config.broker.check_partitions().await?;
            self.heartbeat().await
        };
        let members = within(&*self.clock, next, members).await?;
        round.joined = asked;
        let Some(index) = members.iter().position(|member| *member == self.name) else {
            return Ok(());
        };
        let count = u32::try_from(members.len()).unwrap_or(u32::MAX);
        let index = u32::try_from(index).unwrap_or(0);
        let mine = |partition: u32| partition % count == index;
        self.give_up_others(mine, next).await;
        let partitions = self.config.broker.partitions;
        let from = round.from;
        for partition in (from..partitions).chain(0..from).filter(|&p| mine(p)) {
            if self.held().contains_key(&partition) {
                continue;
            }
            // The renewals come first; the rest is taken after them.
            if self.clock.mono() >= next {
                break;
            }
            // Before the call, like a renewal: the lease runs from some time
            // before the answer, which can take long.
            let asked = self.clock.boot();
            let key = self.lease_key(partition);
            let lease = async {
                let lease = store.acquire(&key, &self.name, ttl).await?;
                #[cfg(test)]
                self.clock
                    .sleep(Duration::from_millis(
                        self.config.late_leases.load(Ordering::Acquire),
                    ))
                    .await;
                Ok::<_, StoreError>(lease)
            };
            // One whose lease cannot be taken does not keep the ones after it
            // from this consumer for good: the next round starts there.
            let lease = within(&*self.clock, next, lease)
                .await
                .inspect_err(|_| round.from = (partition + 1) % partitions)?;
            if let Some(lease) = lease {
                tracing::debug!(partition, fence = lease.fence, "took a broker partition");
                let now = self.clock.mono();
                self.held().insert(
                    partition,
                    Held {
                        hold: Hold::new(lease, asked, ttl),
                        taken: now,
                        in_flight: Arc::default(),
                        reading: false,
                        claimed: false,
                        claim_at: now,
                        recheck: false,
                        fenced: false,
                        warm: self.config.hooks.is_none(),
                        warming: false,
                        leaving: None,
                    },
                );
            }
        }
        failed.map_or(Ok(()), Err)
    }

    /// Marks this consumer alive and returns the live members, sorted.
    async fn heartbeat(&self) -> Result<Vec<String>, StoreError> {
        let store = &self.config.broker.store;
        let members: Value = HEARTBEAT
            .key(self.members_key())
            .arg(store.now_arg())
            .arg(&self.name)
            .arg(script_ttl(self.config.lease_ttl))
            .invoke_async(&mut store.connection())
            .await
            .map_err(unavailable)?;
        let mut members = reply::array(members, "members")?
            .into_iter()
            .map(|member| reply::text(member, "members"))
            .collect::<Result<Vec<_>, _>>()?;
        members.sort_unstable();
        Ok(members)
    }

    /// Renews the leases held now and stops reading the partitions that were
    /// lost; the first failure, if one could not be renewed.
    ///
    /// Each renewal has half the time between two rounds, which leaves the
    /// other half for the rest of the round.
    async fn renew_leases(&self) -> Option<StoreError> {
        let ttl = self.config.lease_ttl;
        let leases: Vec<(u32, Lease)> = self
            .held()
            .iter()
            .map(|(&partition, held)| (partition, held.hold.lease().clone()))
            .collect();
        #[cfg(test)]
        if self.config.fail_renewals.load(Ordering::Acquire) && !leases.is_empty() {
            return Some(StoreError::unavailable("redis: injected failure"));
        }
        let mut renewing = JoinSet::new();
        let mut failed = None;
        for (partition, lease) in leases {
            // Side by side: one after another, the renewals of many
            // partitions could take longer than the leases last.
            while renewing.len() >= RENEWALS {
                self.renewed(renewing.join_next().await, &mut failed);
            }
            let store = self.config.broker.store.clone();
            let clock = Arc::clone(&self.clock);
            let _ = renewing.spawn(async move {
                let asked = clock.boot();
                let until = clock.mono().saturating_add(ttl / 6);
                let answer = within(&*clock, until, store.renew(&lease, ttl)).await;
                (partition, asked, answer)
            });
        }
        while !renewing.is_empty() {
            self.renewed(renewing.join_next().await, &mut failed);
        }
        failed
    }

    /// Takes note of what a renewal said about the lease of a partition, and
    /// keeps the first failure in `failed`: one partition that cannot be
    /// renewed does not keep the others from it.
    fn renewed(&self, done: Option<Result<Renewed, JoinError>>, failed: &mut Option<StoreError>) {
        let Some(Ok((partition, asked, answer))) = done else {
            return;
        };
        let renewal = match self.held().get_mut(&partition) {
            Some(held) => held.hold.renewed(asked, self.config.lease_ttl, answer),
            None => return,
        };
        match renewal {
            Renewal::Held => {}
            Renewal::Lost(_) => {
                tracing::warn!(partition, "lost a broker partition's lease; stopping there");
                self.held().remove(&partition);
                self.leaving.notify_waiters();
                self.released(partition);
            }
            Renewal::Failed(error) => {
                failed.get_or_insert(error);
            }
        }
    }

    /// Stops reading the partitions held that are not `mine` any more, and
    /// gives up those whose events are handled, waiting for Redis until
    /// `next`.
    async fn give_up_others(&self, mine: impl Fn(u32) -> bool, next: Mono) {
        let now = self.clock.mono();
        let partitions: Vec<u32> = self.held().keys().copied().collect();
        for partition in partitions {
            // Decided under the lock the reading loop marks its reads
            // with, so a read cannot start listing the partition between
            // the check and the release.
            let lease = {
                let mut held = self.held();
                let Some(entry) = held.get_mut(&partition) else {
                    continue;
                };
                if entry.leaving.is_none() && !mine(partition) {
                    // Stop reading and handing out its entries at once,
                    // even in the middle of a batch, and give it up once
                    // its events are handled (or after half a TTL).
                    entry.leaving = Some(now.saturating_add(self.config.lease_ttl / 2));
                    self.leaving.notify_waiters();
                }
                // Never while a read lists it or its entries are being
                // handed out, deadline or not: Redis may still hand that
                // read entries of the partition, which the next owner
                // would then read past, and an entry handed out after the
                // release would be delivered by two consumers at once.
                // The delivering loop stops at the notification above,
                // also while it waits for room in a full pipeline, so this
                // does not wait for a slow handler.
                let release = entry.leaving.is_some_and(|deadline| {
                    !entry.reading
                        && (entry.in_flight.load(Ordering::Acquire) == 0 || now >= deadline)
                });
                if !release {
                    continue;
                }
                let lease = entry.hold.lease().clone();
                held.remove(&partition);
                lease
            };
            self.released(partition);
            let release = self.config.broker.store.release(&lease);
            if let Err(error) = within(&*self.clock, next, release).await {
                tracing::warn!(%error, partition, "cannot release a broker partition; it moves after its TTL");
            }
        }
    }

    /// How long after taking a partition reads look for entries a late
    /// read of the previous owner took: one lease TTL, and at least twice
    /// the longest a read blocks in Redis.
    fn handover(&self) -> Duration {
        self.config.lease_ttl.max(MAX_POLL * 2)
    }

    /// Tells the hooks that `partition` is no longer read.
    fn released(&self, partition: u32) {
        if let Some(hooks) = &self.config.hooks {
            hooks.released(partition, self.config.broker.partitions);
        }
    }

    /// Starts the hooks of the partitions taken since the last read, side by
    /// side in `warming`, and marks those readable whose hooks are done.
    fn warm_up(&self, warming: &mut Warming) {
        let Some(hooks) = &self.config.hooks else {
            return;
        };
        while let Some(done) = warming.hooks.try_join_next_with_id() {
            self.warmed(warming, done);
        }
        let partitions = self.config.broker.partitions;
        let cold: Vec<(u32, u64)> = self
            .held()
            .iter_mut()
            .filter(|(_, held)| !held.warm && !held.warming && self.live(held))
            .map(|(&partition, held)| {
                held.warming = true;
                (partition, held.hold.lease().fence)
            })
            .collect();
        for (partition, fence) in cold {
            let task = warming.hooks.spawn(hooks.acquired(partition, partitions));
            warming.of.insert(task.id(), (partition, fence));
        }
    }

    /// Waits until the hooks of one more partition are done.
    async fn warmed_next(&self, warming: &mut Warming) {
        if let Some(done) = warming.hooks.join_next_with_id().await {
            self.warmed(warming, done);
        }
    }

    /// Marks a partition readable whose hooks are `done` (or panicked: it is
    /// read all the same). One that was lost meanwhile and taken again since
    /// waits for the hooks of that time.
    fn warmed(
        &self,
        warming: &mut Warming,
        done: Result<(tokio::task::Id, ()), tokio::task::JoinError>,
    ) {
        let task = done.map_or_else(|error| error.id(), |(id, ())| id);
        if let Some((partition, fence)) = warming.of.remove(&task)
            && let Some(held) = self.held().get_mut(&partition)
            && held.hold.lease().fence == fence
        {
            held.warm = true;
        }
    }

    /// Whether `held` may be read now: [live](Self::live), and the hooks
    /// were told about it.
    fn readable(&self, held: &Held) -> bool {
        held.warm && self.live(held)
    }

    /// Whether `held` may be read: not being given up, and its lease
    /// renewed recently enough that no other consumer can have it.
    fn live(&self, held: &Held) -> bool {
        held.leaving.is_none() && held.hold.is_live(self.clock.boot())
    }

    /// Shares the partitions held now with the command sink and the stats.
    fn publish_owned(&self) {
        let (count, live) = {
            let held = self.held();
            let live: BTreeSet<u32> = held
                .iter()
                .filter(|(_, held)| self.live(held))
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
        // Dropped with the loop, which ends the hooks still at work.
        let mut warming = Warming::default();
        while !cancel.is_cancelled() && !deliveries.is_closed() {
            // Cancelling a read loses nothing: entries it may have taken
            // stay pending and are claimed by the partition's next owner.
            let result = tokio::select! {
                () = cancel.cancelled() => return,
                result = self.read_once(&mut warming) => result,
            };
            let Batch {
                entries,
                mut reading,
            } = match result {
                Ok(Some(batch)) => batch,
                Ok(None) => {
                    tokio::select! {
                        () = cancel.cancelled() => return,
                        () = self.clock.sleep(self.config.block) => {}
                    }
                    continue;
                }
                Err(error) => {
                    // Redis lost its data (a restart without persistence, a
                    // flush), or somebody deleted a stream.
                    if lost_group(&error) {
                        tracing::warn!(%error, "the broker lost the consumer group; creating it again");
                        match create_groups(&self.config.broker, &self.config.group).await {
                            Ok(()) => continue,
                            Err(error) => {
                                let Some(error) = self.passing(error) else {
                                    return;
                                };
                                tracing::warn!(%error, "cannot create the consumer group yet");
                            }
                        }
                    } else {
                        let Some(error) = self.passing(error) else {
                            return;
                        };
                        tracing::warn!(%error, "reading from the broker failed; retrying");
                    }
                    tokio::select! {
                        () = cancel.cancelled() => return,
                        () = self.clock.sleep(RETRY) => {}
                    }
                    continue;
                }
            };
            // Each partition the read listed may be given up once its
            // entries were counted in flight, or once the loop stopped
            // handing them out; the rest are cleared here.
            let open = self
                .deliver(entries, &mut reading, deliveries, cancel)
                .await;
            drop(reading);
            if !open {
                return;
            }
        }
    }

    /// Reads new entries of the streams `names` for this consumer.
    ///
    /// On one server that is one read, which blocks until an entry comes
    /// or the block time ran out. On a Redis Cluster the streams of
    /// different partitions lie in different slots, and no command may
    /// name keys of several slots, so each stream gets a read of its own;
    /// they are sent at once and do not block (a blocking read would hold
    /// up a node's connection). When none of them had an entry, the read
    /// waits before it returns nothing: 10 ms at first, twice as long after
    /// each empty read, up to the block time but at most
    /// [`CLUSTER_MAX_POLL`].
    async fn read_streams(&self, names: &[String]) -> Result<Vec<(String, Items)>, StoreError> {
        let broker = &self.config.broker;
        if !broker.store.is_cluster() || names.len() == 1 {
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
            for name in names {
                command.arg(name);
            }
            for _ in names {
                command.arg(">");
            }
            let value: Value = command
                .query_async(&mut self.reader.clone())
                .await
                .map_err(unavailable)?;
            return streams(value);
        }
        let mut pipe = redis::pipe();
        for name in names {
            pipe.cmd("XREADGROUP")
                .arg("GROUP")
                .arg(&*self.config.group)
                .arg(&self.name)
                .arg("COUNT")
                .arg(self.config.batch)
                .arg("STREAMS")
                .arg(name)
                .arg(">");
        }
        let values: Vec<Value> = pipe
            .query_async(&mut broker.store.connection())
            .await
            .map_err(unavailable)?;
        let mut read = Vec::new();
        for value in values {
            read.extend(streams(value)?);
        }
        if read.iter().all(|(_, items)| items.is_empty()) {
            let longest = self.config.block.min(CLUSTER_MAX_POLL);
            let wait = Duration::from_millis(self.cluster_poll.load(Ordering::Relaxed))
                .max(CLUSTER_MIN_POLL)
                .min(longest);
            self.cluster_poll.store(
                millis(wait.saturating_mul(2).min(longest)).unsigned_abs(),
                Ordering::Relaxed,
            );
            self.clock.sleep(wait).await;
        } else {
            self.cluster_poll.store(0, Ordering::Relaxed);
        }
        Ok(read)
    }

    /// Claims what was left pending in a newly held partition, or reads
    /// new events of the held partitions; `None` when no partition is held.
    async fn read_once(&self, warming: &mut Warming) -> Result<Option<Batch<'_>>, StoreError> {
        let now = self.clock.mono();
        for (&partition, held) in self.held().iter_mut() {
            let fenced = held.leaving.is_none() && !self.live(held);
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
        // (its cache) has caught up with it. The others are read meanwhile.
        self.warm_up(warming);
        let unclaimed = {
            let mut held = self.held();
            held.iter_mut()
                .find(|(_, held)| {
                    (!held.claimed || held.recheck) && now >= held.claim_at && self.readable(held)
                })
                .map(|(&partition, held)| {
                    held.reading = true;
                    held.recheck = false;
                    (partition, held.claimed)
                })
        };
        if let Some((partition, claimed)) = unclaimed {
            let reading = Reading {
                run: self,
                partitions: vec![partition],
            };
            // First what was left when the partition was taken; later,
            // after a failed acknowledgement, what this one left.
            let scope = if claimed { Scope::Own } else { Scope::Taken };
            let entries = match self.claim(partition, scope, "+").await {
                Ok(entries) => entries,
                Err(error) => {
                    // Its new events wait until this works, the other
                    // partitions do not.
                    if let Some(held) = self.held().get_mut(&partition) {
                        held.recheck = claimed;
                        held.claim_at = self.clock.mono().saturating_add(RETRY);
                    }
                    if lost_group(&error) || !is_passing(&error) {
                        return Err(error);
                    }
                    tracing::warn!(
                        partition,
                        %error,
                        "cannot claim the pending events of a broker partition; trying again"
                    );
                    return Ok(Some(Batch::unmarked(Vec::new())));
                }
            };
            if let Some(held) = self.held().get_mut(&partition) {
                held.claimed = true;
            }
            return Ok(Some(Batch {
                entries,
                reading: Some(reading),
            }));
        }
        // Marked under the lock the rebalance decides releases under: a
        // partition listed here is not given up before this read ended
        // and its entries were delivered.
        let partitions: Vec<u32> = self
            .held()
            .iter_mut()
            .filter(|(_, held)| held.claimed && !held.recheck && self.readable(held))
            .map(|(&partition, held)| {
                held.reading = true;
                partition
            })
            .collect();
        if partitions.is_empty() {
            if warming.of.is_empty() {
                return Ok(None);
            }
            // Partitions taken since, and ones that become readable again, do
            // not wait for a hook that hangs.
            tokio::select! {
                () = self.warmed_next(warming) => {}
                () = self.clock.sleep(self.config.block) => {}
            }
            return Ok(Some(Batch::unmarked(Vec::new())));
        }
        let reading = Reading {
            run: self,
            partitions: partitions.clone(),
        };
        #[cfg(test)]
        self.config.read_gate.pass().await;
        let broker = &self.config.broker;
        let names: Vec<String> = partitions
            .iter()
            .map(|&partition| broker.stream(partition))
            .collect();
        let read = self.read_streams(&names).await?;
        let mut entries = Vec::new();
        for (stream, items) in read {
            let Some(&partition) = partitions
                .iter()
                .find(|&&partition| broker.stream(partition) == stream)
            else {
                continue;
            };
            let Some(first) = items.first().map(|item| item.id.clone()) else {
                continue;
            };
            // Shortly after a handover, the previous owner's late read may
            // have taken older entries: they go first. Redis hands out new
            // entries in ID order, so any such entry is pending below the
            // first one read here by now.
            let taken = self.held().get(&partition).map(|held| held.taken);
            if taken.is_some_and(|taken| self.clock.mono() < taken.saturating_add(self.handover()))
            {
                match self
                    .claim(partition, Scope::Foreign, &format!("({first}"))
                    .await
                {
                    Ok(older) => entries.extend(older),
                    Err(error) => {
                        // The entries read stay pending here; claiming the
                        // partition again delivers everything in order.
                        if let Some(held) = self.held().get_mut(&partition) {
                            held.claimed = false;
                        }
                        tracing::warn!(%error, partition, "cannot check a broker partition for older events; claiming it again");
                        continue;
                    }
                }
            }
            entries.extend(items.into_iter().map(|item| Entry {
                partition,
                id: item.id,
                data: item.data,
                traceparent: item.traceparent,
                attempt: 0,
            }));
        }
        Ok(Some(Batch {
            entries,
            reading: Some(reading),
        }))
    }

    /// Claims the pending entries of `partition` in `scope` with IDs up to
    /// `end` (an ID, exclusive with a leading `(`, or `+`), in ID order;
    /// moves those delivered too often to quarantine.
    ///
    /// When that fails halfway, nothing is delivered, and the entries claimed
    /// until then get their delivery counts back: the claim is repeated, and
    /// each try would otherwise bring them closer to quarantine.
    async fn claim(
        &self,
        partition: u32,
        scope: Scope,
        end: &str,
    ) -> Result<Vec<Entry>, StoreError> {
        let mut taken = Vec::new();
        let claimed = self.claim_into(&mut taken, partition, scope, end).await;
        if claimed.is_err() {
            self.uncount(partition, &taken).await;
        }
        claimed
    }

    /// [`claim`](Self::claim), noting each entry claimed and how often it
    /// was delivered before in `taken`.
    async fn claim_into(
        &self,
        taken: &mut Vec<(String, u32)>,
        partition: u32,
        scope: Scope,
        end: &str,
    ) -> Result<Vec<Entry>, StoreError> {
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
                .arg(end)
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
                        let mine = *owner == self.name;
                        let handling = || delivered.contains(&(partition, id.clone()));
                        match scope {
                            Scope::Taken => !mine || !handling(),
                            Scope::Own => mine && !handling(),
                            Scope::Foreign => !mine,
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
            taken.extend(
                foreign
                    .iter()
                    .map(|(id, _, count)| (id.clone(), u32::try_from(*count).unwrap_or(u32::MAX))),
            );
            for StreamEntry {
                id,
                data,
                traceparent,
                ..
            } in entries(claimed)?
            {
                let attempts = foreign
                    .iter()
                    .find(|(pending, _, _)| *pending == id)
                    .map_or(0, |(_, _, count)| *count);
                let counter = if scope == Scope::Own {
                    &self.config.stats.rechecked
                } else {
                    &self.config.stats.claimed
                };
                counter.fetch_add(1, Ordering::Relaxed);
                if attempts >= u64::from(self.config.max_attempts) {
                    tracing::error!(
                        partition,
                        %id,
                        attempts,
                        "a broker event failed too often and was quarantined"
                    );
                    self.quarantine(partition, &id, data, traceparent, attempts)
                        .await?;
                    continue;
                }
                out.push(Entry {
                    partition,
                    id,
                    data,
                    traceparent,
                    attempt: u32::try_from(attempts).unwrap_or(u32::MAX),
                });
            }
        }
        Ok(out)
    }

    /// Moves an entry to the quarantine stream of its partition. When that
    /// fails, the entry stays pending and is tried again.
    async fn quarantine(
        &self,
        partition: u32,
        id: &str,
        data: Option<Vec<u8>>,
        traceparent: Option<String>,
        attempts: u64,
    ) -> Result<(), StoreError> {
        let broker = &self.config.broker;
        let mut call = QUARANTINE.key(broker.quarantine(partition));
        call.key(broker.stream(partition))
            .arg(&*self.config.group)
            .arg(id)
            .arg(broker.max_len)
            .arg(FIELD)
            .arg(data.unwrap_or_default())
            .arg("id")
            .arg(id)
            .arg("attempts")
            .arg(attempts);
        if let Some(traceparent) = traceparent {
            call.arg(TRACEPARENT).arg(traceparent);
        }
        call.invoke_async::<()>(&mut broker.store.connection())
            .await
            .map_err(unavailable)?;
        self.config
            .stats
            .quarantined
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Decodes `entries`, drops repeats and invalid ones, and hands the
    /// rest to the pipeline in order. Returns `false` once the pipeline or
    /// the consumer stopped.
    ///
    /// A partition that starts being given up, is lost or is fenced while
    /// its entries wait here gets none of them handed out any more, also
    /// not the one waiting for room in a full pipeline: they stay pending
    /// at this consumer (see [`stop`](Self::stop)). The mark `reading`
    /// holds for a partition is cleared as soon as its last entry was
    /// handed out or its entries were stopped, so a slow handler of
    /// another partition's events does not hold up its handover.
    async fn deliver(
        &self,
        entries: Vec<Entry>,
        reading: &mut Option<Reading<'_>>,
        deliveries: &Deliveries,
        cancel: &Cancellation,
    ) -> bool {
        let broker = &self.config.broker;
        let mut decoded = Vec::with_capacity(entries.len());
        for mut entry in entries {
            let envelope = entry
                .data
                .as_deref()
                .ok_or(codec::DecodeError::Malformed)
                .and_then(|data| codec::decode(data, broker.keys.as_ref()));
            match envelope {
                Ok(mut envelope) => {
                    envelope.partition = entry.partition;
                    envelope.attempt = entry.attempt;
                    // The entry's own field wins over the envelope's copy
                    // when it is a valid trace context; an entry without
                    // one (an older publisher) keeps the envelope's.
                    if let Some(traceparent) = entry
                        .traceparent
                        .filter(|value| TraceContext::from_traceparent(value).is_some())
                    {
                        envelope.traceparent = Some(traceparent.into_boxed_str());
                    }
                    decoded.push((entry.id, envelope));
                }
                // Written by a newer release: nothing is wrong with the
                // event, so it is kept where it can be read later.
                Err(error @ codec::DecodeError::Version(_)) => {
                    tracing::error!(
                        partition = entry.partition,
                        id = %entry.id,
                        %error,
                        "quarantining a broker entry"
                    );
                    self.config.stats.rejected.fetch_add(1, Ordering::Relaxed);
                    let (data, traceparent) = (entry.data.take(), entry.traceparent.take());
                    if let Err(error) = self
                        .quarantine(
                            entry.partition,
                            &entry.id,
                            data,
                            traceparent,
                            u64::from(entry.attempt),
                        )
                        .await
                    {
                        // It stays pending and is read again from there, by
                        // this consumer or, when this ends the run, the next.
                        if let Some(error) = self.passing(error) {
                            tracing::warn!(%error, "cannot quarantine a broker entry yet");
                        }
                        if let Some(held) = self.held().get_mut(&entry.partition) {
                            held.recheck = true;
                            held.claim_at = self.clock.mono().saturating_add(RETRY);
                        }
                    }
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
                        _in_flight: None,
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
        let mut items: Vec<Option<Item>> = decoded
            .into_iter()
            .zip(seen)
            .zip(recent)
            .map(|(((id, envelope), seen), recent)| {
                Some(Item {
                    id,
                    envelope,
                    seen: seen || recent,
                })
            })
            .collect();
        // Where each partition's last entry is; a partition the read listed
        // without any entry to hand out is done with already.
        let mut last = BTreeMap::new();
        for (index, item) in items.iter().enumerate() {
            if let Some(item) = item {
                last.insert(item.envelope.partition, index);
            }
        }
        if let Some(reading) = reading.as_mut() {
            let idle: Vec<u32> = reading
                .partitions
                .iter()
                .copied()
                .filter(|partition| !last.contains_key(partition))
                .collect();
            for partition in idle {
                reading.finish(partition);
            }
        }
        for index in 0..items.len() {
            let Some(partition) = items[index].as_ref().map(|item| item.envelope.partition) else {
                continue;
            };
            if !self
                .hand_out(&mut items[index..], reading, deliveries, cancel)
                .await
            {
                self.leave_all(&mut items).await;
                return false;
            }
            if last.get(&partition) == Some(&index)
                && let Some(reading) = reading.as_mut()
            {
                reading.finish(partition);
            }
        }
        true
    }

    /// Hands the first of `items` to the pipeline, waiting for room, or
    /// acknowledges it as a repeat; leaves it pending instead when its
    /// partition stops being handed out first (and stops the other
    /// partitions of `items` that do meanwhile). Returns `false` once the
    /// pipeline or the consumer stopped.
    async fn hand_out(
        &self,
        items: &mut [Option<Item>],
        reading: &mut Option<Reading<'_>>,
        deliveries: &Deliveries,
        cancel: &Cancellation,
    ) -> bool {
        let broker = &self.config.broker;
        loop {
            // Registered before looking at the partitions, so one given up
            // right after the look still ends the wait below.
            let leaving = self.leaving.notified();
            tokio::pin!(leaving);
            leaving.as_mut().enable();
            let Some(item) = items[0].as_ref() else {
                return true;
            };
            let partition = item.envelope.partition;
            // How long until the first partition of `items` is fenced; `None`
            // when one of them is not to be handed out any more (it may have
            // been given up before this wait registered for the news).
            let left = {
                let held = self.held();
                let now = self.clock.boot();
                items.iter().flatten().try_fold(None, |least, item| {
                    let held = held
                        .get(&item.envelope.partition)
                        .filter(|held| self.live(held))?;
                    let left = held.hold.time_left(now);
                    Some(Some(least.map_or(left, |least: Duration| least.min(left))))
                })
            };
            let Some(Some(left)) = left else {
                self.stop(items, reading).await;
                continue;
            };
            let record = broker.seen(&self.config.group, &item.envelope);
            let repeat = item.seen
                || self
                    .recent
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .contains(&record);
            if repeat {
                let Some(item) = items[0].take() else {
                    return true;
                };
                self.config.stats.duplicates.fetch_add(1, Ordering::Relaxed);
                let _ = self.acks.send(Ack {
                    partition,
                    id: item.id,
                    seen: None,
                    _in_flight: None,
                });
                return true;
            }
            // Room first, and only then the token: a wait that ends because
            // a partition is given up drops nothing that would acknowledge
            // an event.
            let slot = tokio::select! {
                biased;
                () = cancel.cancelled() => return false,
                () = &mut leaving => None,
                () = self.clock.sleep(left) => None,
                slot = deliveries.reserve() => Some(slot),
            };
            let Some(slot) = slot else {
                // A partition of `items` may have stopped being handed out.
                self.stop(items, reading).await;
                continue;
            };
            let Some(slot) = slot else {
                return false;
            };
            // Looked at again with the slot held: given up, lost or fenced
            // meanwhile, the entry stays pending (stopped on the next turn).
            let in_flight = self
                .held()
                .get(&partition)
                .filter(|held| self.live(held))
                .map(|held| Arc::clone(&held.in_flight));
            let Some(in_flight) = in_flight else {
                continue;
            };
            let Some(Item { id, envelope, .. }) = items[0].take() else {
                return true;
            };
            let mut in_flight = InFlight::new(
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
                    _in_flight: Some(in_flight),
                });
            });
            if let Some(order) = order {
                token = token.ordered_at(order.millis, order.seq);
            }
            self.config.stats.delivered.fetch_add(1, Ordering::Relaxed);
            slot.send(Delivery::new(envelope, token));
            return true;
        }
    }

    /// Stops handing out the entries in `items` of every partition that is
    /// being given up, was lost or is fenced: they are taken out of
    /// `items` and left pending at this consumer (see
    /// [`leave_pending`](Self::leave_pending)), and the partition's mark in
    /// `reading` is cleared.
    async fn stop(&self, items: &mut [Option<Item>], reading: &mut Option<Reading<'_>>) {
        let partitions: BTreeSet<u32> = items
            .iter()
            .flatten()
            .map(|item| item.envelope.partition)
            .collect();
        for partition in partitions {
            let why = match self.held().get(&partition) {
                None => Stop::Lost,
                Some(held) if held.leaving.is_some() => Stop::Leaving,
                Some(held) if !self.live(held) => Stop::Fenced,
                Some(_) => continue,
            };
            let rest: Vec<(String, u32)> = items
                .iter_mut()
                .filter(|item| {
                    item.as_ref()
                        .is_some_and(|item| item.envelope.partition == partition)
                })
                .filter_map(Option::take)
                .map(|item| (item.id, item.envelope.attempt))
                .collect();
            self.leave_pending(partition, &rest, why).await;
            if let Some(reading) = reading.as_mut() {
                reading.finish(partition);
            }
        }
    }

    /// Leaves what is left of `items` pending, because this consumer stops.
    async fn leave_all(&self, items: &mut [Option<Item>]) {
        let mut left: BTreeMap<u32, Vec<(String, u32)>> = BTreeMap::new();
        for item in items.iter_mut().filter_map(Option::take) {
            let entries = left.entry(item.envelope.partition).or_default();
            entries.push((item.id, item.envelope.attempt));
        }
        for (partition, entries) in left {
            self.leave_pending(partition, &entries, Stop::Leaving).await;
        }
    }

    /// Leaves `entries` of `partition` (each ID with the attempt it was to
    /// be delivered as) pending at this consumer without handing them out.
    ///
    /// For a partition being given up, they are the next owner's: it
    /// claims them when it takes the partition, in ID order and before its
    /// first read. For a fenced partition, they are read again from this
    /// consumer's pending list, in order and before any new entry, once the
    /// lease was renewed (or claimed by the next owner if it is not).
    ///
    /// Their delivery counts are [set back](Self::uncount).
    async fn leave_pending(&self, partition: u32, entries: &[(String, u32)], why: Stop) {
        if entries.is_empty() {
            return;
        }
        match why {
            Stop::Lost | Stop::Leaving => {}
            Stop::Fenced => {
                if let Some(held) = self.held().get_mut(&partition) {
                    held.recheck = true;
                }
            }
        }
        self.uncount(partition, entries).await;
    }

    /// Sets the delivery counts of `entries` of `partition` (each ID with its
    /// count) back to what they were before this consumer took them, so a
    /// delivery that never reached a handler does not count towards
    /// [`max_attempts`](RedisConsumer::max_attempts). An entry another
    /// consumer claimed meanwhile is left alone. When that fails, the counts
    /// stay one higher; delivery goes on.
    async fn uncount(&self, partition: u32, entries: &[(String, u32)]) {
        let broker = &self.config.broker;
        for entries in entries.chunks(RESET_BATCH) {
            let mut call = UNCOUNT.key(broker.stream(partition));
            call.arg(&*self.config.group).arg(&self.name);
            for (id, attempt) in entries {
                call.arg(id).arg(attempt);
            }
            if let Err(error) = call
                .invoke_async::<()>(&mut broker.store.connection())
                .await
            {
                tracing::debug!(
                    %error,
                    partition,
                    "cannot reset the delivery counts of broker events that were not handed out"
                );
                return;
            }
        }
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
    /// delivered event's acknowledgement was written (or given up), for at
    /// most [`ACK_GRACE`].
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
                // Without a limit while the consumer runs: the store's own
                // connection waits for Redis to come back.
                let sent = tokio::select! {
                    biased;
                    sent = self.send_acks(&batch) => Some(sent),
                    () = async {
                        cancel.cancelled().await;
                        self.clock.sleep(STORE_GRACE).await;
                    } => None,
                };
                let Some(sent) = sent else {
                    tracing::warn!(
                        events = batch.len(),
                        "Redis did not take the acknowledgements before the consumer stopped; \
                         the events will be read again"
                    );
                    return;
                };
                // Trying again does not help against a missing right.
                let last = attempt == 3 || sent.as_ref().is_err_and(|error| !is_passing(error));
                if sent.is_ok() || last {
                    let mut recent = self.recent.lock().unwrap_or_else(PoisonError::into_inner);
                    for seen in batch.iter().filter_map(|ack| ack.seen.as_ref()) {
                        recent.remove(seen);
                    }
                }
                match sent {
                    Ok(()) => break,
                    Err(error) if !last => {
                        tracing::warn!(%error, "acknowledging broker events failed; retrying");
                        self.clock.sleep(RETRY).await;
                    }
                    // Left pending: read again from this consumer's pending
                    // list (or claimed by the partition's next owner), and
                    // dropped as a repeat if the handled record was written.
                    // An error that does not pass ends the run: the events
                    // would only come back until they are quarantined.
                    Err(error) => {
                        tracing::error!(
                            %error,
                            events = batch.len(),
                            "could not acknowledge broker events; they will be read again"
                        );
                        // No longer handled here, before the recheck looks
                        // for what is not.
                        for ack in &mut batch {
                            ack._in_flight = None;
                        }
                        let mut held = self.held();
                        for ack in &batch {
                            if let Some(held) = held.get_mut(&ack.partition) {
                                held.recheck = true;
                            }
                        }
                        drop(held);
                        let _ = self.passing(error);
                        break;
                    }
                }
            }
        }
    }

    async fn send_acks(&self, batch: &[Ack]) -> Result<(), StoreError> {
        #[cfg(test)]
        {
            let fail = &self.config.fail_acks;
            let mut left = fail.load(Ordering::Acquire);
            if left == u32::MAX {
                std::future::pending::<()>().await;
            }
            while left > 0 {
                match fail.compare_exchange_weak(
                    left,
                    left - 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return Err(StoreError::unavailable("redis: injected failure")),
                    Err(actual) => left = actual,
                }
            }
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
                    .arg(script_ttl(self.config.dedup_window))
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

    /// Gives up every partition and leaves the group, within [`LEAVE_GRACE`]:
    /// what Redis does not answer by then ends with its TTL.
    async fn leave(&self) {
        let store = &self.config.broker.store;
        // The leases are over after their TTL anyway.
        let grace = self.config.lease_ttl.min(LEAVE_GRACE);
        let until = self.clock.mono().saturating_add(grace);
        let leases: Vec<Lease> = std::mem::take(&mut *self.held())
            .into_values()
            .map(|held| held.hold.lease().clone())
            .collect();
        // Side by side: one that hangs does not use up the time of the others.
        let mut releasing = JoinSet::new();
        for lease in leases {
            while releasing.len() >= RENEWALS {
                let _ = releasing.join_next().await;
            }
            let store = store.clone();
            let clock = Arc::clone(&self.clock);
            #[cfg(test)]
            let stuck = self.config.stuck_releases.load(Ordering::Acquire);
            let _ = releasing.spawn(async move {
                let until = until.min(clock.mono().saturating_add(STORE_GRACE));
                let release = async {
                    #[cfg(test)]
                    if stuck {
                        std::future::pending::<()>().await;
                    }
                    store.release(&lease).await
                };
                if let Err(error) = within(&*clock, until, release).await {
                    tracing::warn!(%error, "cannot release a broker partition; it moves after its TTL");
                }
            });
        }
        while releasing.join_next().await.is_some() {}
        self.config.stats.partitions.store(0, Ordering::Relaxed);
        self.config
            .owned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let left = async {
            redis::cmd("ZREM")
                .arg(self.members_key())
                .arg(&self.name)
                .query_async::<()>(&mut store.connection())
                .await
                .map_err(unavailable)
        };
        if let Err(error) = within(&*self.clock, until, left).await {
            tracing::warn!(%error, "cannot leave the broker group; the membership ends after its TTL");
        }
        tracing::info!(consumer = %self.name, "left the broker");
    }
}

/// Whether `error` says that the consumer group, or the stream with it, is
/// gone.
fn lost_group(error: &StoreError) -> bool {
    error.to_string().contains("NOGROUP")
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
type Items = Vec<StreamEntry>;

/// One entry of a stream reply.
pub(super) struct StreamEntry {
    /// The entry ID.
    pub(super) id: String,
    /// The encoded envelope or command; `None` when the entry was trimmed
    /// (or has no such field).
    pub(super) data: Option<Vec<u8>>,
    /// The `traceparent` field, when the publisher set one and it is text.
    pub(super) traceparent: Option<String>,
    /// The `attempts` field of an entry in quarantine.
    pub(super) attempts: Option<u32>,
}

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
pub(super) fn entries(value: Value) -> Result<Items, StoreError> {
    let mut out = Vec::new();
    for entry in reply::array(value, "stream entries")? {
        let mut parts = reply::array(entry, "stream entry")?.into_iter();
        let Some(id) = parts.next() else { continue };
        let id = reply::text(id, "stream entry")?;
        let mut data = None;
        let mut traceparent = None;
        let mut attempts = None;
        if let Some(fields) = parts.next().filter(|fields| *fields != Value::Nil) {
            let mut fields = reply::array(fields, "stream entry")?.into_iter();
            while let (Some(name), Some(value)) = (fields.next(), fields.next()) {
                let name = reply::bytes(name, "stream entry")?;
                if name == FIELD.as_bytes() {
                    data = Some(reply::bytes(value, "stream entry")?);
                } else if name == TRACEPARENT.as_bytes() {
                    // A value that is not text is ignored, like an invalid one.
                    traceparent = String::from_utf8(reply::bytes(value, "stream entry")?).ok();
                } else if name == b"attempts" {
                    attempts = String::from_utf8(reply::bytes(value, "stream entry")?)
                        .ok()
                        .and_then(|count| count.parse().ok());
                }
            }
        }
        out.push(StreamEntry {
            id,
            data,
            traceparent,
            attempts,
        });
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
        let Some(url) = crate::test_url() else {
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

    /// A partition that cannot be taken in time does not cost the consumer the
    /// one it holds.
    #[tokio::test]
    async fn a_lease_that_is_not_answered_does_not_stop_the_renewals() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let (store, prefix) = connect(&url, "broker-stuck-lease").await;
        let broker = RedisBroker::new(store.clone()).partitions(2);
        let other = store
            .acquire("broker:bot:partition:1", "other", Duration::from_secs(60))
            .await
            .unwrap()
            .expect("nobody has it");
        let consumer = broker
            .consumer("bot")
            .name("a")
            .lease_ttl(Duration::from_secs(3))
            .poll(Duration::from_millis(50));
        let stats = consumer.stats();
        let late = Arc::clone(&consumer.late_leases);
        let mut running = start(consumer);
        eventually(|| stats.partitions() == 1).await;
        // From now on every try to take the other partition hangs.
        late.store(60_000, Ordering::Release);
        RealClock::new().sleep(Duration::from_secs(4)).await;
        assert_eq!((stats.partitions(), stats.fenced()), (1, 0));
        broker.publish(&[event(1, 0)]).await.unwrap();
        let delivery = timeout(LIMIT, running.received.recv()).await.unwrap();
        assert_eq!(delivery.unwrap().envelope.seq, 1);
        running.stop().await;
        store.release(&other).await.unwrap();
        delete(&store, &prefix).await;
    }

    /// A lease whose answer took long counts from the request: most of it
    /// is over when the consumer learns of it.
    #[tokio::test]
    async fn a_lease_answered_late_is_not_relied_on() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let clock = RealClock::new();
        let prefix = format!(
            "rda-test:broker-late:{}:",
            rda_base::time::Clock::wall(&clock).as_unix_millis()
        );
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let broker = RedisBroker::new(store.clone()).partitions(1);
        let raw = Bytes::from_static(br#"{"op":0,"s":1,"t":"TYPING_START","d":{}}"#);
        let envelope = EventEnvelope::new(0, "s", 1, 1, 0, "TYPING_START", raw, Wall::UNIX_EPOCH);
        broker.publish(&[envelope]).await.unwrap();
        let consumer = broker
            .consumer("bot")
            .name("a")
            .lease_ttl(Duration::from_secs(6))
            .poll(Duration::from_millis(50));
        let stats = consumer.stats();
        let fail = Arc::clone(&consumer.fail_renewals);
        let late = Arc::clone(&consumer.late_leases);
        // Known at 1.6 s, and not to be relied on after 3.6 s.
        fail.store(true, Ordering::Release);
        late.store(1_600, Ordering::Release);
        let (deliveries, mut received) = Deliveries::channel(8);
        let cancel = Cancellation::new();
        let task = tokio::spawn({
            let cancel = cancel.clone();
            async move { Box::new(consumer).run(deliveries, cancel).await }
        });
        let delivery = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
        assert_eq!(delivery.envelope.seq, 1);
        drop(delivery);
        let known = clock.mono();
        eventually(|| stats.fenced() == 1).await;
        // 2 s; counted from the answer, it would be 3.6 s.
        let relied_on = clock.mono().saturating_duration_since(known);
        assert!(relied_on < Duration::from_secs(3), "{relied_on:?}");
        eventually(|| stats.acknowledged() == 1).await;
        cancel.cancel();
        task.await.unwrap().unwrap();
        delete(&store, &prefix).await;
    }

    #[tokio::test]
    async fn the_trace_context_travels_in_a_stream_field() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let clock = RealClock::new();
        let prefix = format!(
            "rda-test:broker-trace:{}:",
            rda_base::time::Clock::wall(&clock).as_unix_millis()
        );
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let broker = RedisBroker::new(store.clone()).partitions(1);
        let inside = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
        let field = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
        let event = |seq: u64, traceparent: &str| {
            let raw = Bytes::from_static(br#"{"op":0,"s":1,"t":"TYPING_START","d":{}}"#);
            let mut envelope =
                EventEnvelope::new(0, "s", 1, seq, 0, "TYPING_START", raw, Wall::UNIX_EPOCH);
            envelope.traceparent = Some(traceparent.into());
            envelope
        };
        let consumer = broker
            .consumer("bot")
            .name("a")
            .lease_ttl(Duration::from_secs(3))
            .poll(Duration::from_millis(50));
        let stats = consumer.stats();
        let (deliveries, mut received) = Deliveries::channel(8);
        let cancel = Cancellation::new();
        let task = tokio::spawn({
            let cancel = cancel.clone();
            async move { Box::new(consumer).run(deliveries, cancel).await }
        });
        eventually(|| stats.partitions() == 1).await;
        // Published: the trace is a field of its own next to the envelope.
        broker.publish(&[event(1, inside)]).await.unwrap();
        let entries: Value = redis::cmd("XRANGE")
            .arg(broker.stream(0))
            .arg("-")
            .arg("+")
            .query_async(&mut store.connection())
            .await
            .unwrap();
        let entries = super::entries(entries).unwrap();
        assert_eq!(entries[0].traceparent.as_deref(), Some(inside));
        // Entries written by hand: the field wins over the envelope's copy
        // when valid; without it (an older publisher), or when it is not a
        // trace context, the envelope's copy is used.
        let add = |envelope: EventEnvelope, traceparent: Option<&'static str>| {
            let mut command = redis::cmd("XADD");
            command
                .arg(broker.stream(0))
                .arg("*")
                .arg(FIELD)
                .arg(codec::encode(&envelope, None));
            if let Some(traceparent) = traceparent {
                command.arg(TRACEPARENT).arg(traceparent);
            }
            command
        };
        for (seq, traceparent) in [(2, Some(field)), (3, None), (4, Some("garbage"))] {
            let _: String = add(event(seq, inside), traceparent)
                .query_async(&mut store.connection())
                .await
                .unwrap();
        }
        let mut seen = Vec::new();
        for _ in 0..4 {
            let delivery = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
            seen.push((
                delivery.envelope.seq,
                delivery.envelope.traceparent.clone().unwrap().into_string(),
            ));
        }
        assert_eq!(
            seen,
            [
                (1, inside.to_owned()),
                (2, field.to_owned()),
                (3, inside.to_owned()),
                (4, inside.to_owned()),
            ]
        );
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
    async fn events_go_on_after_redis_lost_its_data() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let clock = RealClock::new();
        let prefix = format!(
            "rda-test:broker-lost:{}:",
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
        let (deliveries, mut received) = Deliveries::channel(8);
        let cancel = Cancellation::new();
        let task = tokio::spawn({
            let cancel = cancel.clone();
            async move { Box::new(consumer).run(deliveries, cancel).await }
        });
        let event = |seq| {
            EventEnvelope::new(
                0,
                "session",
                0,
                seq,
                1,
                "TYPING_START",
                bytes::Bytes::from_static(b"{}"),
                rda_base::time::Wall::from_unix_millis(0),
            )
        };
        broker.publish(&[event(1)]).await.unwrap();
        let first = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
        assert_eq!(first.envelope.seq, 1);
        drop(first);
        delete(&store, &prefix).await;
        broker.publish(&[event(2)]).await.unwrap();
        let second = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
        assert_eq!(second.envelope.seq, 2);
        drop(second);
        cancel.cancel();
        task.await.unwrap().unwrap();
        delete(&store, &prefix).await;
    }

    #[tokio::test]
    async fn events_whose_acknowledgement_failed_are_read_again() {
        let Some(url) = crate::test_url() else {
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

    /// A consumer of `broker` running in a task.
    struct Running {
        received: tokio::sync::mpsc::Receiver<Delivery>,
        cancel: Cancellation,
        task: tokio::task::JoinHandle<Result<(), SourceError>>,
    }

    fn start(consumer: RedisConsumer) -> Running {
        start_with(consumer, 8)
    }

    /// Starts `consumer` with room for `slots` deliveries not yet taken.
    fn start_with(consumer: RedisConsumer, slots: usize) -> Running {
        let (deliveries, received) = Deliveries::channel(slots);
        let cancel = Cancellation::new();
        let task = tokio::spawn({
            let cancel = cancel.clone();
            async move { Box::new(consumer).run(deliveries, cancel).await }
        });
        Running {
            received,
            cancel,
            task,
        }
    }

    impl Running {
        async fn stop(self) {
            self.cancel.cancel();
            self.task.await.unwrap().unwrap();
        }
    }

    fn event(seq: u64, partition: u32) -> EventEnvelope {
        let raw = Bytes::from(format!(
            r#"{{"op":0,"s":{seq},"t":"TYPING_START","d":{{}}}}"#
        ));
        EventEnvelope::new(
            0,
            "s",
            1,
            seq,
            partition,
            "TYPING_START",
            raw,
            Wall::UNIX_EPOCH,
        )
    }

    async fn connect(url: &str, test: &str) -> (RedisStore, String) {
        let clock = RealClock::new();
        let prefix = format!(
            "rda-test:{test}:{}:",
            rda_base::time::Clock::wall(&clock).as_unix_millis()
        );
        let store = RedisStore::builder(url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        (store, prefix)
    }

    /// How many entries of `stream` are pending in the group `bot`.
    async fn pending_count(store: &RedisStore, stream: &str) -> i64 {
        let summary: Value = redis::cmd("XPENDING")
            .arg(stream)
            .arg("bot")
            .query_async(&mut store.connection())
            .await
            .unwrap();
        reply::array(summary, "XPENDING")
            .unwrap()
            .into_iter()
            .next()
            .map_or(0, |count| reply::int(&count, "XPENDING").unwrap())
    }

    /// Takes deliveries from `consumers` (dropping each, which acknowledges
    /// it) until `count` arrived or nothing came for a while; the
    /// sequence numbers in the order received.
    async fn collect(consumers: &mut [&mut Running], count: usize) -> Vec<u64> {
        let mut seqs = Vec::new();
        while seqs.len() < count {
            let next = async {
                loop {
                    for running in consumers.iter_mut() {
                        if let Ok(delivery) = running.received.try_recv() {
                            return delivery;
                        }
                    }
                    RealClock::new().sleep(Duration::from_millis(5)).await;
                }
            };
            match timeout(Duration::from_secs(10), next).await {
                Ok(delivery) => seqs.push(delivery.envelope.seq),
                Err(_) => break,
            }
        }
        seqs
    }

    #[tokio::test]
    async fn a_partition_is_not_given_up_while_a_read_lists_it() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let clock = RealClock::new();
        let (store, prefix) = connect(&url, "broker-handover-read").await;
        let broker = RedisBroker::new(store.clone()).partitions(2);
        let setup = |name: &str| {
            broker
                .consumer("bot")
                .name(name)
                .lease_ttl(Duration::from_secs(1))
                .poll(Duration::from_millis(50))
        };
        let (first, second) = (setup("a"), setup("b"));
        let first_stats = first.stats();
        let (first_gate, second_gate) =
            (Arc::clone(&first.read_gate), Arc::clone(&second.read_gate));
        let mut first = start(first);
        eventually(|| first_stats.partitions() == 2).await;
        // The first consumer's next read lists both partitions and is held
        // before it reaches Redis.
        first_gate.armed.store(true, Ordering::Release);
        eventually(|| first_gate.waiting.load(Ordering::Acquire)).await;
        // Partition 1 now belongs to the second consumer. Were it given up
        // while the held read lists it, the second consumer would take it
        // and hold its own first read of it.
        second_gate.armed.store(true, Ordering::Release);
        let mut second = start(second);
        for _ in 0..100 {
            if second_gate.waiting.load(Ordering::Acquire) {
                break;
            }
            clock.sleep(Duration::from_millis(20)).await;
        }
        // The held read takes the first event of partition 1.
        broker.publish(&[event(1, 1)]).await.unwrap();
        first_gate.open.notify_one();
        let stream = broker.stream(1);
        while pending_count(&store, &stream).await == 0 {
            clock.sleep(Duration::from_millis(10)).await;
        }
        let rest: Vec<_> = (2..=5).map(|seq| event(seq, 1)).collect();
        broker.publish(&rest).await.unwrap();
        second_gate.open.notify_one();

        let seqs = collect(&mut [&mut first, &mut second], 5).await;
        assert_eq!(seqs, [1, 2, 3, 4, 5], "partition 1 is delivered in order");
        first.stop().await;
        second.stop().await;
        delete(&store, &prefix).await;
    }

    #[tokio::test]
    async fn entries_a_late_read_of_the_previous_owner_took_are_delivered_first() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let (store, prefix) = connect(&url, "broker-handover-late").await;
        let broker = RedisBroker::new(store.clone()).partitions(1);
        let consumer = broker
            .consumer("bot")
            .name("b")
            .lease_ttl(Duration::from_secs(1))
            .poll(Duration::from_millis(50));
        let stats = consumer.stats();
        let gate = Arc::clone(&consumer.read_gate);
        gate.armed.store(true, Ordering::Release);
        let mut running = start(consumer);
        // Taken, claimed (nothing was pending), and the first read held.
        eventually(|| gate.waiting.load(Ordering::Acquire)).await;
        broker.publish(&[event(1, 0)]).await.unwrap();
        // A read of the previous owner that reached Redis only now takes
        // the first event: it is pending there, not delivered.
        let late: Value = redis::cmd("XREADGROUP")
            .arg("GROUP")
            .arg("bot")
            .arg("previous")
            .arg("COUNT")
            .arg(1)
            .arg("STREAMS")
            .arg(broker.stream(0))
            .arg(">")
            .query_async(&mut store.connection())
            .await
            .unwrap();
        assert_eq!(streams(late).unwrap()[0].1.len(), 1);
        let rest: Vec<_> = (2..=5).map(|seq| event(seq, 0)).collect();
        broker.publish(&rest).await.unwrap();
        gate.open.notify_one();

        let seqs = collect(&mut [&mut running], 5).await;
        assert_eq!(seqs, [1, 2, 3, 4, 5], "the partition is delivered in order");
        assert_eq!(stats.claimed(), 1);
        eventually(|| stats.acknowledged() == 5).await;
        assert_eq!(pending_count(&store, &broker.stream(0)).await, 0);
        running.stop().await;
        delete(&store, &prefix).await;
    }

    #[tokio::test]
    async fn a_partition_given_up_behind_a_full_pipeline_moves_at_once() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let (store, prefix) = connect(&url, "broker-handover-blocked").await;
        let broker = RedisBroker::new(store.clone()).partitions(2);
        let setup = |name: &str| {
            broker
                .consumer("bot")
                .name(name)
                .lease_ttl(Duration::from_secs(1))
                .poll(Duration::from_millis(50))
        };
        // One read takes all six: partition 0's entries come first in it,
        // then partition 1's.
        let events: Vec<_> = (1..=3)
            .flat_map(|seq| [event(seq, 0), event(seq, 1)])
            .collect();
        broker.publish(&events).await.unwrap();
        // One slot: "a" hands out events 1 and 2 of partition 0 and then
        // waits for room, with the rest of the read still to hand out.
        let mut old = start_with(setup("a"), 1);
        let first = timeout(LIMIT, old.received.recv()).await.unwrap().unwrap();
        assert_eq!((first.envelope.partition, first.envelope.seq), (0, 1));

        // Partition 1 moves to "b" although "a" is stuck on partition 0:
        // its entries in the read were never handed out, so they reach
        // "b" as first deliveries.
        let mut new = start(setup("b"));
        let mut moved = Vec::new();
        while moved.len() < 3 {
            let delivery = timeout(LIMIT, new.received.recv()).await.unwrap().unwrap();
            let envelope = &delivery.envelope;
            moved.push((envelope.partition, envelope.seq, envelope.attempt));
        }
        assert_eq!(moved, [(1, 1, 0), (1, 2, 0), (1, 3, 0)]);

        // "a" goes on with partition 0 only.
        drop(first);
        let mut rest = Vec::new();
        while rest.len() < 2 {
            let delivery = timeout(LIMIT, old.received.recv()).await.unwrap().unwrap();
            rest.push((delivery.envelope.partition, delivery.envelope.seq));
        }
        assert_eq!(rest, [(0, 2), (0, 3)]);
        old.stop().await;
        new.stop().await;
        delete(&store, &prefix).await;
    }

    #[tokio::test]
    async fn an_event_no_handler_got_does_not_count_as_a_delivery() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let (store, prefix) = connect(&url, "broker-uncounted").await;
        let broker = RedisBroker::new(store.clone()).partitions(1);
        let events: Vec<_> = (1..=4).map(|seq| event(seq, 0)).collect();
        broker.publish(&events).await.unwrap();
        let setup = || {
            broker
                .consumer("bot")
                .name("a")
                .lease_ttl(Duration::from_secs(1))
                .poll(Duration::from_millis(50))
        };
        // Reads all four, hands out the first and has room for one more.
        let mut old = start_with(setup(), 1);
        let first = timeout(LIMIT, old.received.recv()).await.unwrap().unwrap();
        assert_eq!(first.envelope.seq, 1);
        drop(first);
        // Stops with 2 in the pipeline's channel and the others waiting.
        old.stop().await;

        let mut new = start(setup());
        let mut attempts = Vec::new();
        while attempts.len() < 2 {
            let delivery = timeout(LIMIT, new.received.recv()).await.unwrap().unwrap();
            if delivery.envelope.seq > 2 {
                attempts.push((delivery.envelope.seq, delivery.envelope.attempt));
            }
        }
        assert_eq!(attempts, [(3, 0), (4, 0)]);
        new.stop().await;
        delete(&store, &prefix).await;
    }

    #[tokio::test]
    async fn a_dedup_window_of_any_length_is_accepted() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let (store, prefix) = connect(&url, "broker-dedup-max").await;
        let broker = RedisBroker::new(store.clone()).partitions(1);
        broker.publish(&[event(1, 0)]).await.unwrap();
        let consumer = broker
            .consumer("bot")
            .name("a")
            .poll(Duration::from_millis(50))
            .dedup_window(Duration::MAX);
        let stats = consumer.stats();
        let mut running = start(consumer);
        let delivery = timeout(LIMIT, running.received.recv()).await.unwrap();
        drop(delivery.unwrap());
        eventually(|| stats.acknowledged() == 1).await;
        assert_eq!(pending_count(&store, &broker.stream(0)).await, 0);
        running.stop().await;
        delete(&store, &prefix).await;
    }

    #[tokio::test]
    async fn a_claim_that_fails_does_not_count_as_a_delivery() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let (store, prefix) = connect(&url, "broker-failed-claim").await;
        let broker = RedisBroker::new(store.clone()).partitions(1);
        broker.publish(&[event(1, 0), event(2, 0)]).await.unwrap();
        // A consumer that is gone took both, the first one too often, and
        // Redis refuses the quarantine.
        let quarantine = broker.quarantine(0);
        let setup = "redis.call('XGROUP', 'CREATE', KEYS[1], 'bot', '0') \
                     local read = redis.call('XREADGROUP', 'GROUP', 'bot', 'gone', \
                       'STREAMS', KEYS[1], '>')[1][2] \
                     redis.call('XCLAIM', KEYS[1], 'bot', 'gone', 0, read[1][1], \
                       'RETRYCOUNT', 9) \
                     redis.call('SET', KEYS[2], 'no stream')";
        let () = Script::new(setup)
            .key(broker.stream(0))
            .key(&quarantine)
            .invoke_async(&mut store.connection())
            .await
            .unwrap();
        let consumer = broker
            .consumer("bot")
            .name("a")
            .lease_ttl(Duration::from_secs(1))
            .poll(Duration::from_millis(50));
        let stats = consumer.stats();
        let mut running = start(consumer);
        // More tries than deliveries are allowed; each takes both events.
        eventually(|| stats.claimed() >= 4).await;
        let () = redis::cmd("DEL")
            .arg(&quarantine)
            .query_async(&mut store.connection())
            .await
            .unwrap();
        let second = timeout(LIMIT, running.received.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!((second.envelope.seq, second.envelope.attempt), (2, 1));
        assert_eq!(stats.quarantined(), 1);
        drop(second);
        running.stop().await;
        delete(&store, &prefix).await;
    }

    #[tokio::test]
    async fn a_consumer_leaves_although_its_leases_cannot_be_released() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let (store, prefix) = connect(&url, "broker-stuck-release").await;
        let broker = RedisBroker::new(store.clone()).partitions(8);
        let consumer = broker
            .consumer("bot")
            .name("a")
            .poll(Duration::from_millis(50));
        let stats = consumer.stats();
        let stuck = Arc::clone(&consumer.stuck_releases);
        let running = start(consumer);
        eventually(|| stats.partitions() == 8).await;
        stuck.store(true, Ordering::Release);
        // Two seconds for all of them, not for each.
        timeout(Duration::from_secs(8), running.stop())
            .await
            .expect("the consumer does not wait for the releases");
        assert_eq!(stats.partitions(), 0);
        delete(&store, &prefix).await;
    }

    #[tokio::test]
    async fn a_consumer_stops_although_an_acknowledgement_is_not_answered() {
        let Some(url) = crate::test_url() else {
            return;
        };
        let (store, prefix) = connect(&url, "broker-stuck-ack").await;
        let broker = RedisBroker::new(store.clone()).partitions(1);
        let consumer = broker
            .consumer("bot")
            .name("a")
            .poll(Duration::from_millis(50));
        let stats = consumer.stats();
        consumer.fail_acks.store(u32::MAX, Ordering::Release);
        let mut running = start(consumer);
        eventually(|| stats.partitions() == 1).await;
        let raw = Bytes::from_static(br#"{"op":0,"s":1,"t":"TYPING_START","d":{}}"#);
        let envelope = EventEnvelope::new(0, "s", 1, 1, 0, "TYPING_START", raw, Wall::UNIX_EPOCH);
        broker.publish(&[envelope]).await.unwrap();
        drop(timeout(LIMIT, running.received.recv()).await.unwrap());
        timeout(Duration::from_secs(8), running.stop())
            .await
            .expect("the consumer does not wait for the acknowledgement");
        assert_eq!(stats.acknowledged(), 0);
        delete(&store, &prefix).await;
    }

    async fn delete_user(store: &RedisStore, user: &str) {
        let () = redis::cmd("ACL")
            .arg("DELUSER")
            .arg(user)
            .query_async(&mut store.connection())
            .await
            .unwrap();
    }

    /// `store`, reached at `url`, as a new user `user` who may do everything
    /// but call `denied`; `None` on a cluster, where every node would need the
    /// user.
    async fn without_right(
        store: &RedisStore,
        url: &str,
        prefix: &str,
        user: &str,
        denied: &str,
    ) -> Option<RedisStore> {
        let (scheme, address) = url.split_once("://")?;
        if scheme.contains("cluster") {
            return None;
        }
        let address = address.rsplit_once('@').map_or(address, |(_, host)| host);
        // One that a failed test left behind, with its connections.
        delete_user(store, user).await;
        let () = redis::cmd("ACL")
            .arg("SETUSER")
            .arg(user)
            .arg(&["reset", "on", "nopass", "~*", "&*", "+@all"])
            .arg(format!("-{denied}"))
            .query_async(&mut store.connection())
            .await
            .unwrap();
        let limited = RedisStore::builder(&format!("{scheme}://{user}:any@{address}"))
            .prefix(prefix)
            .connect()
            .await
            .unwrap();
        Some(limited)
    }

    /// Without the right to claim, the events of a partition would stay
    /// unread for as long as the consumer goes on trying.
    #[tokio::test]
    async fn a_missing_right_to_claim_ends_the_run() {
        const USER: &str = "rda-test-no-claims";
        let Some(url) = crate::test_url() else {
            return;
        };
        let (store, prefix) = connect(&url, "broker-no-claims").await;
        let Some(limited) = without_right(&store, &url, &prefix, USER, "xclaim").await else {
            return;
        };
        let broker = RedisBroker::new(store.clone()).partitions(1);
        broker.publish(&[event(1, 0)]).await.unwrap();
        // A consumer that is gone left the event pending.
        create_groups(&broker, "bot").await.unwrap();
        let _: Value = redis::cmd("XREADGROUP")
            .arg(&["GROUP", "bot", "gone", "STREAMS"])
            .arg(broker.stream(0))
            .arg(">")
            .query_async(&mut store.connection())
            .await
            .unwrap();

        let consumer = RedisBroker::new(limited)
            .partitions(1)
            .consumer("bot")
            .name("a")
            .poll(Duration::from_millis(50));
        let running = start(consumer);
        let ended = timeout(LIMIT, running.task).await;
        delete_user(&store, USER).await;
        delete(&store, &prefix).await;
        let error = ended.unwrap().unwrap().unwrap_err().to_string();
        assert!(error.contains("xclaim"), "{error}");
    }

    /// Without the right to acknowledge, handled events would come back until
    /// they are quarantined.
    #[tokio::test]
    async fn a_missing_right_to_acknowledge_ends_the_run() {
        const USER: &str = "rda-test-no-acks";
        let Some(url) = crate::test_url() else {
            return;
        };
        let (store, prefix) = connect(&url, "broker-no-acks").await;
        let Some(limited) = without_right(&store, &url, &prefix, USER, "xack").await else {
            return;
        };
        let broker = RedisBroker::new(store.clone()).partitions(1);
        broker.publish(&[event(1, 0)]).await.unwrap();
        let consumer = RedisBroker::new(limited)
            .partitions(1)
            .consumer("bot")
            .name("a")
            .poll(Duration::from_millis(50));
        let stats = consumer.stats();
        let mut running = start(consumer);
        let delivery = timeout(LIMIT, running.received.recv()).await;
        drop(delivery);
        let ended = timeout(LIMIT, running.task).await;
        let pending = pending_count(&store, &broker.stream(0)).await;
        delete_user(&store, USER).await;
        delete(&store, &prefix).await;
        let error = ended.unwrap().unwrap().unwrap_err().to_string();
        assert!(error.contains("xack"), "{error}");
        assert_eq!((stats.delivered(), stats.acknowledged()), (1, 0));
        assert_eq!(pending, 1, "it stays for the next consumer");
    }
}
