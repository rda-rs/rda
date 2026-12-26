//! The keyed executor: runs event handlers in parallel across entities and in
//! order within one.
//!
//! Every gateway event has an ordering key ([`Key`]): its channel, its guild,
//! its member. Events with the same key run one after another, in the order
//! Discord sent them; events with different keys run in parallel. A handler
//! that takes long holds up only its own key, never the shard.
//!
//! The [`Executor`] implements [`Dispatch`], so a shard's processing task
//! hands it events directly. It never waits: an event is queued on its key's
//! lane, and the first event of an idle key starts a drain task for it. The
//! drain task takes a permit from the global concurrency limit only right
//! before running each handler, so a stuck key holds at most one permit.
//! When permits get scarce, one guild may take only a quarter of them, so a
//! raid in one guild does not hold up the events of the others.
//!
//! Handlers are isolated: a panic or a timeout loses only that event (it is
//! counted in [`ExecutorStats`]). A key whose queue goes over its byte cap
//! loses its oldest events, counted as abandoned, instead of growing without
//! bound or stopping the shard. The events a guild has waiting behind a
//! barrier have the same cap. And when a shard has used three quarters of
//! its memory for received events, the key with the most of it (at least
//! half its cap) loses its queue, so a few stuck keys cannot take the shard
//! offline for everyone. The log names such keys, at most once a minute.
//!
//! Guild-wide events (`GUILD_DELETE`, and the first `GUILD_CREATE` of a guild
//! this executor sees) are barriers: they run after the guild's earlier events
//! finished, and the guild's later events wait for them. A barrier waits at
//! most 10 seconds for earlier events, then runs anyway. The barrier covers
//! events keyed by guild, by member and by a guild channel; DM events and
//! the low-priority lane are not held.
//!
//! Frequent order-insensitive events (presences, typing) go to one
//! low-priority lane with a small cap: when it is full, its oldest events are
//! dropped and counted.

mod barrier;
mod lanes;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use rda_base::metrics::{self, MetricsSink};
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Mono};
use rda_gateway::dispatch::{Dispatch, Envelope, Overflow, Payload};
use rda_gateway::pipeline::budget::{BudgetScope, Charge};
use rda_model::gateway::{EventKind, Key};
use rda_model::id::GuildId;
use rda_rt::tokio::TaskTracker;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tracing::Instrument as _;

use self::barrier::{Gates, Pass, Released};
use self::lanes::{Lanes, Weigh};

/// The default limit of handlers running at once, across all keys.
pub const DEFAULT_MAX_CONCURRENT_HANDLERS: NonZeroUsize = NonZeroUsize::new(256).unwrap();

/// The default time a handler may run before it is cancelled.
pub const DEFAULT_HANDLER_TIMEOUT: Duration = Duration::from_secs(60);

/// How long a handler may hold its key before it counts as slow (see
/// [`ExecutorStats::slow_handlers`]). Work that takes longer should move
/// off the key, into a task of its own, so the key's later events can run.
pub(crate) const SLOW_HANDLER: Duration = Duration::from_secs(3);

/// The default byte cap of one key's queue: 8 MiB, an eighth of the default
/// per-shard byte cap of the gateway.
pub(crate) const DEFAULT_KEY_CAP: usize = 8 * 1024 * 1024;

/// The default byte cap of the low-priority lane (presences, typing): 1 MiB.
pub(crate) const DEFAULT_LOW_PRIORITY_CAP: usize = 1024 * 1024;

/// How many events a drain task runs before it yields, so one hot key does
/// not monopolize a worker thread.
const EVENTS_PER_TURN: usize = 32;

/// How long the lanes are not searched again for a key to blame after a
/// search under memory pressure found none.
const SEARCH_PAUSE: Duration = Duration::from_millis(100);

/// The shortest time between two warnings about abandoned events.
const ABANDON_WARNING_EVERY: Duration = Duration::from_secs(60);

/// Runs the handler for one event.
///
/// The executor calls it once per event, with the event's
/// [`Envelope`]; the returned future runs as the event's handler. Dropping
/// the envelope (when the future finishes) completes the event's sequence
/// number, so keep it until the work for the event is done.
pub(crate) trait EventHandler: Send + Sync + 'static {
    /// The work for `envelope`.
    fn handle(&self, envelope: Envelope) -> BoxFuture<'static, ()>;
}

impl<F, Fut> EventHandler for F
where
    F: Fn(Envelope) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    fn handle(&self, envelope: Envelope) -> BoxFuture<'static, ()> {
        Box::pin(self(envelope))
    }
}

/// Settings of an [`Executor`].
#[derive(Clone, Debug)]
pub(crate) struct ExecutorConfig {
    /// The most handlers running at once, across all keys. Default 256.
    pub(crate) max_concurrent_handlers: NonZeroUsize,
    /// How long a handler may run before it is cancelled. Default 60 s.
    pub(crate) handler_timeout: Duration,
    /// The most bytes one key may have waiting; beyond it the key's oldest
    /// events are abandoned. Default 8 MiB.
    pub(crate) key_cap: usize,
    /// The most bytes the low-priority lane (presences, typing) may have
    /// waiting; beyond it its oldest events are dropped. Default 1 MiB.
    pub(crate) low_priority_cap: usize,
    /// Where the executor reports `rda_executor_key_queue_depth` (on
    /// every queued event, how many events its key then has waiting) and
    /// `rda_executor_key_stuck_total` (each handler that holds its key
    /// longer than [`SLOW_HANDLER`]), `rda_events_abandoned_total` and
    /// `rda_events_dropped_total` with the reason `low_priority` (events
    /// removed from a full queue), and `rda_task_restarts_total` with the
    /// task `event_lane` (a key's task that panicked outside a handler's
    /// future and was started again). Default `None`: nothing is reported,
    /// and [`Executor::stats`] still counts. The bot client sets its own
    /// registry.
    pub(crate) metrics: Option<Arc<dyn MetricsSink>>,
}

impl Default for ExecutorConfig {
    fn default() -> Self {
        Self {
            max_concurrent_handlers: DEFAULT_MAX_CONCURRENT_HANDLERS,
            handler_timeout: DEFAULT_HANDLER_TIMEOUT,
            key_cap: DEFAULT_KEY_CAP,
            low_priority_cap: DEFAULT_LOW_PRIORITY_CAP,
            metrics: None,
        }
    }
}

/// Counters of an [`Executor`], from [`Executor::stats`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExecutorStats {
    /// Keys with queued or running events.
    pub(crate) active_keys: usize,
    /// Events waiting across all keys.
    pub(crate) queued: usize,
    /// Events dropped because their key's queue was over its cap or the
    /// backpressure ladder abandoned the key.
    pub(crate) abandoned: u64,
    /// Low-priority events (presences, typing) dropped because their lane
    /// was full.
    pub(crate) dropped_low_priority: u64,
    /// Barriers that ran before the guild's earlier events finished, because
    /// one of those was stuck for 10 seconds.
    pub(crate) barrier_timeouts: u64,
    /// Handlers that panicked.
    pub(crate) panics: u64,
    /// Handlers cancelled after the handler timeout.
    pub(crate) timeouts: u64,
    /// Handlers that held their key longer than [`SLOW_HANDLER`], so the
    /// key's later events waited. Each handler counts at most once. A rising
    /// count means a handler should move its slow work into a task of its
    /// own.
    pub(crate) slow_handlers: u64,
    /// Events that were still waiting when the executor stopped, so no
    /// handler ran for them. They are not marked as handled: a session
    /// that is resumed gets them again.
    pub(crate) left_at_shutdown: u64,
}

/// A queued event, with its admission through its guild's barrier gate.
/// Dropping it (run, abandoned or discarded at shutdown) reports the event
/// finished to the gate.
struct Job {
    envelope: Option<Envelope>,
    gate: Option<(GuildId, Pass)>,
    inner: Weak<Inner>,
}

impl Weigh for Envelope {
    fn weight(&self) -> usize {
        self.charge
            .as_ref()
            .map_or(0, |charge| charge.kib() as usize * 1024)
    }
}

impl Weigh for Job {
    fn weight(&self) -> usize {
        self.envelope.as_ref().map_or(0, Weigh::weight)
    }
}

/// Lets something happen only once in a while, by the clock.
#[derive(Default)]
struct Pause {
    /// The monotonic time in nanoseconds until which it lasts.
    until: AtomicU64,
}

impl Pause {
    fn is_over(&self, now: Mono) -> bool {
        now.as_nanos() >= self.until.load(Ordering::Relaxed)
    }

    fn start(&self, now: Mono, length: Duration) {
        let until = now.saturating_add(length).as_nanos();
        self.until.store(until, Ordering::Relaxed);
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let inner = self.inner.upgrade();
        // An event that never ran because the executor is shutting down
        // stays unfinished, so a session resumed after a restart replays
        // it. Otherwise (abandoned on overload, or done) it completes.
        let shutting_down = inner
            .as_ref()
            .is_none_or(|inner| inner.tracker.cancellation().is_cancelled());
        match self.envelope.take() {
            Some(envelope) if shutting_down => {
                if let Some(inner) = &inner {
                    inner.left_at_shutdown.fetch_add(1, Ordering::Relaxed);
                }
                envelope.leave_unfinished();
            }
            // Complete the event (sequence number, budget) before what it
            // releases runs.
            envelope => drop(envelope),
        }
        if let (Some((guild, pass)), Some(inner)) = (self.gate.take(), inner) {
            let released = inner.gates.finish(&guild, pass, inner.clock.mono());
            release(&inner, guild, released);
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // The executor is gone, so this is a shutdown: events still held
        // back by a barrier never ran.
        for envelope in self.gates.take_all() {
            *self.left_at_shutdown.get_mut() += 1;
            envelope.leave_unfinished();
        }
        let left = *self.left_at_shutdown.get_mut();
        if left > 0 {
            tracing::info!(
                events = left,
                "events that still waited for their turn were left out by the shutdown; \
                 no handler ran for them"
            );
        }
    }
}

/// The places among the running handlers, shared fairly between guilds.
///
/// While more than half of the places are free nothing is counted. From
/// then on an event of a guild first needs one of the guild's own places, a
/// quarter of all: one guild with thousands of slow handlers (a raid) then
/// leaves places for the others.
struct Places {
    all: Arc<Semaphore>,
    /// From this many free places on, guilds are not counted.
    plenty: usize,
    /// How many places one guild gets when they are scarce.
    share: usize,
    /// The guilds with counted handlers, running or waiting. An entry is
    /// removed when its last handler ends.
    guilds: Mutex<HashMap<GuildId, Arc<Semaphore>>>,
}

/// A place taken by a running handler.
struct Place<'a> {
    _all: OwnedSemaphorePermit,
    _guild: Option<GuildPlace<'a>>,
}

/// One of the places of a guild; dropping it frees the place.
struct GuildPlace<'a> {
    places: &'a Places,
    guild: GuildId,
    /// Both are `Some` until the drop.
    semaphore: Option<Arc<Semaphore>>,
    permit: Option<OwnedSemaphorePermit>,
}

impl Places {
    fn new(limit: usize) -> Self {
        Self {
            all: Arc::new(Semaphore::new(limit)),
            plenty: limit / 2 + 1,
            share: (limit / 4).max(1),
            guilds: Mutex::default(),
        }
    }

    /// Waits for a place; `None` when the executor's places are closed.
    async fn take(&self, guild: Option<GuildId>) -> Option<Place<'_>> {
        let guild = match guild {
            Some(guild) if self.all.available_permits() < self.plenty => {
                Some(self.take_of_guild(guild).await?)
            }
            _ => None,
        };
        let all = Arc::clone(&self.all).acquire_owned().await.ok()?;
        Some(Place {
            _all: all,
            _guild: guild,
        })
    }

    async fn take_of_guild(&self, guild: GuildId) -> Option<GuildPlace<'_>> {
        let semaphore = Arc::clone(
            lock(&self.guilds)
                .entry(guild)
                .or_insert_with(|| Arc::new(Semaphore::new(self.share))),
        );
        // Made before the wait, so that a wait that is given up leaves no
        // entry behind.
        let mut place = GuildPlace {
            places: self,
            guild,
            semaphore: Some(Arc::clone(&semaphore)),
            permit: None,
        };
        place.permit = Some(semaphore.acquire_owned().await.ok()?);
        Some(place)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Drop for GuildPlace<'_> {
    fn drop(&mut self) {
        let mut guilds = lock(&self.places.guilds);
        drop(self.permit.take());
        drop(self.semaphore.take());
        // The map holds the last one: nobody of this guild runs or waits.
        if guilds
            .get(&self.guild)
            .is_some_and(|semaphore| Arc::strong_count(semaphore) == 1)
        {
            guilds.remove(&self.guild);
        }
    }
}

struct Inner {
    lanes: Lanes<Key, Job>,
    gates: Gates<GuildId, Envelope>,
    /// Guilds whose `GUILD_CREATE` was seen, so a later one is not a barrier.
    seen: Mutex<HashSet<GuildId>>,
    key_cap: usize,
    low_priority_cap: usize,
    places: Places,
    handler: Arc<dyn EventHandler>,
    clock: Arc<dyn Clock>,
    tracker: TaskTracker,
    timeout: Duration,
    abandoned: AtomicU64,
    /// Between two warnings about abandoned events.
    warned: Pause,
    /// After a search for a key to blame that found none.
    searched: Pause,
    dropped_low_priority: AtomicU64,
    barrier_timeouts: AtomicU64,
    panics: AtomicU64,
    timeouts: AtomicU64,
    slow_handlers: AtomicU64,
    left_at_shutdown: AtomicU64,
    metrics: Option<Arc<dyn MetricsSink>>,
}

/// The keyed executor. See the [module docs](self).
///
/// Cloning gives another handle to the same executor.
#[derive(Clone)]
pub(crate) struct Executor {
    inner: Arc<Inner>,
}

impl Executor {
    /// An executor that runs `handler` for every event, with drain tasks
    /// tracked by `tracker`. When the tracker is cancelled, drain tasks stop
    /// and the events still queued are dropped.
    pub(crate) fn new(
        handler: impl EventHandler,
        clock: Arc<dyn Clock>,
        tracker: TaskTracker,
        config: ExecutorConfig,
    ) -> Self {
        let shards = std::thread::available_parallelism().map_or(4, |cores| cores.get() * 4);
        Self {
            inner: Arc::new(Inner {
                lanes: Lanes::new(shards),
                gates: Gates::new(),
                seen: Mutex::default(),
                key_cap: config.key_cap,
                low_priority_cap: config.low_priority_cap,
                places: Places::new(config.max_concurrent_handlers.get()),
                handler: Arc::new(handler),
                clock,
                tracker,
                timeout: config.handler_timeout,
                abandoned: AtomicU64::new(0),
                warned: Pause::default(),
                searched: Pause::default(),
                dropped_low_priority: AtomicU64::new(0),
                barrier_timeouts: AtomicU64::new(0),
                panics: AtomicU64::new(0),
                timeouts: AtomicU64::new(0),
                slow_handlers: AtomicU64::new(0),
                left_at_shutdown: AtomicU64::new(0),
                metrics: config.metrics,
            }),
        }
    }

    /// The executor's counters.
    pub(crate) fn stats(&self) -> ExecutorStats {
        let inner = &self.inner;
        ExecutorStats {
            active_keys: inner.lanes.active_keys(),
            queued: inner.lanes.queued(),
            abandoned: inner.abandoned.load(Ordering::Relaxed),
            dropped_low_priority: inner.dropped_low_priority.load(Ordering::Relaxed),
            barrier_timeouts: inner.barrier_timeouts.load(Ordering::Relaxed),
            panics: inner.panics.load(Ordering::Relaxed),
            timeouts: inner.timeouts.load(Ordering::Relaxed),
            slow_handlers: inner.slow_handlers.load(Ordering::Relaxed),
            left_at_shutdown: inner.left_at_shutdown.load(Ordering::Relaxed),
        }
    }
}

impl std::fmt::Debug for Executor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Executor")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl Dispatch for Executor {
    fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
        let inner = &self.inner;
        relieve(inner, &envelope);
        match route(inner, &envelope) {
            Route::Gated { guild, barrier } => {
                let mut released =
                    inner
                        .gates
                        .admit(guild, envelope, barrier, inner.clock.mono(), inner.key_cap);
                let abandoned = std::mem::take(&mut released.abandoned);
                if !abandoned.is_empty() {
                    note_abandoned(inner, Key::Guild(guild), abandoned.len(), "key_cap");
                }
                release(inner, guild, released);
            }
            Route::Key(key) => enqueue(inner, key, envelope, None),
        }
        Ok(())
    }

    fn abandon_heaviest_key(&self) -> usize {
        let abandoned = self.inner.lanes.abandon_heaviest().len();
        self.inner
            .abandoned
            .fetch_add(abandoned as u64, Ordering::Relaxed);
        if let (Some(sink), 1..) = (&self.inner.metrics, abandoned) {
            sink.add(
                metrics::EVENTS_ABANDONED_TOTAL,
                &["pre_close"],
                abandoned as u64,
            );
        }
        abandoned
    }
}

/// When the memory for received events runs out, abandons the queue that
/// holds the most of it, if one key holds a large part: its handler is
/// stuck or too slow, and a full budget would close the shard's connection
/// for every guild. Many small queues are nobody's fault; then the shard
/// pauses as usual.
fn relieve(inner: &Inner, envelope: &Envelope) {
    let Some(scope) = envelope.charge.as_ref().and_then(Charge::pressure) else {
        return;
    };
    let now = inner.clock.mono();
    if !inner.searched.is_over(now) {
        return;
    }
    // Another shard's events do not count toward this shard's cap.
    let counts = |job: &Job| {
        scope != BudgetScope::Shard
            || job
                .envelope
                .as_ref()
                .is_some_and(|waiting| waiting.shard == envelope.shard)
    };
    match inner.lanes.abandon_heaviest_from(inner.key_cap / 2, counts) {
        Some((key, events)) => note_abandoned(inner, key, events.len(), "budget"),
        None => inner.searched.start(now, SEARCH_PAUSE),
    }
}

/// Counts `events` events of `key` abandoned for `reason` (the label of
/// the metric) and warns about them, at most once a minute.
fn note_abandoned(inner: &Inner, key: Key, events: usize, reason: &'static str) {
    let before = inner.abandoned.fetch_add(events as u64, Ordering::Relaxed);
    if let Some(sink) = &inner.metrics {
        sink.add(metrics::EVENTS_ABANDONED_TOTAL, &[reason], events as u64);
    }
    let now = inner.clock.mono();
    if inner.warned.is_over(now) {
        inner.warned.start(now, ABANDON_WARNING_EVERY);
        tracing::warn!(
            ?key,
            events,
            abandoned_so_far = before + events as u64,
            "events were dropped without running their handlers, because too many of the same \
             channel, server or member were waiting: a handler is stuck or too slow (move long \
             work into a task of its own)"
        );
    }
}

enum Route {
    /// Through the barrier gate of `guild`.
    Gated { guild: GuildId, barrier: bool },
    /// Straight onto a lane.
    Key(Key),
}

/// Where an envelope goes. Events RDA could not parse, and session
/// lifecycle notices, run on the shard's lane.
fn route(inner: &Inner, envelope: &Envelope) -> Route {
    // A cache event about a guild channel runs on that channel's lane,
    // behind the guild's barriers, like the update it replaces.
    #[cfg(feature = "cache")]
    if let Payload::Cache(event) = &envelope.payload {
        return Route::Gated {
            guild: event.guild_id(),
            barrier: false,
        };
    }
    let Payload::Event(event) = &envelope.payload else {
        return Route::Key(Key::Shard);
    };
    let seen = || inner.seen.lock().unwrap_or_else(PoisonError::into_inner);
    match event.key() {
        Key::Barrier(guild) => {
            seen().remove(&guild);
            Route::Gated {
                guild,
                barrier: true,
            }
        }
        Key::Guild(guild) => Route::Gated {
            guild,
            // The first GUILD_CREATE of a guild brings its whole state and
            // is a barrier; later ones (back from an outage) are not.
            barrier: event.kind() == EventKind::GuildCreate && seen().insert(guild),
        },
        Key::GuildUser(guild, _) => Route::Gated {
            guild,
            barrier: false,
        },
        // A guild channel's events wait for the guild's barriers too; DM
        // channels have no guild and run straight away.
        key @ Key::Channel(_) => match event.guild_id() {
            Some(guild) => Route::Gated {
                guild,
                barrier: false,
            },
            None => Route::Key(key),
        },
        key => Route::Key(key),
    }
}

/// Runs what a gate released, and arms the timeout of a waiting barrier.
fn release(inner: &Arc<Inner>, guild: GuildId, released: Released<Envelope>) {
    for (envelope, pass) in released.run {
        // A barrier gets its own lane: a detached stuck event may still
        // occupy the guild's.
        let key = if pass.is_barrier() {
            Key::Barrier(guild)
        } else {
            gated_key(&envelope, guild)
        };
        enqueue(inner, key, envelope, Some((guild, pass)));
    }
    if let Some((generation, deadline)) = released.waiting {
        let weak = Arc::downgrade(inner);
        let clock = Arc::clone(&inner.clock);
        let cancel = inner.tracker.cancellation().clone();
        drop(inner.tracker.spawn(async move {
            if cancel
                .run_until_cancelled(clock.sleep_until(deadline))
                .await
                .is_none()
            {
                return;
            }
            if let Some(inner) = weak.upgrade() {
                let released = inner.gates.expire(&guild, generation);
                if !released.run.is_empty() {
                    inner.barrier_timeouts.fetch_add(1, Ordering::Relaxed);
                }
                release(&inner, guild, released);
            }
        }));
    }
}

/// The lane of an admitted ordinary guild event.
fn gated_key(envelope: &Envelope, guild: GuildId) -> Key {
    match &envelope.payload {
        Payload::Event(event) => match event.key() {
            Key::Barrier(_) => Key::Guild(guild),
            key => key,
        },
        #[cfg(feature = "cache")]
        Payload::Cache(event) => Key::Channel(event.channel_id()),
        _ => Key::Guild(guild),
    }
}

/// Queues an event on `key`'s lane, starting its drain task if needed.
fn enqueue(inner: &Arc<Inner>, key: Key, envelope: Envelope, gate: Option<(GuildId, Pass)>) {
    let job = Job {
        envelope: Some(envelope),
        gate,
        inner: Arc::downgrade(inner),
    };
    let cap = if key == Key::LowPriority {
        inner.low_priority_cap
    } else {
        inner.key_cap
    };
    let enqueued = inner.lanes.enqueue(key, job, cap);
    if let Some(sink) = &inner.metrics {
        #[allow(clippy::cast_precision_loss)]
        sink.observe(
            metrics::EXECUTOR_KEY_QUEUE_DEPTH,
            &[],
            enqueued.depth as f64,
        );
    }
    if !enqueued.abandoned.is_empty() {
        let count = enqueued.abandoned.len();
        if key == Key::LowPriority {
            inner
                .dropped_low_priority
                .fetch_add(count as u64, Ordering::Relaxed);
            if let Some(sink) = &inner.metrics {
                sink.add(
                    metrics::EVENTS_DROPPED_TOTAL,
                    &["low_priority"],
                    count as u64,
                );
            }
        } else {
            note_abandoned(inner, key, count, "key_cap");
        }
        // Dropping them completes their sequence numbers and gates.
        drop(enqueued.abandoned);
    }
    if enqueued.start {
        start_drain(inner, key, false);
    }
}

/// Starts the drain task of `key`; `again` when it replaces one that
/// panicked.
fn start_drain(inner: &Arc<Inner>, key: Key, again: bool) {
    let guard = DrainGuard {
        inner: Arc::clone(inner),
        key,
        finished: false,
        polling: false,
    };
    let inner = Arc::clone(inner);
    drop(inner.clone().tracker.spawn(async move {
        // Counted here and not where the old task ends: that one is still
        // unwinding. A sink that panics must not end this task as well, or
        // the lane would restart without end.
        if let (true, Some(sink)) = (again, &inner.metrics) {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                sink.increment(metrics::TASK_RESTARTS_TOTAL, &["event_lane"]);
            }));
        }
        drop(inner);
        drain(guard).await;
    }));
}

/// The drain task of one key. Notes in `guard` whether it is being polled,
/// so that the guard can tell its own panic from one elsewhere.
async fn drain(mut guard: DrainGuard) {
    let mut events = std::pin::pin!(run_lane(Arc::clone(&guard.inner), guard.key));
    guard.finished = std::future::poll_fn(|cx| {
        guard.polling = true;
        let polled = events.as_mut().poll(cx);
        guard.polling = false;
        polled
    })
    .await;
}

/// Runs the events of one key until its lane retires (`true`) or the
/// executor stops.
async fn run_lane(inner: Arc<Inner>, key: Key) -> bool {
    let cancel = inner.tracker.cancellation().clone();
    loop {
        for _ in 0..EVENTS_PER_TURN {
            let Some(job) = inner.lanes.pop_or_retire(&key) else {
                return true;
            };
            // The place is taken right before running, never while queued.
            let guild = job.gate.as_ref().map(|(guild, _)| *guild);
            let place = tokio::select! {
                biased;
                () = cancel.cancelled() => return false,
                place = inner.places.take(guild) => place,
            };
            let Some(_place) = place else {
                return false;
            };
            run(&inner, job).await;
        }
        tokio::task::yield_now().await;
    }
}

/// The event's name for logs and spans: Discord's name (`MESSAGE_CREATE`)
/// for dispatches, known or not.
fn event_name(payload: &Payload) -> Cow<'static, str> {
    let name = match payload {
        Payload::Event(event) => event.kind().name(),
        Payload::Unknown(raw) => return Cow::Owned(raw.t.clone()),
        Payload::ParseError(error) => error.kind.name(),
        Payload::Lifecycle(_) => "lifecycle",
        #[cfg(feature = "cache")]
        Payload::Cache(_) => "cache",
        _ => "other",
    };
    Cow::Borrowed(name)
}

/// Runs the handler for one event, isolated from panics and bounded by the
/// handler timeout. A handler still running after [`SLOW_HANDLER`] is
/// counted as slow once and keeps running.
async fn run(inner: &Inner, mut job: Job) {
    let Some(envelope) = job.envelope.take() else {
        return;
    };
    let name = event_name(&envelope.payload);
    let span = tracing::debug_span!(
        "event.dispatch",
        event = &*name,
        shard = envelope.shard,
        trace_id = tracing::field::Empty,
    );
    // The event continues the trace its source carried, if any.
    let trace = crate::traces::begin(&span, envelope.trace);
    let mut handler = crate::unwind::CatchUnwind(Box::pin(
        trace.scope(inner.handler.handle(envelope)).instrument(span),
    ));
    let start = inner.clock.mono();
    let deadline = start.saturating_add(inner.timeout);
    let slow = start.saturating_add(SLOW_HANDLER);
    let mut counted_slow = false;
    loop {
        // The timers are made when they are first polled: a handler that ends
        // at once needs none.
        tokio::select! {
            biased;
            result = &mut handler => {
                if result.is_err() {
                    inner.panics.fetch_add(1, Ordering::Relaxed);
                    tracing::warn!(event = &*name, "the handling of an event panicked");
                }
                return;
            }
            () = async { inner.clock.sleep_until(deadline).await } => {
                inner.timeouts.fetch_add(1, Ordering::Relaxed);
                tracing::warn!(
                    event = &*name,
                    limit = ?inner.timeout,
                    "the handling of an event took too long and was given up"
                );
                return;
            }
            () = async { inner.clock.sleep_until(slow).await }, if !counted_slow && slow < deadline => {
                counted_slow = true;
                inner.slow_handlers.fetch_add(1, Ordering::Relaxed);
                tracing::debug!(
                    event = &*name,
                    "slow event handler: the next events of its channel, server or \
                     member wait for it"
                );
                if let Some(sink) = &inner.metrics {
                    sink.increment(metrics::EXECUTOR_KEY_STUCK_TOTAL, &[]);
                }
            }
        }
    }
}

/// Keeps a key from being left with a lane but no drain task. If the drain
/// task panics outside a handler, the guard starts a new one. If the task is
/// dropped instead (shutdown, or the runtime going away), it empties the lane:
/// restarting there could spawn into a runtime that drops every new task,
/// whose guard would start the next one, without end. The thread may be
/// panicking then too, when it is a panic elsewhere that ends the runtime,
/// so only a panic while the task itself is polled counts.
struct DrainGuard {
    inner: Arc<Inner>,
    key: Key,
    finished: bool,
    /// Whether the task is being polled.
    polling: bool,
}

impl Drop for DrainGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let own_panic = self.polling && std::thread::panicking();
        if own_panic && !self.inner.tracker.cancellation().is_cancelled() {
            start_drain(&self.inner, self.key, true);
        } else {
            while self.inner.lanes.pop_or_retire(&self.key).is_some() {}
        }
    }
}

#[cfg(test)]
mod tests;
