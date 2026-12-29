//! [`Worker`]: claims due jobs from the store and runs them.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rda_base::error::RetryClass;
use rda_base::metrics::{self, MetricsSink};
use rda_base::rt::BoxFuture;
use rda_base::time::{Boot, Clock, Mono, Wall};
use rda_http::client::Http;
use rda_rt::tokio::Cancellation;
use rda_store::queue::{ClaimedJob, QueueListener, Retry};
use rda_store::{QueueStore, StoreError};
use tokio::task::{AbortHandle, JoinError, JoinSet};
use tracing::Instrument as _;

use super::catch_up::{Change, Governor};
use super::fair::{Ready, Waiting};
use super::runs::RunMark;
use super::settle::{self, Finished, Outcome, RECORD_RETRY, Start, Write};
use super::{
    CatchUp, DEFAULT_QUEUE, JobCtx, JobId, JobOptions, Jobs, cap, queues, random, span, store_time,
};
use crate::interaction::background::OwnTracker;
use crate::interaction::ctx::States;
use crate::unwind::CatchPanic;

/// The shortest wait between two claims when the store reports a due job
/// it did not hand out, so a disagreement cannot spin the worker.
const MIN_WAIT: Duration = Duration::from_millis(250);

/// How often the worker purges expired key-value entries from the store
/// ([`Store::purge_expired`](crate::store::Store::purge_expired)).
pub(crate) const PURGE_INTERVAL: Duration = Duration::from_secs(3600);

/// The share of the [visibility](Worker::visibility), in fifths, after
/// which a running job whose claim could not be renewed is stopped: at 3/5
/// of it, with renewals every third, the second failed renewal in a row
/// stops the job, well before the claim lapses and another worker may
/// claim it.
const FENCE_FIFTHS: u32 = 3;

/// The least time a worker without jobs gives its store calls.
const IDLE_LIMIT: Duration = Duration::from_secs(5);

/// How long the worker tries to record the result of a run before it lets
/// the job run again.
const RECORD_FOR: Duration = Duration::from_secs(10 * 60);

/// How long dead jobs are kept by default ([`Worker::dead_retention`]).
const DEAD_RETENTION: Duration = Duration::from_secs(30 * 24 * 3600);

/// Runs the jobs of a [`Jobs`]: claims due jobs from the store, up to a
/// concurrency limit, runs each in its own task, and records the result.
///
/// The client starts one when it has [`Jobs`]
/// ([`ClientBuilder::jobs`](crate::client::ClientBuilder::jobs)); start
/// one yourself with [`run`](Self::run) to process jobs elsewhere (a
/// separate worker process, or a test).
///
/// # Timing
///
/// The worker sleeps until the store's next due job
/// ([`QueueStore::next_due`]) or until a job is enqueued through the same
/// [`Jobs`], whichever is first, and at most a
/// [`poll interval`](Self::poll_interval) (30 seconds by default). Jobs
/// enqueued by other processes wake it at once when the store signals
/// them ([`QueueStore::listen`]); otherwise the poll interval bounds how
/// late it sees them. When the
/// clock reports a jump of the wall clock (a system suspend, an NTP
/// step), it renews its claims and looks at the store at once, since run
/// times are wall-clock times and its sleep is not. It renews
/// the claim of every running job each third of the
/// [`visibility`](Self::visibility), so a long job keeps it; when a
/// worker dies, its jobs become due again once their claims lapse and
/// another worker runs them. When the claim of a running job could not
/// be renewed for three fifths of the visibility (the store is
/// unreachable, or its replies time out), the worker stops the job, as
/// it does when the claim is taken over: [`JobCtx::stopping`] completes
/// and the run is dropped. It does so before the claim can lapse, so a
/// worker that claims the job afterwards does not run it alongside;
/// the job runs again once its claim lapses.
///
/// When the store fails to record the result of a run that ended, the
/// worker tries again every second for ten minutes, so a job that is done
/// does not run again because of a short outage. It does if another worker
/// claims it before that, or if this one stops.
///
/// # Catch-up and fairness
///
/// When the oldest due job it claims has waited too long (twice the poll
/// interval by default), for example after an outage, the worker enters
/// catch-up mode: it paces job starts with a token bucket, claims a
/// window of due jobs ahead and starts them partition by partition (see
/// [`Schedule::partition`](super::Schedule::partition)), so one guild with
/// a large backlog does not hold back the others. It leaves the mode once
/// it has caught up. See [`CatchUp`] for the details and settings.
///
/// It also purges the store's expired key-value entries every hour
/// ([`Store::purge_expired`](crate::store::Store::purge_expired)), and
/// dead jobs older than the [`dead_retention`](Self::dead_retention), so
/// a bot with a worker needs no timer of its own for that.
///
/// # Examples
///
/// ```no_run
/// # async fn demo(jobs: rda::jobs::Jobs, http: rda::http::client::Http) {
/// let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
/// let worker = tokio::spawn(jobs.worker(http).concurrency(2).run(async move {
///     let _ = stopped.await;
/// }));
/// // ... later: stop it and wait for the running jobs.
/// let _ = stop.send(());
/// worker.await.unwrap();
/// # }
/// ```
pub struct Worker {
    jobs: Jobs,
    queue: String,
    shard: Option<u32>,
    concurrency: usize,
    visibility: Duration,
    poll_interval: Duration,
    grace: Duration,
    dead_retention: Duration,
    /// Its own catch-up settings, else those of its jobs.
    catch_up: Option<CatchUp>,
    http: Http,
    states: States,
}

/// A job this worker is running.
struct Running {
    /// The claim the worker holds now: the one the run started with, or a
    /// later one adopted while it ran.
    claim: ClaimedJob,
    /// [`claim`](Self::claim)'s token, shared with the run's [`JobCtx`].
    token: Arc<AtomicU64>,
    /// Which run of this worker it is, to match the task's result.
    run: u64,
    /// The attempt the run started as.
    attempt: u32,
    /// Whether the job was claimed again while it ran, which counted one
    /// attempt too many.
    adopted: bool,
    /// When the request of the last successful claim or renewal was sent:
    /// the claim lasts at least the visibility from then. The time the
    /// system is suspended counts, as it does in the store.
    renewed: Boot,
    /// When the run started, for its duration.
    started: Mono,
    name: &'static str,
    options: JobOptions,
    stop: Cancellation,
    abort: AbortHandle,
    /// The run's `job.run` span, which records the outcome.
    span: tracing::Span,
    /// Tells when another job takes the place of this one.
    mark: RunMark,
    /// Whether the store said that the claim is gone while a job was being
    /// replaced, perhaps this one.
    in_doubt: bool,
}

impl Worker {
    pub(super) fn new(jobs: Jobs, http: Http) -> Self {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self {
            jobs,
            queue: DEFAULT_QUEUE.to_owned(),
            shard: None,
            concurrency: cores.max(4),
            visibility: Duration::from_secs(30),
            poll_interval: Duration::from_secs(30),
            grace: Duration::from_secs(5),
            dead_retention: DEAD_RETENTION,
            catch_up: None,
            http,
            states: States::default(),
        }
    }

    /// Adds `value` to the shared values that jobs reach with
    /// [`JobCtx::state`] and `State<T>` parameters, replacing an earlier
    /// value of the same type. A worker started by the client has the
    /// client's values already.
    #[must_use]
    pub fn state<T: rda_base::rt::MaybeSend + rda_base::rt::MaybeSync + 'static>(
        mut self,
        value: T,
    ) -> Self {
        self.states.insert(value);
        self
    }

    /// Runs the jobs of the queue `queue` (see
    /// [`JobOptions::queue`]) instead of the [default one](DEFAULT_QUEUE).
    /// A worker runs one queue; the client starts one per queue.
    #[must_use]
    pub fn queue(mut self, queue: impl Into<String>) -> Self {
        self.queue = queue.into();
        self
    }

    /// Runs only the jobs routed to `shard` (see
    /// [`Jobs::shard_affine`]) in its queue. The client starts one such
    /// worker per queue for each shard it runs.
    #[must_use]
    pub fn shard(mut self, shard: u32) -> Self {
        self.shard = Some(shard);
        self
    }

    /// How many jobs run at the same time (at least 1). Default: the
    /// number of CPU cores, at least 4.
    #[must_use]
    pub fn concurrency(mut self, jobs: usize) -> Self {
        self.concurrency = jobs.max(1);
        self
    }

    /// How long a claim on a running job lasts without being renewed
    /// (default 30 seconds, at least 1 second). The worker renews it every
    /// third of that; a dead worker's jobs run again elsewhere this long
    /// after it stopped renewing. A worker that cannot renew a claim for
    /// three fifths of this stops the job before the claim lapses.
    #[must_use]
    pub fn visibility(mut self, visibility: Duration) -> Self {
        self.visibility = visibility.max(Duration::from_secs(1));
        self
    }

    /// The longest the worker sleeps before asking the store for due jobs
    /// again (default 30 seconds, at least 250 milliseconds).
    #[must_use]
    pub fn poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval.max(MIN_WAIT);
        self
    }

    /// How long running jobs may take to finish once the worker is told
    /// to stop (default 5 seconds). Jobs still running then are dropped
    /// and put back on the queue without using up an attempt. A client
    /// waits this long for its workers, unless its own
    /// [`shutdown_grace`](crate::client::ClientBuilder::shutdown_grace) is
    /// shorter. A process manager must give the bot longer than this before
    /// it kills it.
    #[must_use]
    pub fn shutdown_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// The grace period set with [`shutdown_grace`](Self::shutdown_grace).
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn grace(&self) -> Duration {
        self.grace
    }

    /// How long dead jobs are kept before the worker deletes them
    /// (default 30 days). The worker checks every hour; see
    /// [`Jobs::purge_dead`].
    #[must_use]
    pub fn dead_retention(mut self, retention: Duration) -> Self {
        self.dead_retention = retention;
        self
    }

    /// Sets how this worker behaves when it falls behind its queue,
    /// instead of the settings of its jobs
    /// ([`Jobs::catch_up`]); see [`CatchUp`].
    #[must_use]
    pub fn catch_up(mut self, catch_up: CatchUp) -> Self {
        self.catch_up = Some(catch_up);
        self
    }

    /// The shared values jobs reach with [`JobCtx::state`].
    pub(crate) fn states(mut self, states: States) -> Self {
        self.states = states;
        self
    }

    /// Runs jobs until `stop` completes, then lets the running jobs finish
    /// within the [`shutdown_grace`](Self::shutdown_grace) and puts back
    /// the rest. What jobs started with [`JobCtx::spawn`] gets the same time
    /// to stop. Store errors are logged and retried; they do not end it.
    ///
    /// It needs a tokio runtime: each job runs in a task of its own.
    pub async fn run(mut self, stop: impl Future<Output = ()>) {
        let spawned = OwnTracker::of(&mut self.states);
        let clock = Arc::clone(self.jobs.store().clock());
        let name = format!("rda-{:016x}", random(clock.mono()));
        let name_for_slots = name.clone();
        let store_queue = queues::store_queue(&self.queue, self.shard);
        let enqueued = self.jobs.shared.wake(&store_queue);
        // The store-wide housekeeping runs in the default queue's worker
        // only, so several workers of a process do not repeat it.
        let housekeeper = self.queue == DEFAULT_QUEUE && self.shard.is_none();
        let catch_up = self
            .catch_up
            .unwrap_or_else(|| self.jobs.catch_up_settings());
        let governor = Governor::new(catch_up, self.poll_interval, self.http.global_limit());
        let mut pool = Pool {
            worker: &self,
            name,
            store_queue,
            clock: Arc::clone(&clock),
            queues: Arc::clone(self.jobs.store().queues()),
            tasks: JoinSet::new(),
            running: HashMap::new(),
            ready: Ready::default(),
            governor,
            runs: 0,
            stopping: false,
            limit: clock.mono() + IDLE_LIMIT,
            unrecorded: VecDeque::new(),
            record_at: clock.mono(),
            slots: self.jobs.global_limit_of(&self.queue).map(|limit| {
                cap::Slots::new(
                    Arc::clone(self.jobs.store().leases()),
                    Arc::clone(&clock),
                    &self.queue,
                    limit,
                    &name_for_slots,
                )
            }),
        };
        let beat = self.visibility / 3;
        let mut next_beat = clock.mono() + beat;
        let mut next_purge = clock.mono() + PURGE_INTERVAL;
        let mut failures = 0u32;
        let mut stop = std::pin::pin!(stop);
        // A wall clock jump (a suspend, an NTP step) moves the run times of
        // waiting jobs relative to the monotonic sleep below, and may have
        // let the claims of running jobs lapse: look at the store again at
        // once, renewing first.
        let mut jumps = clock.subscribe_jumps();
        // Jobs enqueued by other processes wake the worker at once when the
        // store signals them; otherwise it sees them at its next poll.
        let mut signals = pool.queues.listen(&pool.store_queue);
        loop {
            pool.allow(next_beat);
            // Renew before claiming: a running job whose claim lapsed must
            // get it back now, before `claim` could hand it out again.
            if clock.mono() >= next_beat {
                pool.renew().await;
                next_beat = clock.mono() + beat;
                pool.allow(next_beat);
            }
            if clock.mono() >= next_purge {
                if housekeeper {
                    match pool.bounded(self.jobs.store().purge_expired()).await {
                        Ok(purged) => tracing::debug!(purged, "purged expired store entries"),
                        Err(error) => {
                            tracing::warn!(%error, "could not purge expired store entries");
                        }
                    }
                }
                match pool.purge_dead().await {
                    Ok(purged) => tracing::debug!(purged, "purged old dead jobs"),
                    Err(error) => tracing::warn!(%error, "could not purge old dead jobs"),
                }
                next_purge = clock.mono() + PURGE_INTERVAL;
            }
            // Before claiming, which could hand out one of these again.
            pool.record_again().await;
            let now = clock.mono();
            let mut wake = now + self.poll_interval;
            if pool.running.len() < self.concurrency {
                match pool.fill().await {
                    Ok(next) => {
                        failures = 0;
                        if let Some(next) = next {
                            wake = wake.min(next.max(now + MIN_WAIT));
                        }
                    }
                    Err(error) => {
                        failures = failures.saturating_add(1);
                        let wait = Duration::from_secs(1)
                            .saturating_mul(1 << failures.min(6))
                            .min(self.poll_interval);
                        if error.retry_class() == RetryClass::Never {
                            // Goes on all the same: the cause can be put
                            // right in the store while the bot runs.
                            tracing::error!(%error, retry_in = ?wait, "could not claim jobs; this lasts until the cause is fixed: check the store's login, the rights of its account and that its tables or keys are intact");
                        } else {
                            tracing::warn!(%error, retry_in = ?wait, "could not claim jobs");
                        }
                        wake = now + wait;
                    }
                }
            }
            // Claims of running and of waiting jobs need renewing.
            if !pool.running.is_empty() || !pool.ready.is_empty() {
                wake = wake.min(next_beat);
            }
            if !pool.unrecorded.is_empty() {
                wake = wake.min(pool.record_at);
            }
            wake = wake.min(next_purge);
            tokio::select! {
                biased;
                () = &mut stop => break,
                Some(done) = pool.tasks.join_next() => {
                    pool.allow(next_beat);
                    pool.finish(done).await;
                }
                () = enqueued.notified() => {}
                () = signalled(signals.as_mut()) => {}
                Some(jump) = jumps.next() => {
                    tracing::debug!(kind = ?jump.kind, by = ?jump.by, "clock jumped; polling the job queue");
                    next_beat = clock.mono();
                }
                () = clock.sleep_until(wake) => {}
            }
        }
        let deadline = clock.mono().saturating_add(self.grace);
        spawned.cancel();
        pool.drain(beat).await;
        spawned.shutdown(&*clock, deadline).await;
    }
}

/// Waits for the store call `call`, at most until `limit`.
async fn within<T>(
    clock: &dyn Clock,
    limit: Mono,
    call: impl Future<Output = Result<T, StoreError>>,
) -> Result<T, StoreError> {
    // Biased towards the store, so an answer that is ready when the limit
    // has already passed still counts.
    tokio::select! {
        biased;
        result = call => result,
        () = clock.sleep_until(limit) => Err(StoreError::unavailable(
            "the store did not answer in time",
        )),
    }
}

/// Completes once a claim whose request was sent at `renewed` has gone
/// without a renewal for `fence`.
///
/// It counts the time the system was suspended, as far as `clock` reports its
/// jumps: a timer alone may stand still meanwhile, while the claim runs on in
/// the store.
async fn past_fence(clock: &dyn Clock, renewed: Boot, fence: Duration) {
    let mut jumps = clock.subscribe_jumps();
    loop {
        let left = fence.saturating_sub(clock.boot().saturating_duration_since(renewed));
        if left.is_zero() {
            return;
        }
        tokio::select! {
            Some(_) = jumps.next() => {}
            () = clock.sleep(left) => {}
        }
    }
}

/// Completes when `listener` is signalled; never without one.
async fn signalled(listener: Option<&mut QueueListener>) {
    match listener {
        Some(listener) => listener.notified().await,
        None => std::future::pending().await,
    }
}

impl fmt::Debug for Worker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Worker")
            .field("queue", &self.queue)
            .field("shard", &self.shard)
            .field("concurrency", &self.concurrency)
            .field("visibility", &self.visibility)
            .field("poll_interval", &self.poll_interval)
            .field("shutdown_grace", &self.grace)
            .field("dead_retention", &self.dead_retention)
            .field("catch_up", &self.catch_up)
            .finish_non_exhaustive()
    }
}

/// The result of a run that the store failed to record.
struct Unrecorded {
    claim: ClaimedJob,
    write: Write,
    /// When the worker gives it up.
    until: Mono,
}

/// The running state of [`Worker::run`].
struct Pool<'a> {
    worker: &'a Worker,
    name: String,
    /// The store queue the worker claims from.
    store_queue: String,
    clock: Arc<dyn Clock>,
    queues: Arc<dyn QueueStore>,
    /// Each task ends with its job, its run number and how it went.
    tasks: JoinSet<(JobId, u64, Outcome)>,
    running: HashMap<JobId, Running>,
    /// Claimed jobs waiting to start: the look-ahead window of catch-up
    /// mode, started fairly across partitions.
    ready: Ready,
    /// Decides when the worker is behind and paces starts then.
    governor: Governor,
    /// How many runs were started, for [`Running::run`].
    runs: u64,
    stopping: bool,
    /// Until when the store calls between two renewals may take; see
    /// [`bounded`](Pool::bounded).
    limit: Mono,
    /// The results the store has failed to record so far.
    unrecorded: VecDeque<Unrecorded>,
    /// When to try to record them again.
    record_at: Mono,
    /// The slots held under the queue's global limit, if it has one.
    slots: Option<cap::Slots>,
}

impl Pool<'_> {
    /// The metrics sink of the worker's REST client, else the one
    /// attached to its jobs ([`Jobs::attach_metrics`]).
    fn sink(&self) -> Option<&Arc<dyn MetricsSink>> {
        self.worker.jobs.runner_sink(Some(&self.worker.http))
    }

    /// The store's current time, which the run and due times in the store
    /// are compared with (see [`store_time`]).
    fn store_now(&self) -> Wall {
        self.worker.jobs.store_now()
    }

    /// Gives the store calls until the next renewal, due at `next_beat`,
    /// their time ([`limit`](Self::limit)).
    ///
    /// While jobs run or wait to start, that is a little past the renewal:
    /// half of what is then left until their fence (see [`FENCE_FIFTHS`]),
    /// so the renewal itself has the other half.
    fn allow(&mut self, next_beat: Mono) {
        let visibility = self.worker.visibility;
        let fence = visibility / 5 * FENCE_FIFTHS;
        let now = self.clock.mono();
        self.limit = if self.running.is_empty() && self.ready.is_empty() {
            now + fence.max(IDLE_LIMIT)
        } else {
            now.max(next_beat) + fence.saturating_sub(visibility / 3) / 2
        };
    }

    /// Waits for a store call, at most until [`limit`](Self::limit).
    ///
    /// The worker makes its store calls one after another, so one that
    /// never answers (a connection that stalled without a timeout) would
    /// keep it from renewing the claims of its running jobs, from stopping
    /// them at their fence, and from seeing the stop signal.
    async fn bounded<T>(
        &self,
        call: impl Future<Output = Result<T, StoreError>>,
    ) -> Result<T, StoreError> {
        within(&*self.clock, self.limit, call).await
    }

    /// Records the store time of a claim or renewal sent at `sent` that
    /// set a claim's lapse to `locked_until`.
    fn observe(&self, sent: Mono, locked_until: Wall) {
        let store_now = locked_until.saturating_sub(self.worker.visibility);
        let store_time = &self.worker.jobs.shared.store_time;
        store_time.observe(&*self.clock, sent, store_now);
    }

    /// Claims due jobs for the free slots (and, in catch-up mode, a window
    /// ahead) and starts as many as the slots and the catch-up pace allow;
    /// returns when to look again if a slot is still free.
    async fn fill(&mut self) -> Result<Option<Mono>, StoreError> {
        let mut free = self.worker.concurrency - self.running.len();
        if self.slots.is_some() {
            match self.take_slots(free).await? {
                Ok(slots) => free = slots,
                Err(wake) => return Ok(wake),
            }
        }
        let want = self.governor.window(free).saturating_sub(self.ready.len());
        if want > 0
            && let Err(error) = self.claim(want).await
        {
            self.trim_slots().await;
            return Err(error);
        }
        self.pace();
        let now = self.clock.mono();
        let start = self.governor.take(free.min(self.ready.len()), now);
        let store_now = self.store_now();
        for _ in 0..start {
            let Some(Waiting { claim, renewed }) = self.ready.next(store_now) else {
                break;
            };
            self.start(claim, renewed).await;
        }
        self.trim_slots().await;
        if self.running.len() >= self.worker.concurrency {
            return Ok(None);
        }
        if !self.ready.is_empty() {
            // Due jobs wait for the catch-up pace.
            return Ok(Some(self.governor.next_token()));
        }
        let Some(due) = self
            .bounded(self.queues.next_due(&self.store_queue))
            .await?
        else {
            return Ok(None);
        };
        // Due times are store times; the wait is measured on the local
        // monotonic clock.
        let wait = due
            .checked_duration_since(self.store_now())
            .unwrap_or_default();
        Ok(Some(self.clock.mono() + wait))
    }

    /// Claims up to `max` due jobs into the ready buffer; a job that is
    /// still running here is adopted at once (see [`start`](Self::start)).
    async fn claim(&mut self, max: usize) -> Result<(), StoreError> {
        let (sent, asked) = (self.clock.mono(), self.clock.boot());
        let claim = self
            .queues
            .claim(&self.store_queue, &self.name, max, self.worker.visibility);
        let claimed = self.bounded(claim).await?;
        if let Some(first) = claimed.first() {
            self.observe(sent, first.locked_until);
        }
        let counters = &self.worker.jobs.shared.counters;
        super::counters::bump(&counters.claimed, claimed.len() as u64);
        if let Some(sink) = self.sink()
            && !claimed.is_empty()
        {
            sink.add(
                metrics::JOBS_CLAIMED_TOTAL,
                &[&self.worker.queue],
                claimed.len() as u64,
            );
        }
        for claim in claimed {
            let claimed_at = store_time::claimed_at(&claim, self.worker.visibility);
            settle::observe_lag(self.sink(), &self.worker.queue, &claim, claimed_at);
            if self.running.contains_key(&claim.id) {
                self.start(claim, asked).await;
            } else {
                self.ready.push(claim, asked);
            }
        }
        Ok(())
    }

    /// Updates the catch-up mode from the lag of the longest-waiting
    /// claimed job (none: nothing is due, no lag), and reports a change.
    fn pace(&mut self) {
        let lag = self
            .ready
            .oldest_due()
            .and_then(|due| self.store_now().checked_duration_since(due))
            .unwrap_or_default();
        let Some(change) = self.governor.observe(lag, self.clock.mono()) else {
            return;
        };
        let queue = &self.worker.queue;
        let active = change != Change::Finished;
        match change {
            Change::Losing { faster } => {
                tracing::warn!(
                    queue,
                    shard = self.worker.shard,
                    ?lag,
                    "the delay of the job queue does not become shorter at the catch-up pace; {}",
                    if faster {
                        "jobs start faster from now on"
                    } else {
                        "it stays behind until fewer jobs come or `CatchUp::rate` is higher"
                    }
                );
                return;
            }
            Change::Started => tracing::info!(
                queue,
                shard = self.worker.shard,
                ?lag,
                threshold = ?self.governor.threshold(),
                "the job queue is behind; catching up at a paced rate, partition by partition"
            ),
            Change::Finished => tracing::info!(
                queue,
                shard = self.worker.shard,
                ?lag,
                "the job queue has caught up"
            ),
        }
        let any = self.worker.jobs.set_catching_up(queue, active);
        if let Some(sink) = self.sink() {
            sink.set(metrics::JOBS_CATCH_UP, &[queue], f64::from(u8::from(any)));
        }
    }

    /// Takes slots of the queue's global limit for up to `free` more jobs,
    /// when a job is due. Returns how many jobs may be claimed, or, when
    /// none, when to look again.
    async fn take_slots(&mut self, free: usize) -> Result<Result<usize, Option<Mono>>, StoreError> {
        let now = self.store_now();
        // Claimed jobs waiting to start need slots whatever the store
        // holds.
        if self.ready.is_empty() {
            match self
                .bounded(self.queues.next_due(&self.store_queue))
                .await?
            {
                None => return Ok(Err(None)),
                Some(due) if due > now => {
                    let wait = due.checked_duration_since(now).unwrap_or_default();
                    return Ok(Err(Some(self.clock.mono() + wait)));
                }
                Some(_) => {}
            }
        }
        let running = self.running.len();
        let start = random((self.name.as_str(), self.clock.mono()));
        let Some(slots) = self.slots.as_mut() else {
            return Ok(Ok(free));
        };
        let take = slots.take(running + free, start, self.worker.visibility);
        within(&*self.clock, self.limit, take).await?;
        let free = slots.held().saturating_sub(running);
        if free == 0 {
            return Ok(Err(Some(self.clock.mono() + cap::RETRY)));
        }
        Ok(Ok(free))
    }

    /// Gives back the slots no running job uses.
    async fn trim_slots(&mut self) {
        let running = self.running.len();
        if let Some(slots) = self.slots.as_mut() {
            // A slot whose release does not answer lapses with its lease.
            let trim = async {
                slots.trim(running).await;
                Ok(())
            };
            if let Err(error) = within(&*self.clock, self.limit, trim).await {
                tracing::warn!(%error, "could not give back queue slots");
            }
        }
    }

    /// Deletes the dead jobs of the worker's queue older than the
    /// retention.
    async fn purge_dead(&self) -> Result<u64, StoreError> {
        let before = self.store_now().saturating_sub(self.worker.dead_retention);
        self.bounded(self.queues.purge_dead(&self.store_queue, before))
            .await
    }

    /// Starts a claimed job in its own task, or settles it at once when it
    /// cannot run here. `asked` is when the request of its claim, or of the
    /// last renewal while it waited, was sent.
    async fn start(&mut self, claim: ClaimedJob, asked: Boot) {
        if let Some(run) = self.running.get_mut(&claim.id) {
            // The claim of a job still running here lapsed (renewals failed,
            // or the wall clock jumped) and the store handed the job out
            // again, to this worker. Keep the running attempt under the new
            // claim rather than starting a second run of the same job.
            tracing::warn!(job = %claim.id, name = run.name, "claimed a job that is still running here; its claim had lapsed, the running attempt continues");
            run.token.store(claim.claim, Ordering::Release);
            run.claim = claim;
            run.adopted = true;
            run.renewed = asked;
            return;
        }
        if let Some(index) = self
            .unrecorded
            .iter()
            .position(|result| result.claim.id == claim.id)
            && let Some(mut result) = self.unrecorded.remove(index)
        {
            // It ran here already; only its result is missing. This claim
            // counted an attempt that is no run.
            result.claim = claim;
            if let Write::Fail(retry, _) = &mut result.write {
                *retry = retry.refund();
            }
            if !self.record(&result.claim, &result.write, true).await {
                self.unrecorded.push_back(result);
            }
            return;
        }
        // Through a copy of the worker reference, so the decision does not
        // hold a borrow of the pool.
        let worker = self.worker;
        let jobs = &worker.jobs;
        let mut payload = claim.payload.clone();
        let claimed_at = store_time::claimed_at(&claim, worker.visibility);
        let ready = match settle::start(jobs, &claim, &mut payload, claimed_at) {
            Start::Run(ready) => ready,
            Start::Settle(write) => return self.write(&claim, write).await,
            Start::Unknown(name) => {
                let write = settle::unknown(&claim, &name, claimed_at);
                return self.write(&claim, write).await;
            }
        };
        let (name, options, late_by) = (ready.name, ready.options, ready.late_by);
        let (span, trace) = span::run_span(&claim, name, jobs.store().backend());
        let stop = Cancellation::new();
        let token = Arc::new(AtomicU64::new(claim.claim));
        let ctx = JobCtx::new(
            claim.clone(),
            Arc::clone(&token),
            name,
            options.max_attempts,
            late_by,
            jobs.clone(),
            stop.clone(),
            self.worker.http.clone(),
            self.worker.states.clone(),
            super::Pacer::new(
                Arc::clone(&self.clock),
                self.clock.mono().saturating_add(options.timeout),
            ),
        );
        let run = match ready.handler.start(ctx, ready.version, ready.body) {
            Ok(run) => run,
            Err(error) => {
                let write = span.in_scope(|| settle::undecodable(&claim, name, &error));
                span::record_write(&span, &write);
                return self.write(&claim, write).await;
            }
        };
        let run: BoxFuture<'static, crate::Result> =
            Box::pin(trace.scope(run).instrument(span.clone()));
        let id = claim.id;
        self.runs += 1;
        let number = self.runs;
        let mut timeout = self.clock.sleep(options.timeout);
        let mark = jobs.shared.runs.begin(id);
        let abort = self.tasks.spawn(async move {
            let outcome = tokio::select! {
                result = CatchPanic(run) => match result {
                    Ok(Ok(())) => Outcome::Done,
                    Ok(Err(error)) => Outcome::Failed(error),
                    Err(panic) => Outcome::Panicked(panic),
                },
                () = &mut timeout => Outcome::TimedOut,
            };
            (id, number, outcome)
        });
        self.running.insert(
            id,
            Running {
                attempt: claim.attempt,
                claim,
                token,
                run: number,
                adopted: false,
                renewed: asked,
                started: self.clock.mono(),
                name,
                options,
                stop,
                abort,
                span,
                mark,
                in_doubt: false,
            },
        );
    }

    /// Records the end of a run.
    async fn finish(&mut self, done: Result<(JobId, u64, Outcome), JoinError>) {
        // Only aborted runs fail to join (panics are caught inside), and
        // those were settled when they were aborted.
        let Ok((id, number, outcome)) = done else {
            return;
        };
        // A run whose entry is gone (its claim was lost) or belongs to
        // another run of the job no longer counts.
        if self.running.get(&id).is_none_or(|run| run.run != number) {
            return;
        }
        let Some(run) = self.running.remove(&id) else {
            return;
        };
        self.trim_slots().await;
        let took = self.clock.mono().saturating_duration_since(run.started);
        if run.mark.is_replaced() {
            let jobs = &self.worker.jobs;
            let (claim, name) = (&run.claim, run.name);
            return settle::replaced(jobs, self.sink(), &run.span, claim, name, outcome, took);
        }
        let finished = Finished {
            claim: &run.claim,
            name: run.name,
            attempt: run.attempt,
            options: &run.options,
            stopping: self.stopping,
            stop_signalled: run.stop.is_cancelled(),
            adopted: run.adopted,
        };
        let write = run
            .span
            .in_scope(|| settle::finish(outcome, &finished, self.store_now()));
        span::record_write(&run.span, &write);
        settle::observe_run(self.sink(), run.name, run.attempt, took, &write);
        self.write(&run.claim, write).await;
    }

    /// Renews the claims of the running jobs; stops a job whose claim was
    /// taken over or cancelled (but not one that was replaced from this
    /// process, which has no claim to renew), and one whose claim could not be renewed
    /// for [`FENCE_FIFTHS`] of the visibility, before it can lapse.
    ///
    /// Under a global limit it renews the queue's slots first, with the
    /// same fence, and stops the jobs that no longer have a slot (see
    /// [`stop_over_limit`](Self::stop_over_limit)).
    ///
    /// Each renewal is bounded on the clock by the time left until its
    /// job's fence: a store call that hangs (a stalled connection without
    /// a timeout) counts as a failed renewal at the fence instead of
    /// holding the fence back until the claim has lapsed. The jobs are
    /// renewed in the order of their fences, so a hanging call for one job
    /// cannot carry another job past its earlier fence either.
    ///
    /// The time the system was suspended counts towards the fence: the claim
    /// ran on in the store, and another worker may have the job by now.
    async fn renew(&mut self) {
        let visibility = self.worker.visibility;
        let fence = visibility / 5 * FENCE_FIFTHS;
        if let Some(slots) = self.slots.as_mut() {
            slots.renew(visibility).await;
        }
        let mut lost = Vec::new();
        let mut fenced = Vec::new();
        let mut renewed = None;
        let mut order: Vec<&mut Running> = self.running.values_mut().collect();
        order.sort_by_key(|run| run.renewed);
        for run in order {
            if run.mark.is_replaced() {
                continue;
            }
            let job = run.claim.id;
            let id = &job;
            let (sent, asked) = (self.clock.mono(), self.clock.boot());
            // Biased towards the store, so an answer that is ready when
            // the fence has already passed still counts.
            let result = tokio::select! {
                biased;
                result = self.queues.heartbeat(&run.claim, visibility) => result,
                () = past_fence(&*self.clock, run.renewed, fence) => Err(StoreError::unavailable(
                    "the store did not answer a claim renewal in time",
                )),
            };
            match result {
                Ok(locked_until) => {
                    run.renewed = asked;
                    renewed = Some((sent, locked_until));
                }
                Err(error) if error.is_conflict() => {
                    // Once: the next renewal knows whether it was this job.
                    if run.mark.may_be_replaced() && !run.in_doubt {
                        run.in_doubt = true;
                    } else {
                        lost.push(*id);
                    }
                }
                Err(error) => {
                    let unrenewed = self.clock.boot().saturating_duration_since(run.renewed);
                    if unrenewed >= fence {
                        tracing::warn!(job = %id, name = run.name, %error, ?unrenewed, "could not renew a job's claim for too long; stopping the job before the claim lapses and another worker runs it");
                        fenced.push(*id);
                    } else {
                        tracing::warn!(job = %id, %error, "could not renew a job's claim");
                    }
                }
            }
        }
        if let Some((sent, locked_until)) = renewed {
            self.observe(sent, locked_until);
        }
        for id in lost {
            if let Some(run) = self.running.remove(&id) {
                tracing::warn!(job = %id, name = run.name, "lost the claim on a running job (cancelled, or taken over); stopping it");
                self.stop_lost(&run);
            }
        }
        for id in fenced {
            if let Some(run) = self.running.remove(&id) {
                self.stop_lost(&run);
            }
        }
        self.stop_over_limit();
        self.trim_slots().await;
        self.renew_ready().await;
    }

    /// Renews the claims of the jobs waiting in the ready buffer. A job
    /// whose claim was lost, or could not be renewed for [`FENCE_FIFTHS`]
    /// of the visibility, leaves the buffer without a write: once its
    /// claim lapses it is due again, for this worker or another.
    async fn renew_ready(&mut self) {
        let visibility = self.worker.visibility;
        let fence = visibility / 5 * FENCE_FIFTHS;
        let mut dropped = Vec::new();
        for waiting in self.ready.iter_mut() {
            let asked = self.clock.boot();
            let result = tokio::select! {
                biased;
                result = self.queues.heartbeat(&waiting.claim, visibility) => result,
                () = past_fence(&*self.clock, waiting.renewed, fence) => Err(StoreError::unavailable(
                    "the store did not answer a claim renewal in time",
                )),
            };
            match result {
                Ok(_) => waiting.renewed = asked,
                Err(error) => {
                    let unrenewed = self.clock.boot().saturating_duration_since(waiting.renewed);
                    if error.is_conflict() || unrenewed >= fence {
                        tracing::debug!(job = %waiting.claim.id, %error, "dropping a claimed job that waited to start; its claim was lost or could not be renewed");
                        dropped.push(waiting.claim.id);
                    }
                }
            }
        }
        for id in dropped {
            self.ready.remove(id);
        }
    }

    /// Stops the most recently started jobs beyond the queue slots the
    /// worker still holds, after slots were lost or given up, so the queue
    /// stays within its global limit. Like a job whose claim could not be
    /// renewed, a stopped job is not settled: it runs again, with a slot,
    /// once its claim lapses.
    fn stop_over_limit(&mut self) {
        let Some(held) = self.slots.as_ref().map(cap::Slots::held) else {
            return;
        };
        let over = self.running.len().saturating_sub(held);
        if over == 0 {
            return;
        }
        let mut newest: Vec<(u64, JobId)> = self
            .running
            .iter()
            .map(|(id, run)| (run.run, *id))
            .collect();
        newest.sort_unstable_by_key(|&(run, _)| std::cmp::Reverse(run));
        for (_, id) in newest.into_iter().take(over) {
            if let Some(run) = self.running.remove(&id) {
                tracing::warn!(job = %id, name = run.name, "stopping a job that no longer has a queue slot, so the queue stays within its global limit");
                self.stop_lost(&run);
            }
        }
    }

    /// Stops `run`, whose claim this worker no longer holds (or can no
    /// longer vouch for), and counts the lost claim. The job is not
    /// settled: it runs again once the claim lapses.
    fn stop_lost(&self, run: &Running) {
        super::counters::bump(&self.worker.jobs.shared.counters.lost, 1);
        if let Some(sink) = self.sink() {
            sink.increment(metrics::JOB_LEASE_LOST_TOTAL, &[run.name]);
        }
        span::record(&run.span, "lost", true);
        run.stop.cancel();
        run.abort.abort();
    }

    /// Stops the running jobs: signals them, waits up to the grace
    /// period, then puts the rest back on the queue.
    async fn drain(&mut self, beat: Duration) {
        self.stopping = true;
        self.limit = self.clock.mono() + self.worker.visibility / 5;
        // Claimed jobs that never started go back as they were, due at
        // the same time and without using an attempt.
        for waiting in self.ready.take_all() {
            let retry = Retry::at(waiting.claim.due_at).refund();
            self.write(&waiting.claim, Write::Release(retry)).await;
        }
        if self.governor.is_active() {
            let queue = &self.worker.queue;
            let any = self.worker.jobs.set_catching_up(queue, false);
            if let Some(sink) = self.sink() {
                sink.set(metrics::JOBS_CATCH_UP, &[queue], f64::from(u8::from(any)));
            }
        }
        for run in self.running.values() {
            run.stop.cancel();
        }
        let deadline = self.clock.mono() + self.worker.grace;
        while !self.running.is_empty() && self.clock.mono() < deadline {
            let wake = deadline.min(self.clock.mono() + beat);
            tokio::select! {
                Some(done) = self.tasks.join_next() => {
                    self.limit = self.clock.mono() + self.worker.visibility / 5;
                    self.finish(done).await;
                }
                () = self.clock.sleep_until(wake) => {
                    self.limit = self.clock.mono() + self.worker.visibility / 5;
                    self.renew().await;
                }
            }
        }
        // Stop the tasks still running, then collect every task's end: a
        // run that finished before its abort took effect (while the last
        // renewal was in flight, say) is settled by its result, so a job
        // that completed is not put back to run again.
        for run in self.running.values() {
            run.abort.abort();
        }
        self.limit = self.clock.mono() + self.worker.visibility / 5;
        while let Some(done) = self.tasks.join_next().await {
            self.finish(done).await;
        }
        // What is left was stopped before it ended.
        let now = self.store_now();
        for (id, run) in std::mem::take(&mut self.running) {
            if run.mark.is_replaced() {
                tracing::info!(job = %id, name = run.name, "job did not finish within the shutdown grace; it does not run again, because another job took its place");
                span::record(&run.span, "interrupted", false);
                continue;
            }
            tracing::info!(job = %id, name = run.name, "job did not finish within the shutdown grace; it runs again later");
            span::record(&run.span, "interrupted", false);
            self.write(&run.claim, Write::Release(Retry::at(now).refund()))
                .await;
        }
        // The last try for results that are not recorded yet.
        self.record_at = self.clock.mono();
        self.record_again().await;
        self.trim_slots().await;
    }

    /// Records `write` for `claim`. When the store fails to, the worker
    /// [tries again](Self::record_again) for a while; the job runs again
    /// only when that does not help before its claim lapses.
    async fn write(&mut self, claim: &ClaimedJob, write: Write) {
        if self.record(claim, &write, false).await {
            return;
        }
        let now = self.clock.mono();
        if self.unrecorded.is_empty() {
            self.record_at = now + RECORD_RETRY;
        }
        self.unrecorded.push_back(Unrecorded {
            claim: claim.clone(),
            write,
            until: now + RECORD_FOR,
        });
    }

    /// Tries to record `write` for `claim` within the time of a store call
    /// ([`bounded`](Self::bounded)); `false` when the store failed.
    async fn record(&self, claim: &ClaimedJob, write: &Write, again: bool) -> bool {
        let (jobs, queues) = (&self.worker.jobs, &*self.queues);
        let apply =
            async { Ok(settle::apply(jobs, queues, self.sink(), claim, write, again).await) };
        match self.bounded(apply).await {
            Ok(recorded) => recorded,
            Err(error) => {
                if !again {
                    tracing::warn!(job = %claim.id, %error, "could not record a job's result; unless another try does, it runs again once its claim lapses");
                }
                false
            }
        }
    }

    /// Records the results the store failed to record before, when it is
    /// time to ([`record_at`](Self::record_at)). Also after a claim lapsed:
    /// the store refuses the write if somebody else has the job by then.
    async fn record_again(&mut self) {
        let now = self.clock.mono();
        if self.unrecorded.is_empty() || now < self.record_at {
            return;
        }
        self.unrecorded.retain(|result| {
            let keep = now < result.until;
            if !keep {
                tracing::warn!(job = %result.claim.id, "giving up on recording a job's result; the job runs again");
            }
            keep
        });
        while let Some(result) = self.unrecorded.pop_front() {
            if !self.record(&result.claim, &result.write, true).await {
                // The store is most likely still down: one try is enough,
                // and the next begins with another result.
                self.unrecorded.push_back(result);
                break;
            }
        }
        self.record_at = self.clock.mono() + RECORD_RETRY;
    }
}
