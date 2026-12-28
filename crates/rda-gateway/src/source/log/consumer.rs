//! [`LogConsumer`]: the worker side of the log broker, an
//! [`EventSource`].

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Boot, Clock, Mono};
use rda_base::trace::TraceContext;
use rda_rt::tokio::Cancellation;
use rda_store::{Expect, Hold, Lease, Renewal, StoreError};
use tokio::sync::mpsc;
use tokio::task::{JoinError, JoinHandle, JoinSet};

use super::broker::{LogBroker, LogCommands, Owned};
use super::record::{Commit, decode_members, encode_members};
use super::{Append, LogEntry, Topic};
use crate::pipeline::watermark::SeqToken;
use crate::source::command::CommandSink;
use crate::source::{
    Deliveries, Delivery, EventEnvelope, EventSource, PartitionHooks, SourceError, codec,
    is_passing,
};

/// What a task that renews a partition's lease returns: the answer of the
/// store, the partition, and when it asked.
type Renewed = (Result<Lease, StoreError>, Arc<Part>, Boot);

/// How long a stopping consumer waits for events still being handled.
const ACK_GRACE: Duration = Duration::from_secs(10);
/// How long a stopping consumer waits for one call of the log or the store.
const STORE_GRACE: Duration = Duration::from_secs(2);
/// How long a stopping consumer takes at most to give up its partitions, once
/// their readers ended. Together with the waits before it, that normally fits
/// into the 10 seconds a client gives its shutdown.
const LEAVE_GRACE: Duration = Duration::from_secs(5);
/// How long to wait before retrying after the log or the store failed.
const RETRY: Duration = Duration::from_secs(1);
/// How often a paused reader looks whether it may read again.
const SETTLE: Duration = Duration::from_millis(20);
/// Acknowledgements handled in one go at most.
const ACK_BATCH: usize = 512;
/// Compare-and-set attempts on the member list before giving up a round.
const MEMBER_TRIES: usize = 8;

/// Counters of a [`LogConsumer`], for metrics and tests; see
/// [`LogConsumer::stats`].
#[derive(Debug, Default)]
pub struct LogConsumerStats {
    delivered: AtomicU64,
    acknowledged: AtomicU64,
    duplicates: AtomicU64,
    rejected: AtomicU64,
    quarantined: AtomicU64,
    redelivered: AtomicU64,
    fenced: AtomicU64,
    partitions: AtomicUsize,
}

impl LogConsumerStats {
    /// Events handed to the pipeline (redeliveries included).
    pub fn delivered(&self) -> u64 {
        self.delivered.load(Ordering::Relaxed)
    }

    /// Events whose token was dropped after handling.
    pub fn acknowledged(&self) -> u64 {
        self.acknowledged.load(Ordering::Relaxed)
    }

    /// Events dropped because their `(shard, session, seq)` was delivered
    /// recently (a publisher's retry that the log stored twice).
    pub fn duplicates(&self) -> u64 {
        self.duplicates.load(Ordering::Relaxed)
    }

    /// Records dropped because they were not valid envelopes or their MAC
    /// was missing or wrong. Anything above zero needs a look.
    pub fn rejected(&self) -> u64 {
        self.rejected.load(Ordering::Relaxed)
    }

    /// Events moved to the quarantine log after failing too often.
    pub fn quarantined(&self) -> u64 {
        self.quarantined.load(Ordering::Relaxed)
    }

    /// Events delivered again because an earlier owner of their partition
    /// did not finish them.
    pub fn redelivered(&self) -> u64 {
        self.redelivered.load(Ordering::Relaxed)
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

/// A worker's consumer of a [`LogBroker`] in one consumer group: an
/// [`EventSource`] for a client. Make it with [`LogBroker::consumer`].
///
/// While it runs, the consumer
///
/// 1. renews its entry in the group's member list every third of the
///    [lease TTL](Self::lease_ttl) and takes the leases of its share of the
///    partitions (partition `p` goes to the `p mod n`-th of the `n` live
///    members, ordered by name), giving up those that now belong to
///    another member once their events are handled;
/// 2. on taking a partition, reads the group's progress there; the oldest
///    unfinished event, once handed out [too often](Self::max_attempts),
///    is copied to the quarantine log and skipped;
/// 3. reads the partition from the committed offset, skipping events
///    finished already, and hands the rest to the pipeline, recording how
///    far it handed events out before it does;
/// 4. marks an event done when its token is dropped, and commits the
///    offset below which every event is done after each batch of
///    acknowledgements.
///
/// A partition whose lease was not renewed within 60% of the TTL is not
/// read until a renewal succeeds (self-fencing). A store call of these steps
/// that does not answer is given up before the next renewals are due, so it
/// does not hold them up. Progress is written with
/// compare-and-set: once another member took a partition over, this one's
/// writes fail and it stops reading there.
///
/// # Handing a partition over
///
/// When a partition belongs to another member after a rebalance, its
/// reader is stopped at once, even in the middle of a batch: it hands out
/// no further event, also not one it was waiting to fit into a full
/// pipeline. The consumer keeps renewing the partition's lease until the
/// reader has returned and every event it handed out was acknowledged, or
/// half a TTL has passed. Only then does it commit and release the lease,
/// never while the reader could still hand an event out, so the next owner
/// cannot deliver the partition at the same time. The commit written at
/// the release marks done exactly the events whose tokens were dropped,
/// and counts as earlier delivery attempts only the events actually handed
/// out: the next owner resumes after the last handled event, and the rest
/// of an interrupted batch reaches it as a first delivery. Events still
/// being handled when half a TTL has passed are delivered again by the
/// next owner (their late acknowledgements are ignored); that is the one
/// case in which a partition's events are handled in two places at once.
///
/// When stopped, it waits up to 10 seconds for the events still being
/// handled, commits, gives up its partitions and leaves the group. A log or
/// store that does not answer meanwhile holds it up for a few seconds only;
/// partitions it could not give up, like those of a consumer that crashed,
/// move after one lease TTL.
///
/// Clones share their counters; each clone joins as a member of its own
/// when run.
#[derive(Clone)]
pub struct LogConsumer {
    broker: LogBroker,
    group: Box<str>,
    name: Option<Box<str>>,
    lease_ttl: Duration,
    max_attempts: u32,
    batch: usize,
    recent: usize,
    stats: Arc<LogConsumerStats>,
    hooks: Option<Arc<dyn PartitionHooks>>,
    owned: Owned,
}

impl LogConsumer {
    pub(super) fn new(broker: LogBroker, group: &str) -> Self {
        Self {
            broker,
            group: group.into(),
            name: None,
            lease_ttl: Duration::from_secs(15),
            max_attempts: 3,
            batch: 128,
            recent: 4096,
            stats: Arc::default(),
            hooks: None,
            owned: Owned::default(),
        }
    }

    /// Names the consumer in the group (by default `consumer-<n>` with a
    /// number unique in the store). Names must be unique among the live
    /// members of a group.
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

    /// How long a partition lease and the member entry last without
    /// renewal (default 15 s, at least 1 s).
    #[must_use]
    pub fn lease_ttl(mut self, ttl: Duration) -> Self {
        self.lease_ttl = ttl.max(Duration::from_secs(1));
        self
    }

    /// After how many deliveries that were never finished the oldest
    /// unfinished event of a partition is quarantined instead of being
    /// delivered again (default 3, at least 1).
    #[must_use]
    pub fn max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = attempts.max(1);
        self
    }

    /// How many records one read of a partition takes at most (default
    /// 128).
    #[must_use]
    pub fn batch(mut self, batch: usize) -> Self {
        self.batch = batch.max(1);
        self
    }

    /// How many recent `(shard, session, seq)` keys each partition
    /// remembers to drop a publisher's repeats (default 4096).
    #[must_use]
    pub fn dedup_window(mut self, events: usize) -> Self {
        self.recent = events;
        self
    }

    /// Calls `hooks` when the consumer takes a partition (and waits for it
    /// before reading the partition) and when it gives one up.
    #[must_use]
    pub fn hooks(mut self, hooks: Arc<dyn PartitionHooks>) -> Self {
        self.hooks = Some(hooks);
        self
    }

    /// The consumer's counters; take the `Arc` before handing the consumer
    /// to a client.
    pub fn stats(&self) -> Arc<LogConsumerStats> {
        Arc::clone(&self.stats)
    }

    /// The sink for this consumer's gateway commands (see
    /// [`LogCommands`]). The client takes it through
    /// [`EventSource::commands`] by itself.
    pub fn commands(&self) -> LogCommands {
        LogCommands::new(self.broker.clone(), Arc::clone(&self.owned))
    }
}

impl fmt::Debug for LogConsumer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogConsumer")
            .field("broker", &self.broker)
            .field("group", &self.group)
            .field("name", &self.name)
            .field("lease_ttl", &self.lease_ttl)
            .finish_non_exhaustive()
    }
}

impl EventSource for LogConsumer {
    fn run(
        self: Box<Self>,
        deliveries: Deliveries,
        cancel: Cancellation,
    ) -> BoxFuture<'static, Result<(), SourceError>> {
        Box::pin(async move {
            let Some((run, received)) = Run::start(*self, &cancel).await? else {
                return Ok(());
            };
            let run = Arc::new(run);
            let stop = run.stop.clone();
            // A source dropped mid-run (a crash, an aborted task) takes its
            // readers with it.
            let _readers = AbortReaders(Arc::clone(&run));
            tokio::join!(
                Arc::clone(&run).assign(deliveries, &stop),
                run.acknowledge(received, &stop),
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
        Some(Arc::new(LogConsumer::commands(self)))
    }
}

/// Aborts the partition readers of a run that is dropped before it left
/// the group, and a write of progress that never returned.
struct AbortReaders(Arc<Run>);

impl Drop for AbortReaders {
    fn drop(&mut self) {
        let readers = self
            .0
            .readers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for reader in readers.iter() {
            reader.abort();
        }
        let committing = self
            .0
            .committing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(committing) = &*committing {
            committing.abort();
        }
    }
}

/// Marks a partition's reader as stopped when it returns or is aborted.
struct Stopped<'a>(&'a AtomicBool);

impl Drop for Stopped<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// One acknowledgement for the acknowledging loop.
struct Ack {
    partition: u32,
    /// The fence of the holding the event was delivered under: a later
    /// holding of the same partition ignores it.
    fence: u64,
    offset: u64,
    /// Whether a handler ran (a skipped record is done without one).
    handled: bool,
}

/// How many leases are renewed at once.
const RENEWALS: usize = 32;

/// How many finished offsets a commit record lists one by one, 8 bytes each;
/// more are written as ranges.
const MAX_OFFSETS: usize = 1024;

/// A partition's progress in this holding.
#[derive(Default)]
struct Progress {
    commit: Commit,
    /// The store version of the commit record; `None` when there is none.
    version: Option<u64>,
    /// Offsets read and not yet below `commit.next`, with whether each is
    /// done, in ascending order.
    queue: VecDeque<(u64, bool)>,
    /// Offsets finished by an earlier holding and not read yet.
    skip: BTreeSet<u64>,
    /// More of them, as the ranges of [`Commit::done`].
    skip_ranges: Vec<(u64, u64)>,
    /// One past the highest offset actually handed to the pipeline (or
    /// marked done without a handler); starts at the `delivered_to` the
    /// take-over found. `commit.delivered_to` is raised before a batch is
    /// handed out, so it can run ahead of this when a reader stops in the
    /// middle of a batch; a release lowers it back to this.
    handed_to: u64,
    /// Bumped on every change; a commit clears `dirty` only if nothing
    /// changed while it was written.
    changes: u64,
    written: u64,
    /// Recent `(shard, session, seq)` keys, oldest first.
    recent: VecDeque<(u32, Box<str>, u64)>,
    recent_set: HashSet<(u32, Box<str>, u64)>,
}

impl Progress {
    /// Marks `offset` done and advances the committed offset over the
    /// done prefix.
    fn done(&mut self, offset: u64) {
        if let Ok(index) = self.queue.binary_search_by_key(&offset, |&(o, _)| o) {
            self.queue[index].1 = true;
        }
        while let Some(&(offset, true)) = self.queue.front() {
            self.queue.pop_front();
            self.commit.next = offset + 1;
        }
        self.changes += 1;
    }

    /// The commit record as of now.
    fn record(&self) -> Commit {
        let mut commit = self.commit.clone();
        let done = self.queue.iter().filter(|(_, done)| *done);
        if done.clone().count() + self.skip.len() <= MAX_OFFSETS {
            commit.above = done
                .map(|&(offset, _)| offset)
                .chain(self.skip.iter().copied())
                .collect();
            commit.above.sort_unstable();
            commit.done.clone_from(&self.skip_ranges);
        } else {
            // The queue has every offset read, so two neighbours that are
            // both done have nothing unfinished between them.
            commit.above = self.skip.iter().copied().collect();
            commit.done = done_ranges(&self.queue);
            commit.done.extend(&self.skip_ranges);
        }
        commit
    }

    /// Whether an earlier holding finished `offset`, the one read now, and
    /// forgets what it finished up to there.
    fn was_finished(&mut self, offset: u64) -> bool {
        let finished = self.skip.contains(&offset)
            || self
                .skip_ranges
                .iter()
                .any(|&(first, last)| (first..=last).contains(&offset));
        self.skip = self.skip.split_off(&offset.saturating_add(1));
        self.skip_ranges.retain(|&(_, last)| last > offset);
        finished
    }
}

/// The ranges of offsets in `queue` that are done without one that is not in
/// between.
fn done_ranges(queue: &VecDeque<(u64, bool)>) -> Vec<(u64, u64)> {
    let mut ranges: Vec<(u64, u64)> = Vec::new();
    let mut open = false;
    for &(offset, done) in queue {
        match ranges.last_mut() {
            Some((_, last)) if done && open => *last = offset,
            _ if done => ranges.push((offset, offset)),
            _ => {}
        }
        open = done;
    }
    ranges
}

/// A partition this consumer holds.
struct Part {
    partition: u32,
    fence: u64,
    /// The lease and since when it lasts.
    hold: Mutex<Hold>,
    /// Set when the partition belongs to another member now.
    leaving: Mutex<Option<Mono>>,
    fenced: AtomicBool,
    /// Set when a write found another owner's progress.
    lost: AtomicBool,
    /// Stops the partition's reader.
    cancel: Cancellation,
    /// Set once the partition's reader has returned (or was aborted): it
    /// hands out none of the partition's events any more.
    stopped: AtomicBool,
    in_flight: Arc<AtomicUsize>,
    progress: Mutex<Progress>,
    /// Serializes the commit writes.
    writing: tokio::sync::Mutex<()>,
}

impl Part {
    fn hold(&self) -> MutexGuard<'_, Hold> {
        self.hold.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the rounds of [`Run::assign`] pass on to the next one.
struct Round {
    /// When the next renewals are due.
    next: Mono,
    /// When the member entry was last written.
    joined: Boot,
    /// The partition to look for free ones from.
    from: u32,
}

/// A running consumer.
struct Run {
    config: LogConsumer,
    name: String,
    clock: Arc<dyn Clock>,
    held: Mutex<BTreeMap<u32, Arc<Part>>>,
    acks: mpsc::UnboundedSender<Ack>,
    /// Tokens not yet dropped, over all partitions.
    outstanding: Arc<AtomicUsize>,
    readers: Mutex<Vec<JoinHandle<()>>>,
    /// The task writing progress again; see [`commit_all`](Self::commit_all).
    committing: Mutex<Option<JoinHandle<()>>>,
    /// Stops the run: the client stopping it, or [`passing`](Self::passing).
    stop: Cancellation,
    /// The error that ended the run, when trying again could not help.
    failed: Mutex<Option<StoreError>>,
}

impl Run {
    /// Names the consumer, retrying until the store answers; `None` when
    /// cancelled first.
    async fn start(
        config: LogConsumer,
        cancel: &Cancellation,
    ) -> Result<Option<(Self, mpsc::UnboundedReceiver<Ack>)>, StoreError> {
        let clock = Arc::clone(&config.broker.clock);
        loop {
            let named = async {
                config.broker.check_partitions().await?;
                match &config.name {
                    Some(name) => Ok(name.to_string()),
                    None => next_number(&config.broker)
                        .await
                        .map(|number| format!("consumer-{number}")),
                }
            };
            let result = tokio::select! {
                () = cancel.cancelled() => return Ok(None),
                result = named => result,
            };
            match result {
                Ok(name) => {
                    tracing::info!(consumer = %name, group = %config.group, "joined the broker");
                    let (acks, received) = mpsc::unbounded_channel();
                    let run = Self {
                        config,
                        name,
                        clock,
                        held: Mutex::default(),
                        acks,
                        outstanding: Arc::default(),
                        readers: Mutex::default(),
                        committing: Mutex::default(),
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

    fn held(&self) -> MutexGuard<'_, BTreeMap<u32, Arc<Part>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn broker(&self) -> &LogBroker {
        &self.config.broker
    }

    fn commit_key(&self, partition: u32) -> String {
        self.broker()
            .key(&format!("{}:commit:{partition}", self.config.group))
    }

    fn lease_key(&self, partition: u32) -> String {
        self.broker()
            .key(&format!("{}:partition:{partition}", self.config.group))
    }

    /// Whether `part` may be read: not being given up, not lost, and its
    /// lease renewed recently enough that no other member can have it.
    fn live(&self, part: &Part) -> bool {
        let leaving = part
            .leaving
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some();
        !leaving && !part.lost.load(Ordering::Acquire) && part.hold().is_live(self.clock.boot())
    }

    /// Waits until `part` may be read (see [`live`](Self::live)), which a
    /// renewal that succeeds again brings about; `false` once its reader
    /// is cancelled or the pipeline stopped.
    async fn wait_live(&self, part: &Part, deliveries: &Deliveries) -> bool {
        while !self.live(part) {
            if deliveries.is_closed() {
                return false;
            }
            if !part.fenced.swap(true, Ordering::AcqRel)
                && part
                    .leaving
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_none()
                && !part.lost.load(Ordering::Acquire)
            {
                tracing::warn!(
                    partition = part.partition,
                    "a broker partition's lease was not renewed in time; not reading it until it is"
                );
                self.config.stats.fenced.fetch_add(1, Ordering::Relaxed);
            }
            tokio::select! {
                () = part.cancel.cancelled() => return false,
                () = self.clock.sleep(SETTLE) => {}
            }
        }
        true
    }

    /// The membership and lease loop; spawns a reader per partition taken.
    async fn assign(self: Arc<Self>, deliveries: Deliveries, cancel: &Cancellation) {
        let every = self.config.lease_ttl / 3;
        let mut round = Round {
            next: self.clock.mono(),
            joined: self.clock.boot(),
            from: 0,
        };
        while !cancel.is_cancelled() && !deliveries.is_closed() {
            // Renewals are due every third of the TTL, however long the rest
            // of a round takes.
            round.next = self.clock.mono().saturating_add(every);
            let assigned = self.rebalance(&deliveries, cancel, &mut round).await;
            self.publish_owned();
            if let Err(error) = assigned {
                let Some(error) = self.passing(error) else {
                    return;
                };
                tracing::warn!(%error, "assigning the broker's partitions failed; retrying");
            }
            if cancel.is_cancelled() {
                // Leaving writes the progress.
                return;
            }
            self.commit_all();
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.clock.sleep_until(round.next) => {}
            }
        }
    }

    /// Writes the progress of every partition again whose last write failed,
    /// in a task of its own: the renewals do not wait for it. Cut off
    /// instead, a write could reach the store all the same, and the next one
    /// would then look like another member's. One that never returns keeps
    /// later ones from starting.
    fn commit_all(self: &Arc<Self>) {
        let mut committing = self
            .committing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if committing.as_ref().is_some_and(|task| !task.is_finished()) {
            return;
        }
        let run = Arc::clone(self);
        *committing = Some(tokio::spawn(async move {
            let parts: Vec<Arc<Part>> = run.held().values().cloned().collect();
            for part in parts {
                run.commit(&part).await;
            }
        }));
    }

    /// Waits for the store call `call`, at most until `until`, and once the
    /// run stops for at most [`STORE_GRACE`].
    ///
    /// # Errors
    ///
    /// Its error, or that the store is unavailable when it did not answer in
    /// time.
    async fn within<T>(
        &self,
        until: Mono,
        call: impl Future<Output = Result<T, StoreError>>,
    ) -> Result<T, StoreError> {
        // Biased towards the store, so an answer that is there when the time
        // is up still counts.
        tokio::select! {
            biased;
            result = call => result,
            () = self.clock.sleep_until(until) => Err(StoreError::unavailable(
                "the store did not answer in time",
            )),
            () = self.overdue() => Err(StoreError::unavailable(
                "the store did not answer in time while the consumer stopped",
            )),
        }
    }

    /// Completes when a call made now has had its time while the run stops:
    /// [`STORE_GRACE`] after the stop, or from now when it is stopping
    /// already.
    async fn overdue(&self) {
        self.stop.cancelled().await;
        self.clock.sleep(STORE_GRACE).await;
    }

    /// Waits for `tasks`, at most until `until`, and aborts those still
    /// running then: stuck in a call that never answers, or they would have
    /// seen that the run stops.
    async fn end(&self, tasks: Vec<JoinHandle<()>>, until: Mono) {
        for mut task in tasks {
            tokio::select! {
                biased;
                _ = &mut task => {}
                () = self.clock.sleep_until(until) => {
                    tracing::warn!("the broker's log or store does not answer; stopping without it");
                    task.abort();
                    let _ = task.await;
                }
            }
        }
    }

    /// Takes note of what a renewal said about the lease of a partition, and
    /// keeps the first failure in `failed`: one partition that cannot be
    /// renewed does not keep the others from it.
    async fn renewed(
        &self,
        done: Option<Result<Renewed, JoinError>>,
        failed: &mut Option<StoreError>,
    ) {
        let Some(Ok((answer, part, asked))) = done else {
            return;
        };
        let renewal = part.hold().renewed(asked, self.config.lease_ttl, answer);
        match renewal {
            Renewal::Held => part.fenced.store(false, Ordering::Release),
            Renewal::Lost(_) => {
                tracing::warn!(
                    partition = part.partition,
                    "lost a broker partition's lease; stopping there"
                );
                part.lost.store(true, Ordering::Release);
                self.drop_part(&part, None).await;
            }
            Renewal::Failed(error) => {
                failed.get_or_insert(error);
            }
        }
    }

    /// Renews the leases and the member entry, and moves partitions towards
    /// this consumer's share.
    ///
    /// Nothing here takes longer than until the next renewals are due: each
    /// store call is given up in time, so one that never answers (a stalled
    /// connection) costs its own partition the round, not the leases of the
    /// others.
    async fn rebalance(
        self: &Arc<Self>,
        deliveries: &Deliveries,
        cancel: &Cancellation,
        round: &mut Round,
    ) -> Result<(), StoreError> {
        let next = round.next;
        let ttl = self.config.lease_ttl;
        // Without a member entry of this consumer the others share its
        // partitions among them: it lets them have the leases.
        let failed = if self.clock.boot().saturating_duration_since(round.joined) < ttl {
            self.renew_leases().await
        } else {
            None
        };
        let asked = self.clock.boot();
        let members = async {
            // A gateway process may have started, or been set up anew, since.
            self.broker().check_partitions().await?;
            self.heartbeat(false).await
        };
        let members = self.within(next, members).await?;
        round.joined = asked;
        let Some(index) = members.iter().position(|member| *member == self.name) else {
            return Ok(());
        };
        let count = u32::try_from(members.len()).unwrap_or(u32::MAX);
        let index = u32::try_from(index).unwrap_or(0);
        let mine = |partition: u32| partition % count == index;
        self.give_up_others(mine, next).await;
        let partitions = self.broker().partitions;
        let from = round.from;
        for partition in (from..partitions).chain(0..from).filter(|&p| mine(p)) {
            if self.held().contains_key(&partition) {
                continue;
            }
            // The renewals come first; the rest is taken after them.
            if self.clock.mono() >= next || cancel.is_cancelled() {
                break;
            }
            // Before the call, like a renewal: the lease runs from some time
            // before the answer, which can take long.
            let asked = self.clock.boot();
            let key = self.lease_key(partition);
            let lease = self.broker().leases.acquire(&key, &self.name, ttl);
            // One whose lease cannot be taken does not keep the ones after it
            // from this consumer for good: the next round starts there.
            let lease = self.within(next, lease).await.inspect_err(|_| {
                round.from = (partition + 1) % partitions;
            })?;
            let Some(lease) = lease else { continue };
            tracing::debug!(partition, fence = lease.fence, "took a broker partition");
            let part = Arc::new(Part {
                partition,
                fence: lease.fence,
                hold: Mutex::new(Hold::new(lease, asked, ttl)),
                leaving: Mutex::default(),
                fenced: AtomicBool::new(false),
                lost: AtomicBool::new(false),
                cancel: cancel.child(),
                stopped: AtomicBool::new(false),
                in_flight: Arc::default(),
                progress: Mutex::default(),
                writing: tokio::sync::Mutex::new(()),
            });
            self.held().insert(partition, Arc::clone(&part));
            let reader = tokio::spawn(Arc::clone(self).read(part, deliveries.clone()));
            self.readers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(reader);
        }
        failed.map_or(Ok(()), Err)
    }

    /// Renews the leases held now and drops the partitions that were lost;
    /// the first failure, if one could not be renewed.
    ///
    /// Each renewal has half the time between two rounds, which leaves the
    /// other half for the rest of the round.
    async fn renew_leases(self: &Arc<Self>) -> Option<StoreError> {
        let ttl = self.config.lease_ttl;
        let held: Vec<Arc<Part>> = self.held().values().cloned().collect();
        let mut renewing = JoinSet::new();
        let mut failed = None;
        for part in held {
            if part.lost.load(Ordering::Acquire) {
                self.drop_part(&part, None).await;
                continue;
            }
            // Side by side: one after another, the renewals of many
            // partitions could take longer than the leases last.
            while renewing.len() >= RENEWALS {
                self.renewed(renewing.join_next().await, &mut failed).await;
            }
            let run = Arc::clone(self);
            let _ = renewing.spawn(async move {
                let lease = part.hold().lease().clone();
                let asked = run.clock.boot();
                let until = run.clock.mono().saturating_add(ttl / 6);
                let renewal = run.broker().leases.renew(&lease, ttl);
                let answer = run.within(until, renewal).await;
                (answer, part, asked)
            });
        }
        while !renewing.is_empty() {
            self.renewed(renewing.join_next().await, &mut failed).await;
        }
        failed
    }

    /// Stops reading the partitions held that are not `mine` any more, and
    /// gives up those whose events are handled, waiting for the store until
    /// `next`.
    async fn give_up_others(&self, mine: impl Fn(u32) -> bool, next: Mono) {
        let now = self.clock.mono();
        let held: Vec<Arc<Part>> = self.held().values().cloned().collect();
        for part in held {
            if self.stop.is_cancelled() {
                // Leaving gives them all up.
                return;
            }
            let leaving = {
                let mut leaving = part.leaving.lock().unwrap_or_else(PoisonError::into_inner);
                if leaving.is_none() && !mine(part.partition) {
                    // Stop the reader at once, even in the middle of a
                    // batch, and give the partition up once its events
                    // are handled (or after half a TTL).
                    *leaving = Some(now.saturating_add(self.config.lease_ttl / 2));
                    part.cancel.cancel();
                }
                *leaving
            };
            // Never before the reader stopped, deadline or not: until then
            // it may still hand out events, and the lease (renewed
            // meanwhile) is what keeps the next owner from delivering the
            // same ones. The reader sets `stopped` before it returns, so
            // once it is seen no event can be added to `in_flight`.
            let stopped = part.stopped.load(Ordering::Acquire);
            let idle = part.in_flight.load(Ordering::Acquire) == 0;
            if let Some(deadline) = leaving
                && stopped
                && (idle || now >= deadline)
            {
                self.drop_part(&part, Some(next)).await;
            }
        }
    }

    /// Stops reading `part` and tells the hooks. With a time in `graceful`
    /// it also commits its progress and gives up its lease, waiting for the
    /// store until then.
    ///
    /// A graceful drop must only happen once the partition's reader has
    /// stopped: the commit it writes then covers exactly the events handed
    /// out, so the next owner resumes right after the last one handled.
    async fn drop_part(&self, part: &Arc<Part>, graceful: Option<Mono>) {
        part.cancel.cancel();
        self.held().remove(&part.partition);
        if let Some(until) = graceful {
            {
                // Events claimed as handed out but never handed out (the
                // rest of a batch the reader stopped in) are no delivery
                // attempt for the next owner to count.
                let mut progress = part.progress();
                if progress.commit.delivered_to > progress.handed_to {
                    progress.commit.delivered_to = progress.handed_to;
                    progress.changes += 1;
                }
            }
            let commit = async { Ok(self.commit(part).await) };
            if let Err(error) = self.within(until, commit).await {
                tracing::warn!(%error, partition = part.partition, "cannot commit broker progress; the next owner handles some events again");
            }
            let lease = part.hold().lease().clone();
            let release = self.broker().leases.release(&lease);
            if let Err(error) = self.within(until, release).await {
                tracing::warn!(%error, partition = part.partition, "cannot release a partition lease");
            }
        }
        if let Some(hooks) = &self.config.hooks {
            hooks.released(part.partition, self.broker().partitions);
        }
        self.publish_owned();
    }

    /// Writes the member entry (or with `leave`, removes it) and returns
    /// the live members, sorted.
    async fn heartbeat(&self, leave: bool) -> Result<Vec<String>, StoreError> {
        let kv = &self.broker().kv;
        let key = self.broker().key(&format!("{}:members", self.config.group));
        let ttl = self.config.lease_ttl;
        let ttl_ms = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX);
        for _ in 0..MEMBER_TRIES {
            let now = kv.now().await?.as_unix_millis();
            let entry = kv.get(&key).await?;
            let (mut members, expect) = match entry {
                Some(entry) => (
                    decode_members(&entry.value).unwrap_or_default(),
                    Expect::Version(entry.version),
                ),
                None => (Vec::new(), Expect::Absent),
            };
            let now = u64::try_from(now).unwrap_or(0);
            members.retain(|(name, expires)| *expires > now && *name != self.name);
            if !leave {
                let expires = now.saturating_add(u64::try_from(ttl_ms).unwrap_or(u64::MAX));
                members.push((self.name.clone(), expires));
            }
            match kv
                .put(&key, encode_members(&members), Some(ttl * 4), expect)
                .await
            {
                Ok(_) => {
                    let mut names: Vec<String> =
                        members.into_iter().map(|(name, _)| name).collect();
                    names.sort_unstable();
                    return Ok(names);
                }
                Err(error) if error.is_conflict() => {}
                Err(error) => return Err(error),
            }
        }
        Err(StoreError::conflict(
            "the broker's member list kept changing; retrying",
        ))
    }

    /// Shares the partitions held now with the command sink and the stats.
    fn publish_owned(&self) {
        let (count, live) = {
            let held = self.held();
            let live: BTreeSet<u32> = held
                .values()
                .filter(|part| self.live(part))
                .map(|part| part.partition)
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

    /// Writes `part`'s progress if it changed. A conflict means another
    /// member owns the partition now: this one stops reading there.
    async fn commit(&self, part: &Part) -> bool {
        let _writing = part.writing.lock().await;
        let (record, version, changes) = {
            let progress = part.progress();
            // Until the take-over wrote the record there is nothing of
            // this holding to write.
            if progress.version.is_none() {
                return !part.lost.load(Ordering::Acquire);
            }
            if progress.written == progress.changes {
                return true;
            }
            (progress.record(), progress.version, progress.changes)
        };
        if part.lost.load(Ordering::Acquire) {
            return false;
        }
        let expect = version.map_or(Expect::Absent, Expect::Version);
        let key = self.commit_key(part.partition);
        match self
            .broker()
            .kv
            .put(&key, record.encode(), None, expect)
            .await
        {
            Ok(version) => {
                let mut progress = part.progress();
                progress.version = Some(version);
                progress.written = changes;
                true
            }
            Err(error) if error.is_conflict() => {
                tracing::warn!(
                    partition = part.partition,
                    "another consumer took over a broker partition; stopping there"
                );
                part.lost.store(true, Ordering::Release);
                part.cancel.cancel();
                false
            }
            Err(error) => {
                if let Some(error) = self.passing(error) {
                    tracing::warn!(%error, partition = part.partition, "cannot commit broker progress; retrying");
                }
                false
            }
        }
    }

    /// Reads the group's progress in `part` and takes it over: warms the
    /// hooks, quarantines the oldest unfinished event if it failed too
    /// often, and records this holding. Returns the head's delivery count
    /// and how far events were handed out before; `None` when the
    /// partition was lost or the reader cancelled.
    async fn take_over(&self, part: &Arc<Part>) -> Option<(u32, u64)> {
        if let Some(hooks) = &self.config.hooks {
            tokio::select! {
                () = part.cancel.cancelled() => return None,
                () = hooks.acquired(part.partition, self.broker().partitions) => {}
            }
        }
        loop {
            match self.try_take_over(part).await {
                Ok(taken) => return taken,
                Err(error) => {
                    let error = self.passing(error)?;
                    tracing::warn!(%error, partition = part.partition, "cannot take over a broker partition yet; retrying");
                }
            }
            tokio::select! {
                () = part.cancel.cancelled() => return None,
                () = self.clock.sleep(RETRY) => {}
            }
        }
    }

    async fn try_take_over(&self, part: &Arc<Part>) -> Result<Option<(u32, u64)>, StoreError> {
        let key = self.commit_key(part.partition);
        let entry = self.broker().kv.get(&key).await?;
        let (mut commit, version) = match entry {
            Some(entry) => {
                let commit = Commit::decode(&entry.value)
                    .ok_or_else(|| StoreError::corrupt("a broker commit record does not decode"))?;
                (commit, Some(entry.version))
            }
            None => (Commit::default(), None),
        };
        if self
            .started_over(part.partition, commit.next.max(commit.delivered_to))
            .await?
        {
            commit = Commit::default();
        }
        let mut attempts = 0;
        if commit.delivered_to > commit.next {
            let before = if commit.attempts_at == commit.next {
                commit.attempts
            } else {
                0
            };
            attempts = before.saturating_add(1);
        }
        if attempts >= self.config.max_attempts
            && let Some(head) = self.head(part.partition, commit.next).await?
            && head.offset < commit.delivered_to
        {
            tracing::error!(
                partition = part.partition,
                offset = head.offset,
                attempts,
                "a broker event failed too often and was quarantined"
            );
            self.quarantine(part.partition, &head).await?;
            commit.next = head.offset + 1;
            commit.above.retain(|&offset| offset > head.offset);
            commit.done.retain(|&(_, last)| last > head.offset);
            attempts = 0;
        }
        commit.attempts_at = commit.next;
        commit.attempts = attempts;
        let delivered_to = commit.delivered_to;
        let expect = version.map_or(Expect::Absent, Expect::Version);
        match self
            .broker()
            .kv
            .put(&key, commit.encode(), None, expect)
            .await
        {
            Ok(version) => {
                let mut progress = part.progress();
                progress.skip = commit.above.iter().copied().collect();
                progress.skip_ranges.clone_from(&commit.done);
                progress.handed_to = commit.delivered_to;
                progress.commit = commit;
                progress.version = Some(version);
                Ok(Some((attempts, delivered_to)))
            }
            Err(error) if error.is_conflict() => {
                part.lost.store(true, Ordering::Release);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Whether the log counts `partition` from its beginning again, so that
    /// `position` belongs to a log that no longer exists.
    async fn started_over(&self, partition: u32, position: u64) -> Result<bool, StoreError> {
        let next = self
            .broker()
            .log
            .next_offset(Topic::Events, partition)
            .await?;
        let started_over = next.is_some_and(|next| next < position);
        if started_over {
            tracing::warn!(
                partition,
                position,
                next,
                "the broker's log was deleted or lost its data; reading the partition from its \
                 beginning"
            );
        }
        Ok(started_over)
    }

    /// The first record of `partition` at or after `offset`, if the log
    /// has one now.
    async fn head(&self, partition: u32, offset: u64) -> Result<Option<LogEntry>, StoreError> {
        let mut reader = self
            .broker()
            .log
            .open(Topic::Events, partition, Some(offset))
            .await?;
        tokio::select! {
            read = reader.next(1) => Ok(read?.into_iter().next()),
            // Nothing there: the head was trimmed away.
            () = self.clock.sleep(Duration::from_millis(250)) => Ok(None),
        }
    }

    /// Copies `entry` to the quarantine log of `partition`.
    async fn quarantine(&self, partition: u32, entry: &LogEntry) -> Result<(), StoreError> {
        let id = format!("{}:{partition}:{}", self.config.group, entry.offset);
        let record = [Append::new(partition, Some(&id), &entry.data)
            .with_traceparent(entry.traceparent.as_deref())];
        self.broker().log.append(Topic::Quarantine, &record).await?;
        self.config
            .stats
            .quarantined
            .fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// The reader of one partition: takes it over, then hands its events
    /// to the pipeline until the partition is given up or lost.
    async fn read(self: Arc<Self>, part: Arc<Part>, deliveries: Deliveries) {
        let _stopped = Stopped(&part.stopped);
        let Some((head_attempts, delivered_to)) = self.take_over(&part).await else {
            return;
        };
        let mut position = part.progress().commit.next;
        let mut head = true;
        let mut reader = None;
        loop {
            if part.cancel.is_cancelled() || deliveries.is_closed() {
                return;
            }
            if !self.wait_live(&part, &deliveries).await {
                return;
            }
            let open = match reader.take() {
                Some(open) => Ok(open),
                None => match self.started_over(part.partition, position).await {
                    // Give the partition up: the next holder, usually this
                    // consumer, takes it over from the beginning.
                    Ok(true) => {
                        part.lost.store(true, Ordering::Release);
                        return;
                    }
                    Ok(false) => {
                        self.broker()
                            .log
                            .open(Topic::Events, part.partition, Some(position))
                            .await
                    }
                    Err(error) => Err(error),
                },
            };
            let mut open = match open {
                Ok(open) => open,
                Err(error) => {
                    let Some(error) = self.passing(error) else {
                        return;
                    };
                    tracing::warn!(%error, partition = part.partition, "cannot read a broker partition; retrying");
                    tokio::select! {
                        () = part.cancel.cancelled() => return,
                        () = self.clock.sleep(RETRY) => continue,
                    }
                }
            };
            // Wake now and then to notice a lost lease.
            let read = tokio::select! {
                () = part.cancel.cancelled() => return,
                read = open.next(self.config.batch) => Some(read),
                () = self.clock.sleep(self.config.lease_ttl / 3) => None,
            };
            let entries = match read {
                None => {
                    // A reader waits for ever where a log that counts from its
                    // beginning again has nothing yet.
                    let looked = tokio::select! {
                        () = part.cancel.cancelled() => return,
                        looked = self.started_over(part.partition, position) => looked,
                    };
                    match looked {
                        Ok(true) => {
                            part.lost.store(true, Ordering::Release);
                            return;
                        }
                        Ok(false) => {}
                        Err(error) => tracing::debug!(
                            %error,
                            partition = part.partition,
                            "cannot look at the end of a broker partition"
                        ),
                    }
                    reader = Some(open);
                    continue;
                }
                Some(Ok(entries))
                    if entries.first().is_some_and(|first| first.offset < position) =>
                {
                    tracing::warn!(
                        partition = part.partition,
                        position,
                        "the broker's log counts from its beginning again; reading the partition \
                         from there"
                    );
                    part.lost.store(true, Ordering::Release);
                    return;
                }
                Some(Ok(entries)) => entries,
                Some(Err(error)) => {
                    let Some(error) = self.passing(error) else {
                        return;
                    };
                    tracing::warn!(%error, partition = part.partition, "reading a broker partition failed; retrying");
                    tokio::select! {
                        () = part.cancel.cancelled() => return,
                        () = self.clock.sleep(RETRY) => continue,
                    }
                }
            };
            reader = Some(open);
            let Some(last) = entries.last().map(|entry| entry.offset) else {
                continue;
            };
            position = last + 1;
            if !self.handed_out(&part, last + 1).await {
                return;
            }
            for entry in entries {
                // A partition being given up stops between two events; the
                // rest of the batch goes to the next owner. One whose lease
                // may have run out since the batch was read waits here.
                if part.cancel.is_cancelled() || !self.wait_live(&part, &deliveries).await {
                    return;
                }
                let attempt = if entry.offset < delivered_to {
                    if std::mem::take(&mut head) {
                        head_attempts.max(1)
                    } else {
                        1
                    }
                } else {
                    head = false;
                    0
                };
                if !self.deliver(&part, entry, attempt, &deliveries).await {
                    return;
                }
            }
        }
    }

    /// Records that events below `to` were handed out, before they are;
    /// `false` when the partition was lost.
    async fn handed_out(&self, part: &Arc<Part>, to: u64) -> bool {
        {
            let mut progress = part.progress();
            if progress.commit.delivered_to >= to {
                return true;
            }
            progress.commit.delivered_to = to;
            progress.changes += 1;
        }
        loop {
            if self.commit(part).await {
                return true;
            }
            if part.lost.load(Ordering::Acquire) || part.cancel.is_cancelled() {
                return false;
            }
            tokio::select! {
                () = part.cancel.cancelled() => return false,
                () = self.clock.sleep(RETRY) => {}
            }
        }
    }

    /// Hands one record to the pipeline, or marks it done when it is to be
    /// skipped; `false` once the pipeline stopped or the reader was
    /// cancelled while it waited for room in the pipeline (the record is
    /// then not handed out).
    async fn deliver(
        &self,
        part: &Arc<Part>,
        entry: LogEntry,
        attempt: u32,
        deliveries: &Deliveries,
    ) -> bool {
        let partition = part.partition;
        let offset = entry.offset;
        let skip = |handled| Ack {
            partition,
            fence: part.fence,
            offset,
            handled,
        };
        let finished = {
            let mut progress = part.progress();
            progress.queue.push_back((offset, false));
            progress.was_finished(offset)
        };
        let handed = |part: &Part| {
            let mut progress = part.progress();
            progress.handed_to = progress.handed_to.max(offset + 1);
        };
        if finished {
            handed(part);
            let _ = self.acks.send(skip(false));
            return true;
        }
        let mut envelope = match codec::decode(&entry.data, self.broker().keys.as_ref()) {
            Ok(envelope) => envelope,
            Err(error) => {
                // Written by a newer release: nothing is wrong with the
                // event, so it is kept where it can be read later.
                if matches!(error, codec::DecodeError::Version(_)) {
                    tracing::error!(partition, offset, %error, "quarantined a broker record");
                    while let Err(error) = self.quarantine(partition, &entry).await {
                        let Some(error) = self.passing(error) else {
                            return false;
                        };
                        tracing::warn!(%error, partition, "cannot quarantine a broker record; retrying");
                        tokio::select! {
                            () = part.cancel.cancelled() => return false,
                            () = self.clock.sleep(RETRY) => {}
                        }
                    }
                } else {
                    tracing::warn!(partition, offset, %error, "dropped a broker record");
                }
                self.config.stats.rejected.fetch_add(1, Ordering::Relaxed);
                handed(part);
                let _ = self.acks.send(skip(false));
                return true;
            }
        };
        envelope.partition = partition;
        envelope.attempt = attempt;
        prefer_header(&mut envelope, entry.traceparent.as_deref());
        let key = (envelope.shard, envelope.session_id.clone(), envelope.seq);
        let repeat = {
            let mut progress = part.progress();
            if progress.recent_set.contains(&key) {
                true
            } else if self.config.recent > 0 {
                progress.recent.push_back(key.clone());
                progress.recent_set.insert(key);
                while progress.recent.len() > self.config.recent {
                    if let Some(old) = progress.recent.pop_front() {
                        progress.recent_set.remove(&old);
                    }
                }
                false
            } else {
                false
            }
        };
        if repeat {
            self.config.stats.duplicates.fetch_add(1, Ordering::Relaxed);
            handed(part);
            let _ = self.acks.send(skip(false));
            return true;
        }
        // Wait for room before the token exists: a reader stopped while it
        // waits drops nothing that could acknowledge the record.
        let permit = loop {
            let permit = tokio::select! {
                biased;
                () = part.cancel.cancelled() => return false,
                permit = deliveries.reserve() => permit,
            };
            let Some(permit) = permit else {
                return false;
            };
            // The wait may have outlasted the lease: another member may
            // have the partition by now.
            if self.live(part) {
                break permit;
            }
            drop(permit);
            if !self.wait_live(part, deliveries).await {
                return false;
            }
        };
        if attempt > 0 {
            self.config
                .stats
                .redelivered
                .fetch_add(1, Ordering::Relaxed);
        }
        part.in_flight.fetch_add(1, Ordering::AcqRel);
        self.outstanding.fetch_add(1, Ordering::AcqRel);
        let counters = (Arc::clone(&part.in_flight), Arc::clone(&self.outstanding));
        let acks = self.acks.clone();
        let fence = part.fence;
        let token = SeqToken::external(envelope.session_epoch, envelope.seq, move || {
            let _ = acks.send(Ack {
                partition,
                fence,
                offset,
                handled: true,
            });
            counters.0.fetch_sub(1, Ordering::AcqRel);
            counters.1.fetch_sub(1, Ordering::AcqRel);
        })
        // The offset orders the guild's events for the cache: the
        // publisher's cache records the same positions.
        .ordered_at(offset, 0);
        self.config.stats.delivered.fetch_add(1, Ordering::Relaxed);
        permit.send(Delivery::new(envelope, token));
        handed(part);
        true
    }

    /// The acknowledging loop. After cancellation it goes on until every
    /// token was dropped, for at most [`ACK_GRACE`].
    async fn acknowledge(&self, mut received: mpsc::UnboundedReceiver<Ack>, cancel: &Cancellation) {
        let mut deadline: Option<Mono> = None;
        // Whether a write of progress never returned while the run stopped.
        let mut stuck = false;
        loop {
            if deadline.is_none() && cancel.is_cancelled() {
                deadline = Some(self.clock.mono().saturating_add(ACK_GRACE));
            }
            let first = match deadline {
                None => tokio::select! {
                    () = cancel.cancelled() => continue,
                    ack = received.recv() => ack,
                },
                Some(deadline) => {
                    if self.outstanding.load(Ordering::Acquire) == 0 {
                        // Every token was dropped; take what is queued.
                        received.try_recv().ok()
                    } else if self.clock.mono() >= deadline {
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
            while batch.len() < ACK_BATCH
                && let Ok(ack) = received.try_recv()
            {
                batch.push(ack);
            }
            let mut touched: BTreeMap<u32, Arc<Part>> = BTreeMap::new();
            for ack in batch {
                let Some(part) = self.held().get(&ack.partition).cloned() else {
                    // Given up or lost: the next owner delivers it again.
                    continue;
                };
                if part.fence != ack.fence {
                    continue;
                }
                part.progress().done(ack.offset);
                if ack.handled {
                    self.config
                        .stats
                        .acknowledged
                        .fetch_add(1, Ordering::Relaxed);
                }
                touched.insert(ack.partition, part);
            }
            for part in touched.values() {
                if stuck {
                    break;
                }
                // A failed write is retried by the assignment loop.
                tokio::select! {
                    biased;
                    _ = self.commit(part) => {}
                    // Giving the partitions up writes it once more.
                    () = self.overdue() => stuck = true,
                }
            }
        }
    }

    /// Stops the readers, commits, gives up every partition and leaves the
    /// group.
    ///
    /// The readers were told to stop with the run. One that did not is stuck
    /// in a call of the log or the store: it gets [`STORE_GRACE`] and is
    /// aborted then, after which it hands nothing out any more, so its
    /// partition can be given up like the others.
    async fn leave(self: &Arc<Self>) {
        let mut tasks =
            std::mem::take(&mut *self.readers.lock().unwrap_or_else(PoisonError::into_inner));
        // It keeps the commits below from writing while it is at work.
        tasks.extend(
            self.committing
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        );
        self.end(tasks, self.clock.mono().saturating_add(STORE_GRACE))
            .await;
        // The leases are over after their TTL anyway.
        let grace = self.config.lease_ttl.min(LEAVE_GRACE);
        let until = self.clock.mono().saturating_add(grace);
        let held: Vec<Arc<Part>> = self.held().values().cloned().collect();
        // Side by side: one that hangs does not use up the time of the others.
        let mut leaving = JoinSet::new();
        for part in held {
            while leaving.len() >= RENEWALS {
                let _ = leaving.join_next().await;
            }
            let run = Arc::clone(self);
            let _ = leaving.spawn(async move {
                let graceful = !part.lost.load(Ordering::Acquire);
                run.drop_part(&part, graceful.then_some(until)).await;
            });
        }
        while leaving.join_next().await.is_some() {}
        if let Err(error) = self.within(until, self.heartbeat(true)).await {
            tracing::warn!(%error, "cannot leave the broker's member list; it expires by itself");
        }
        tracing::info!(consumer = %self.name, "left the broker");
    }
}

/// Takes the trace context of `envelope` from the record's `traceparent`
/// header when it holds a valid one; the envelope keeps its own copy
/// otherwise (no header: an older publisher or a log without headers; or
/// a value that does not parse).
fn prefer_header(envelope: &mut EventEnvelope, header: Option<&str>) {
    if let Some(header) = header.filter(|value| TraceContext::from_traceparent(value).is_some()) {
        envelope.traceparent = Some(header.into());
    }
}

/// A number unique in the store, for a default consumer name.
async fn next_number(broker: &LogBroker) -> Result<u64, StoreError> {
    let key = broker.key("consumers");
    loop {
        let entry = broker.kv.get(&key).await?;
        let (number, expect) = match entry {
            Some(entry) => {
                let bytes: [u8; 8] = entry
                    .value
                    .try_into()
                    .map_err(|_| StoreError::corrupt("the broker's consumer counter is corrupt"))?;
                (
                    u64::from_be_bytes(bytes) + 1,
                    Expect::Version(entry.version),
                )
            }
            None => (1, Expect::Absent),
        };
        match broker
            .kv
            .put(&key, number.to_be_bytes().to_vec(), None, expect)
            .await
        {
            Ok(_) => return Ok(number),
            Err(error) if error.is_conflict() => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use rda_base::time::Wall;

    use super::*;

    #[test]
    fn a_long_list_of_finished_events_is_kept_as_ranges() {
        let mut progress = Progress::default();
        // Sequences of a log that all partitions share: every third is ours.
        let offsets: Vec<u64> = (0..3000).map(|n| n * 3).collect();
        progress.queue.extend(offsets.iter().map(|&at| (at, false)));
        // The first event takes long, and one in the middle too.
        for &offset in offsets.iter().filter(|&&at| at != 0 && at != 3000) {
            progress.done(offset);
        }
        progress.skip.insert(10_000);
        let commit = progress.record();
        assert_eq!(commit.next, 0);
        assert_eq!(commit.above, [10_000]);
        assert_eq!(commit.done, [(3, 2997), (3003, 8997)]);
        assert!(commit.encode().len() < 100);

        // The next holding reads from 0 and hands out what is left.
        let mut next = Progress {
            skip: commit.above.iter().copied().collect(),
            skip_ranges: commit.done.clone(),
            ..Progress::default()
        };
        let left: Vec<u64> = offsets
            .iter()
            .copied()
            .chain([10_000, 10_003])
            .filter(|&offset| !next.was_finished(offset))
            .collect();
        assert_eq!(left, [0, 3000, 10_003]);
        assert!(next.skip.is_empty() && next.skip_ranges.is_empty());
    }

    #[test]
    fn a_valid_header_replaces_the_envelopes_trace_context() {
        const INSIDE: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
        const HEADER: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-00";
        let envelope = |traceparent: Option<&str>| {
            let mut envelope =
                EventEnvelope::new(0, "s", 1, 1, 0, "X", Bytes::new(), Wall::UNIX_EPOCH);
            envelope.traceparent = traceparent.map(Into::into);
            envelope
        };
        let after = |inside: Option<&str>, header: Option<&str>| {
            let mut envelope = envelope(inside);
            prefer_header(&mut envelope, header);
            envelope.traceparent.map(String::from)
        };
        assert_eq!(after(Some(INSIDE), Some(HEADER)).as_deref(), Some(HEADER));
        assert_eq!(after(None, Some(HEADER)).as_deref(), Some(HEADER));
        assert_eq!(after(Some(INSIDE), None).as_deref(), Some(INSIDE));
        assert_eq!(
            after(Some(INSIDE), Some("garbage")).as_deref(),
            Some(INSIDE)
        );
        assert_eq!(after(None, Some("")), None);
    }
}
