//! Resharding a bot whose shards run in several processes.
//!
//! Not part of the public API: the other crates of RDA use it, and it may
//! change in any release.
//!
//! A bot that outgrows its shard count gets close code 4011 (sharding
//! required) on a shard. When its shards are split across processes, no
//! single process can start the new shards alone: the processes agree on a
//! new *shard generation* through the [`GenerationStore`] record in their
//! shared store, and this module holds the process side of that protocol:
//!
//! - [`next_total`] and [`preparation_lead`]: the shard count of the next
//!   generation and how long the processes get to bring it up.
//! - [`rescale`]: which shards of the new generation a process runs,
//!   derived from the range it runs now, so that the processes split the
//!   new generation among themselves without talking to each other.
//! - [`GenerationWatch`]: follows the record, so every process learns of a
//!   requested generation and of the cut-over, and gives up a preparation
//!   that missed its deadline; [`GenerationSteps`] turns what changed into
//!   the [`GenerationStep`]s a process acts on ([`steps`]).
//! - [`ReadyWatch`]: the frame filter of a process's new shards, which
//!   holds them until the cut-over and tells when each received `READY`,
//!   and [`report_ready`], which then reports them in the record.
//! - [`GENERATION_EPOCHS`]: keeps the session epochs of two generations
//!   apart.
//!
//! The hand-over itself (starting the new shards with their events
//! withheld from handlers until the cut-over, then closing the old ones
//! after a grace period) is up to the owner of the shards.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::time::Clock;
use rda_store::generation::{GenerationRecord, GenerationStore, NextGeneration};
use rda_store::identify::IDENTIFY_INTERVAL;
use tokio::sync::Notify;

use crate::shard::overlap::{FrameFilter, Overlap, OverlapGeneration};
use crate::shard::peek::peek;

/// How often a [`GenerationWatch`] reads the record: once a second.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// How long a process keeps the old generation's shards running after it
/// saw the cut-over: 5 seconds, several poll intervals, so the other
/// processes have seen the cut-over and started dispatching the new
/// generation's events before the old shards stop.
pub const DEFAULT_CUTOVER_GRACE: Duration = Duration::from_secs(5);

/// The shortest time the processes get to bring up a new generation.
const MIN_LEAD: Duration = Duration::from_secs(120);

/// Time for connecting and receiving `READY`, on top of the identify
/// pacing.
const CONNECT_ALLOWANCE: Duration = Duration::from_secs(60);

/// The shard count of the generation after one of `old` shards, when
/// Discord recommends `recommended`: the recommendation, at least one more
/// than `old`, rounded up to a multiple of `multiple` (the shard number
/// Discord assigned for large bot sharding, if any).
///
/// # Examples
///
/// ```
/// use rda_gateway::persist::generation::next_total;
///
/// assert_eq!(next_total(2, 4, None), 4);
/// assert_eq!(next_total(4, 4, None), 5, "the recommendation is not enough");
/// assert_eq!(next_total(16, 20, Some(16)), 32);
/// ```
pub fn next_total(old: u32, recommended: u32, multiple: Option<u32>) -> u32 {
    // discord: discord-api-docs developers/events/gateway.mdx, "Sharding for
    // Large Bots": the count must be a multiple of the assigned number,
    // otherwise Discord closes with 4010.
    let total = recommended.max(old.saturating_add(1));
    match multiple.filter(|&multiple| multiple > 1) {
        Some(multiple) => total.div_ceil(multiple).saturating_mul(multiple),
        None => total,
    }
}

/// How long the processes get to bring up a generation of `total` shards
/// with `max_concurrency` identify buckets: twice the time the identify
/// pacing needs to start them all, plus a minute for connecting, and at
/// least two minutes. A preparation that takes longer is given up (see
/// [`GenerationWatch`]).
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use rda_gateway::persist::generation::preparation_lead;
///
/// assert_eq!(preparation_lead(8, 16), Duration::from_secs(120));
/// // 64 rounds of five seconds, twice, plus a minute.
/// assert_eq!(preparation_lead(1024, 16), Duration::from_secs(700));
/// ```
pub fn preparation_lead(total: u32, max_concurrency: u16) -> Duration {
    // discord: discord-api-docs developers/events/gateway.mdx, "Max
    // Concurrency": one identify per bucket every five seconds.
    let rounds = total.div_ceil(u32::from(max_concurrency.max(1)));
    IDENTIFY_INTERVAL
        .saturating_mul(rounds.saturating_mul(2))
        .saturating_add(CONNECT_ALLOWANCE)
        .max(MIN_LEAD)
}

/// The shards `start..end` of a generation of `new_total` that a process
/// running shards `start..end` of `old_total` runs, or `None` when it runs
/// none of them.
///
/// Both bounds are scaled by `new_total / old_total` and rounded down to a
/// multiple of `align` (the bot's `max_concurrency`, so every process owns
/// whole identify buckets); a range that ends at `old_total` ends at
/// `new_total`. Scaling keeps the order of the bounds, so processes whose
/// ranges split `0..old_total` between them split `0..new_total` the same
/// way, each computing only its own part.
///
/// # Examples
///
/// ```
/// use rda_gateway::persist::generation::rescale;
///
/// // Two processes with 8 shards each move to 32 shards in all.
/// assert_eq!(rescale(0, 8, 16, 32, 4), Some((0, 16)));
/// assert_eq!(rescale(8, 16, 16, 32, 4), Some((16, 32)));
/// // Rounding to whole buckets can leave a small range nothing.
/// assert_eq!(rescale(1, 2, 4, 6, 4), None);
/// ```
pub fn rescale(
    start: u32,
    end: u32,
    old_total: u32,
    new_total: u32,
    align: u32,
) -> Option<(u32, u32)> {
    let align = align.max(1);
    let scale = |bound: u32| {
        if bound >= old_total {
            return new_total;
        }
        let scaled = u64::from(bound) * u64::from(new_total) / u64::from(old_total.max(1));
        let scaled = u32::try_from(scaled).unwrap_or(new_total);
        scaled - scaled % align
    };
    let (start, end) = (scale(start), scale(end));
    (start < end).then_some((start, end))
}

/// Follows a bot's [`GenerationRecord`] by reading it every
/// [poll interval](Self::interval).
///
/// [`changed`](Self::changed) returns the record whenever it is different
/// from the one it returned last, so a process learns of a requested
/// generation, of the ready reports and of the cut-over within one
/// interval. A preparation past its deadline is given up while watching
/// (any process may do that; the compare-and-set makes it happen once).
///
/// A read that fails (the store is unreachable) is logged and retried at
/// the next interval; the watch never ends by itself.
pub struct GenerationWatch {
    store: GenerationStore,
    clock: Arc<dyn Clock>,
    interval: Duration,
    initial_total: u32,
    last: Option<GenerationRecord>,
}

impl std::fmt::Debug for GenerationWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenerationWatch")
            .field("interval", &self.interval)
            .field("last", &self.last)
            .finish_non_exhaustive()
    }
}

impl GenerationWatch {
    /// Watches the record in `store`; a missing record reads as generation
    /// 0 with `initial_total` shards (the bot's configured count).
    pub fn new(store: GenerationStore, clock: Arc<dyn Clock>, initial_total: u32) -> Self {
        Self {
            store,
            clock,
            interval: DEFAULT_POLL_INTERVAL,
            initial_total,
            last: None,
        }
    }

    /// Reads the record every `interval` instead of every second (at least
    /// every millisecond).
    #[must_use]
    pub fn interval(mut self, interval: Duration) -> Self {
        self.interval = interval.max(Duration::from_millis(1));
        self
    }

    /// The record [`changed`](Self::changed) returned last, if any.
    pub fn last(&self) -> Option<&GenerationRecord> {
        self.last.as_ref()
    }

    /// Waits until the record differs from the one returned last and
    /// returns it; the first call returns the record at once.
    pub async fn changed(&mut self) -> GenerationRecord {
        let mut first = self.last.is_none();
        loop {
            if !first {
                self.clock.sleep(self.interval).await;
            }
            first = false;
            let record = match self.store.load(self.initial_total).await {
                Ok(record) => record,
                Err(error) => {
                    tracing::warn!(%error, "cannot read the shard generation record; trying again");
                    continue;
                }
            };
            let record = self.give_up_expired(record).await;
            if self.last.as_ref() != Some(&record) {
                self.last = Some(record.clone());
                return record;
            }
        }
    }

    /// Gives up the preparation in `record` if its deadline passed, and
    /// returns the record as it is then.
    async fn give_up_expired(&self, record: GenerationRecord) -> GenerationRecord {
        let Some(next) = &record.next else {
            return record;
        };
        match self.store.abort_expired(next.generation).await {
            Ok(change) => {
                if change.changed {
                    tracing::warn!(
                        generation = next.generation,
                        shards = next.total,
                        ready = next.ready_shards(),
                        "the new shard generation was not ready by its deadline; giving it up"
                    );
                }
                change.record
            }
            Err(error) => {
                tracing::warn!(%error, "cannot check the deadline of the new shard generation");
                record
            }
        }
    }
}

/// Session epochs reserved for each generation: the shards of generation
/// `g` count their session epochs up from `g * GENERATION_EPOCHS`
/// (`ShardOptions::epoch_base`).
///
/// An event's position in a shard's sessions, `(epoch, seq)`, then never
/// repeats across generations: shard 0 of the old and of the new
/// generation run different sessions, and a cache that orders events by
/// that position applies the new generation's events above every event of
/// the old one, unless an old shard started more than this many sessions.
pub const GENERATION_EPOCHS: u64 = 1 << 16;

/// What changed in the generation record, as a process acts on it; see
/// [`steps`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GenerationStep {
    /// Generation `generation` with `total` shards is being prepared:
    /// start this process's part of it, held.
    #[non_exhaustive]
    Prepare {
        /// The generation's number.
        generation: u64,
        /// Its shard count.
        total: u32,
    },
    /// Generation `generation` with `total` shards took over: release this
    /// process's part of it and retire the old generation after
    /// [`DEFAULT_CUTOVER_GRACE`].
    #[non_exhaustive]
    CutOver {
        /// The generation's number.
        generation: u64,
        /// Its shard count.
        total: u32,
    },
    /// The preparation of generation `generation` was given up: stop this
    /// process's part of it.
    #[non_exhaustive]
    Abandoned {
        /// The generation's number.
        generation: u64,
    },
}

/// The steps that lead from record `last` (the one a process acted on
/// last; `None` before the first) to record `now`, in order.
///
/// A process that missed a whole preparation sees the cut-over alone, and
/// one that also missed the cut-over sees the cut-over followed by the next
/// preparation. A preparation that was given up and asked for again has the
/// same number, and is seen as given up, then prepared: the ready reports
/// start again, and its shard count may be another one. Ready reports change
/// nothing a process acts on.
///
/// # Examples
///
/// ```
/// use rda_gateway::persist::generation::{GenerationStep, steps};
/// use rda_store::generation::GenerationRecord;
///
/// let stable = GenerationRecord::new(0, 4);
/// let done = GenerationRecord::new(1, 8);
/// assert!(matches!(
///     steps(Some(&stable), &done)[..],
///     [GenerationStep::CutOver { generation: 1, total: 8, .. }]
/// ));
/// assert!(steps(Some(&done), &done).is_empty());
/// ```
pub fn steps(last: Option<&GenerationRecord>, now: &GenerationRecord) -> Vec<GenerationStep> {
    let mut steps = Vec::new();
    let last_generation = last.map_or(now.generation, |last| last.generation);
    let last_next = last.and_then(|last| last.next.as_ref());
    // Whether `last` prepared the generation that is prepared now.
    let same = |last: &NextGeneration| {
        now.next.as_ref().is_some_and(|now| {
            (now.generation, now.total, now.requested_at)
                == (last.generation, last.total, last.requested_at)
        })
    };
    if now.generation > last_generation {
        steps.push(GenerationStep::CutOver {
            generation: now.generation,
            total: now.total,
        });
    } else if let Some(next) = last_next
        && !same(next)
    {
        steps.push(GenerationStep::Abandoned {
            generation: next.generation,
        });
    }
    if let Some(next) = &now.next
        && !last_next.is_some_and(same)
    {
        steps.push(GenerationStep::Prepare {
            generation: next.generation,
            total: next.total,
        });
    }
    steps
}

/// The frame filter of a new generation's shards: it follows which of them
/// are connected, holds the generation until it is
/// [released](Self::release), and then deduplicates through an
/// [`Overlap`].
///
/// While held, every dispatch passes but `INTERACTION_CREATE`: the owner
/// of the shards withholds the events from its handlers (or its broker)
/// while the cache still fills, and an interaction must be answered once,
/// by the generation serving its guild; two sessions covering a guild both
/// receive it. The overlap only sees the generation's frames once it is
/// released, so a withheld copy never suppresses the copy the serving
/// generation delivers.
///
/// A watch made with [`new`](Self::new) is never held: every frame goes to
/// the overlap at once (a generation that replaces the old one in one
/// process, with the overlap open from the start).
#[derive(Debug)]
pub struct ReadyWatch {
    overlap: OverlapGeneration,
    total: usize,
    /// The shards connected now: in with `READY` or `RESUMED`, out when the
    /// connection ends.
    connected: Mutex<HashSet<u32>>,
    notify: Notify,
    held: Option<AtomicBool>,
}

impl ReadyWatch {
    /// A watch for `shards` shards that passes their frames to `overlap`.
    pub fn new(overlap: Overlap, shards: u32) -> Self {
        Self::with_hold(overlap, shards, None)
    }

    /// A watch for `shards` shards, held until [`release`](Self::release).
    pub fn held(overlap: Overlap, shards: u32) -> Self {
        Self::with_hold(overlap, shards, Some(AtomicBool::new(true)))
    }

    fn with_hold(overlap: Overlap, shards: u32, held: Option<AtomicBool>) -> Self {
        Self {
            overlap: overlap.generation(),
            total: usize::try_from(shards).unwrap_or(usize::MAX),
            connected: Mutex::default(),
            notify: Notify::new(),
            held,
        }
    }

    /// Ends the hold: from now on the frames go to the overlap, and
    /// [`is_held`](Self::is_held) is false. Does nothing on a watch that
    /// was never held.
    pub fn release(&self) {
        if let Some(held) = &self.held {
            held.store(false, Ordering::Release);
        }
    }

    /// Whether the generation is still held: its events must not reach a
    /// handler or a broker.
    pub fn is_held(&self) -> bool {
        self.held
            .as_ref()
            .is_some_and(|held| held.load(Ordering::Acquire))
    }

    fn connected(&self) -> MutexGuard<'_, HashSet<u32>> {
        // The lock guards plain data and runs no other code.
        self.connected
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// How many of the shards are connected now.
    pub fn ready_shards(&self) -> usize {
        self.connected().len()
    }

    /// Whether `shard` is connected now: it received `READY` or `RESUMED`,
    /// and its connection has not ended since.
    pub fn is_connected(&self, shard: u32) -> bool {
        self.connected().contains(&shard)
    }

    /// Waits until every shard is connected at the same time. A shard that
    /// lost its connection meanwhile counts again once it is back.
    pub async fn all_ready(&self) {
        loop {
            let notified = self.notify.notified();
            if self.ready_shards() >= self.total {
                return;
            }
            notified.await;
        }
    }
}

impl FrameFilter for ReadyWatch {
    fn admit(&self, shard: u32, frame: &[u8]) -> bool {
        let name = peek(frame)
            .ok()
            .and_then(|envelope| envelope.event_name(frame));
        // discord: discord-api-docs developers/events/gateway.mdx: READY
        // is the first dispatch of a new session, RESUMED the last one of
        // a replay.
        if matches!(name, Some(b"READY" | b"RESUMED")) {
            let mut connected = self.connected();
            if connected.insert(shard) && connected.len() >= self.total {
                self.notify.notify_waiters();
            }
        }
        if self.is_held() {
            return name != Some(b"INTERACTION_CREATE".as_slice());
        }
        self.overlap.admit(shard, frame)
    }

    fn disconnected(&self, shard: u32) {
        self.connected().remove(&shard);
    }
}

/// A [`GenerationWatch`] turned into the [`steps`] a process acts on, one
/// at a time.
///
/// Start it at the record the process read before starting its shards
/// ([`start_at`](Self::start_at)): a generation being prepared then shows
/// up as the first [`GenerationStep::Prepare`].
#[derive(Debug)]
pub struct GenerationSteps {
    watch: GenerationWatch,
    last: Option<GenerationRecord>,
    pending: VecDeque<GenerationStep>,
}

impl GenerationSteps {
    /// The steps of the record `watch` follows.
    pub fn new(watch: GenerationWatch) -> Self {
        Self {
            watch,
            last: None,
            pending: VecDeque::new(),
        }
    }

    /// Counts the process as running the generation `record` serves (but
    /// not a generation it prepares), forgetting the steps not yet taken:
    /// the next step reports any preparation under way.
    pub fn start_at(&mut self, record: &GenerationRecord) {
        self.last = Some(GenerationRecord::new(record.generation, record.total));
        self.pending.clear();
    }

    /// The record as last seen, if any.
    pub fn last(&self) -> Option<&GenerationRecord> {
        self.last.as_ref()
    }

    /// Waits for the next step. Cancel-safe: a step is only taken out
    /// when it is returned.
    pub async fn next(&mut self) -> GenerationStep {
        loop {
            if let Some(step) = self.pending.pop_front() {
                return step;
            }
            let now = self.watch.changed().await;
            self.pending.extend(steps(self.last.as_ref(), &now));
            self.last = Some(now);
        }
    }
}

/// Waits until `watch` saw each shard of `start..end` (this process's part
/// of generation `generation` with `total` shards) receive `READY`, then reports them ready in
/// `store`, retrying every second while the store cannot be reached. The
/// report that completes the generation cuts it over.
pub async fn report_ready(
    store: &GenerationStore,
    (generation, total): (u64, u32),
    start: u32,
    end: u32,
    watch: &ReadyWatch,
    clock: &dyn Clock,
) {
    watch.all_ready().await;
    tracing::info!(
        generation,
        start,
        end,
        "this process's new shards are connected; reporting them ready"
    );
    loop {
        match store.mark_ready_of(generation, total, start, end).await {
            Ok(_) => return,
            Err(error) => {
                tracing::warn!(%error, generation, "cannot report the new shards ready; trying again");
                clock.sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rda_base::time::Wall;
    use rda_rt::test::TestClock;
    use rda_store::Memory;

    use super::*;

    #[test]
    fn rescaled_ranges_split_the_new_generation_without_gaps() {
        for (old, new, align) in [(16, 32, 4), (12, 40, 4), (6, 7, 1), (64, 96, 16), (3, 5, 1)] {
            let per = (old / 4).max(1);
            let mut next = 0;
            let mut start = 0;
            while start < old {
                let end = (start + per).min(old);
                if let Some((from, to)) = rescale(start, end, old, new, align) {
                    assert_eq!(from, next, "{start}..{end} of {old} -> {new}");
                    assert!(from.is_multiple_of(align));
                    next = to;
                }
                start = end;
            }
            assert_eq!(next, new, "{old} -> {new}");
        }
    }

    #[test]
    fn the_lead_follows_the_identify_pacing() {
        assert_eq!(preparation_lead(0, 0), MIN_LEAD);
        assert_eq!(preparation_lead(160, 1), Duration::from_secs(1660));
    }

    #[tokio::test(start_paused = true)]
    async fn the_watch_sees_requests_and_gives_up_late_preparations() {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let shared: Arc<dyn Clock> = Arc::new(clock.clone());
        let store = GenerationStore::new(Arc::new(Memory::new(Arc::clone(&shared))));
        let mut watch = GenerationWatch::new(store.clone(), shared, 4);
        assert_eq!(watch.changed().await, GenerationRecord::new(0, 4));
        let seen = watch.last().cloned().unwrap();
        store
            .request(&seen, 8, Duration::from_secs(10))
            .await
            .unwrap();
        let prepared = watch.changed().await;
        assert_eq!(prepared.next.as_ref().map(|next| next.total), Some(8));
        // The deadline passes without the generation getting ready.
        clock.advance(Duration::from_secs(10)).await;
        assert_eq!(watch.changed().await, GenerationRecord::new(0, 4));
        assert_eq!(store.load(4).await.unwrap(), GenerationRecord::new(0, 4));
    }

    const LEAD: Duration = Duration::from_secs(60);

    #[tokio::test(start_paused = true)]
    async fn steps_follow_the_record() {
        let clock = Arc::new(TestClock::new(Wall::from_unix_millis(1)));
        let store = GenerationStore::new(Arc::new(Memory::new(clock.clone())));
        let stable = store.load(4).await.unwrap();
        assert_eq!(steps(None, &stable), []);
        assert_eq!(steps(Some(&stable), &stable), []);
        let prepared = store.request(&stable, 8, LEAD).await.unwrap().record;
        let prepare = GenerationStep::Prepare {
            generation: 1,
            total: 8,
        };
        assert_eq!(steps(None, &prepared), [prepare]);
        assert_eq!(steps(Some(&stable), &prepared), [prepare]);
        let half = store.mark_ready(1, 0, 4).await.unwrap().record;
        assert_eq!(steps(Some(&prepared), &half), [], "a ready report");
        let abandoned = store.abort(1).await.unwrap().record;
        assert_eq!(
            steps(Some(&half), &abandoned),
            [GenerationStep::Abandoned { generation: 1 }]
        );
        clock.advance(Duration::from_millis(100)).await;
        let again = store.request(&abandoned, 8, LEAD).await.unwrap().record;
        assert_eq!(
            steps(Some(&half), &again),
            [GenerationStep::Abandoned { generation: 1 }, prepare],
            "given up and asked for again between two looks"
        );
        let done = store.mark_ready(1, 0, 8).await.unwrap().record;
        let cut_over = GenerationStep::CutOver {
            generation: 1,
            total: 8,
        };
        assert_eq!(steps(Some(&again), &done), [cut_over]);
        // A process that missed the preparation sees the cut-over alone;
        // one that missed the cut-over too sees the next preparation after it.
        assert_eq!(steps(Some(&stable), &done), [cut_over]);
        let next = store.request(&done, 16, LEAD).await.unwrap().record;
        assert_eq!(
            steps(Some(&stable), &next),
            [
                cut_over,
                GenerationStep::Prepare {
                    generation: 2,
                    total: 16
                }
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn steps_start_at_the_generation_a_process_serves() {
        let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(1)));
        let store = GenerationStore::new(Arc::new(Memory::new(Arc::clone(&clock))));
        let stable = store.load(4).await.unwrap();
        let prepared = store.request(&stable, 8, LEAD).await.unwrap().record;
        let mut steps = GenerationSteps::new(GenerationWatch::new(store, clock, 4));
        steps.start_at(&prepared);
        assert_eq!(
            steps.next().await,
            GenerationStep::Prepare {
                generation: 1,
                total: 8
            }
        );
        assert_eq!(steps.last(), Some(&prepared));
    }

    /// A dispatch frame named `name`.
    fn frame(name: &str) -> Vec<u8> {
        format!(r#"{{"op":0,"s":1,"t":"{name}","d":{{}}}}"#).into_bytes()
    }

    #[tokio::test(start_paused = true)]
    async fn a_watch_waits_for_all_shards_to_be_connected_at_once() {
        let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(1)));
        let watch = ReadyWatch::held(Overlap::new(clock, Duration::from_secs(30)), 2);
        watch.admit(0, &frame("READY"));
        watch.disconnected(0);
        watch.admit(1, &frame("READY"));
        assert!(!watch.is_connected(0) && watch.is_connected(1));
        let waited = tokio::time::timeout(Duration::from_secs(60), watch.all_ready()).await;
        assert!(waited.is_err(), "shard 0 is offline");
        watch.admit(0, &frame("RESUMED"));
        assert!(watch.is_connected(0));
        watch.all_ready().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_held_watch_counts_ready_shards_and_withholds_interactions() {
        let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(1)));
        let overlap = Overlap::new(clock, Duration::from_secs(30));
        overlap.open();
        let old = overlap.generation();
        let watch = ReadyWatch::held(overlap, 2);
        assert!(watch.is_held());
        assert!(watch.admit(0, &frame("READY")));
        assert!(watch.admit(0, &frame("READY")), "counted once");
        assert_eq!(watch.ready_shards(), 1);
        assert!(!watch.admit(1, &frame("INTERACTION_CREATE")));
        assert!(
            watch.admit(1, &frame("MESSAGE_CREATE")),
            "not deduplicated while held"
        );
        assert!(watch.admit(1, &frame("READY")));
        watch.all_ready().await;
        watch.release();
        assert!(!watch.is_held());
        assert!(watch.admit(1, &frame("MESSAGE_CREATE")));
        assert!(
            !old.admit(0, &frame("MESSAGE_CREATE")),
            "the overlap drops the second copy once released"
        );
    }
}
