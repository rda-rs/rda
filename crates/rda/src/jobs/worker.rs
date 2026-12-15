//! [`Worker`]: claims due jobs from the store and runs them.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rda_base::metrics::{self, MetricsSink};
use rda_base::time::{Clock, Mono};
use rda_http::client::Http;
use rda_rt::tokio::Cancellation;
use rda_store::queue::{ClaimedJob, QueueListener, Retry};
use rda_store::{QueueStore, StoreError};
use tokio::task::{AbortHandle, JoinError, JoinSet};

use super::{
    DEFAULT_QUEUE, DeadReason, GiveUp, Interrupted, JobCtx, JobId, JobOptions, Jobs, Misfire, cap,
    envelope, queues, random,
};
use crate::error::Error;
use crate::interaction::ctx::States;
use crate::unwind::CatchUnwind;

/// The shortest wait between two claims when the store reports a due job
/// it did not hand out, so a disagreement cannot spin the worker.
const MIN_WAIT: Duration = Duration::from_millis(250);

/// How often the worker purges expired key-value entries from the store
/// ([`Store::purge_expired`](crate::store::Store::purge_expired)).
const PURGE_INTERVAL: Duration = Duration::from_secs(3600);

/// How long dead jobs are kept by default ([`Worker::dead_retention`]).
const DEAD_RETENTION: Duration = Duration::from_secs(30 * 24 * 3600);

/// How long a job of an unregistered type waits before it is looked at
/// again (another process, or a later build, may know it).
const UNKNOWN_DELAY: Duration = Duration::from_secs(60);

/// How long this worker keeps putting back a job of an unregistered type
/// before it moves it to the dead jobs.
const UNKNOWN_LIMIT: Duration = Duration::from_secs(24 * 3600);

/// The most unregistered jobs whose first sighting the worker remembers
/// (about 24 bytes each). Past it, further ones are put back without being
/// counted until tracked ones leave; tracked ones are never forgotten, so
/// they still reach the dead jobs.
const UNKNOWN_TRACKED: usize = 65_536;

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
/// another worker runs them.
///
/// It also purges the store's expired key-value entries every hour
/// ([`Store::purge_expired`](crate::store::Store::purge_expired)), and
/// dead jobs older than the [`dead_retention`](Self::dead_retention), so
/// a bot with a worker needs no timer of its own for that.
///
/// # Examples
///
/// ```no_run
/// # async fn demo(jobs: rda::jobs::Jobs) {
/// let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
/// let worker = tokio::spawn(jobs.worker().concurrency(2).run(async move {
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
    http: Option<Http>,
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
    name: &'static str,
    options: JobOptions,
    stop: Cancellation,
    abort: AbortHandle,
}

/// How a run ended.
enum Outcome {
    Done,
    Failed(Error),
    Panicked,
    TimedOut,
}

impl Worker {
    pub(super) fn new(jobs: Jobs) -> Self {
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
            http: None,
            states: States::default(),
        }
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
    /// after it stopped renewing.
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
    /// and put back on the queue without using up an attempt.
    #[must_use]
    pub fn shutdown_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// How long dead jobs are kept before the worker deletes them
    /// (default 30 days). The worker checks every hour; see
    /// [`Jobs::purge_dead`].
    #[must_use]
    pub fn dead_retention(mut self, retention: Duration) -> Self {
        self.dead_retention = retention;
        self
    }

    /// The REST client jobs reach with [`JobCtx::http`].
    #[must_use]
    pub fn http(mut self, http: Http) -> Self {
        self.http = Some(http);
        self
    }

    /// The shared values jobs reach with [`JobCtx::state`].
    pub(crate) fn states(mut self, states: States) -> Self {
        self.states = states;
        self
    }

    /// Runs jobs until `stop` completes, then lets the running jobs finish
    /// within the [`shutdown_grace`](Self::shutdown_grace) and puts back
    /// the rest. Store errors are logged and retried; they do not end it.
    ///
    /// It needs a tokio runtime: each job runs in a task of its own.
    pub async fn run(self, stop: impl Future<Output = ()>) {
        let clock = Arc::clone(self.jobs.store().clock());
        let name = format!("rda-{:016x}", random(clock.mono()));
        let name_for_slots = name.clone();
        let store_queue = queues::store_queue(&self.queue, self.shard);
        let enqueued = self.jobs.shared.wake(&store_queue);
        // The store-wide housekeeping runs in the default queue's worker
        // only, so several workers of a process do not repeat it.
        let housekeeper = self.queue == DEFAULT_QUEUE && self.shard.is_none();
        let mut pool = Pool {
            worker: &self,
            name,
            store_queue,
            clock: Arc::clone(&clock),
            queues: Arc::clone(self.jobs.store().queues()),
            tasks: JoinSet::new(),
            running: HashMap::new(),
            runs: 0,
            stopping: false,
            unknown: HashMap::new(),
            slots: self.jobs.global_limit_of(&self.queue).map(|limit| {
                cap::Slots::new(
                    Arc::clone(self.jobs.store().leases()),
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
            // Renew before claiming: a running job whose claim lapsed must
            // get it back now, before `claim` could hand it out again.
            if clock.mono() >= next_beat {
                pool.renew().await;
                next_beat = clock.mono() + beat;
            }
            if clock.mono() >= next_purge {
                if housekeeper {
                    match self.jobs.store().purge_expired().await {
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
                        tracing::warn!(%error, retry_in = ?wait, "could not claim jobs");
                        wake = now + wait;
                    }
                }
            }
            if !pool.running.is_empty() {
                wake = wake.min(next_beat);
            }
            wake = wake.min(next_purge);
            tokio::select! {
                biased;
                () = &mut stop => break,
                Some(done) = pool.tasks.join_next() => pool.finish(done).await,
                () = enqueued.notified() => {}
                () = signalled(signals.as_mut()) => {}
                Some(jump) = jumps.next() => {
                    tracing::debug!(kind = ?jump.kind, by = ?jump.by, "clock jumped; polling the job queue");
                    next_beat = clock.mono();
                }
                () = clock.sleep_until(wake) => {}
            }
        }
        pool.drain(beat).await;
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
            .finish_non_exhaustive()
    }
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
    /// How many runs were started, for [`Running::run`].
    runs: u64,
    stopping: bool,
    /// When this worker first claimed each job of an unregistered type.
    unknown: HashMap<JobId, Mono>,
    /// The slots held under the queue's global limit, if it has one.
    slots: Option<cap::Slots>,
}

impl Pool<'_> {
    /// The metrics sink of the worker's REST client, if it has one.
    fn sink(&self) -> Option<&Arc<dyn MetricsSink>> {
        self.worker.http.as_ref().and_then(Http::metrics)
    }

    /// The `kind` label of `claim`: its job's registered name, or
    /// `unknown` for a job this process has no type for (the label stays
    /// bounded whatever the store holds).
    fn kind_of(&self, claim: &ClaimedJob) -> &'static str {
        let mut payload = claim.payload.clone();
        envelope::decode(&mut payload)
            .and_then(|(name, _, _)| {
                self.worker
                    .jobs
                    .registry
                    .get_key_value(name.as_str())
                    .map(|(&name, _)| name)
            })
            .unwrap_or("unknown")
    }

    /// Claims and starts due jobs for the free slots; returns when the
    /// next job is due if a slot is still free.
    async fn fill(&mut self) -> Result<Option<Mono>, StoreError> {
        let mut free = self.worker.concurrency - self.running.len();
        if self.slots.is_some() {
            match self.take_slots(free).await? {
                Ok(slots) => free = slots,
                Err(wake) => return Ok(wake),
            }
        }
        let claimed = self
            .queues
            .claim(&self.store_queue, &self.name, free, self.worker.visibility)
            .await;
        let claimed = match claimed {
            Ok(claimed) => claimed,
            Err(error) => {
                self.trim_slots().await;
                return Err(error);
            }
        };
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
            self.start(claim).await;
        }
        self.trim_slots().await;
        if self.running.len() >= self.worker.concurrency {
            return Ok(None);
        }
        let Some(due) = self.queues.next_due(&self.store_queue).await? else {
            return Ok(None);
        };
        let wait = due
            .checked_duration_since(self.clock.wall())
            .unwrap_or_default();
        Ok(Some(self.clock.mono() + wait))
    }

    /// Takes slots of the queue's global limit for up to `free` more jobs,
    /// when a job is due. Returns how many jobs may be claimed, or, when
    /// none, when to look again.
    async fn take_slots(&mut self, free: usize) -> Result<Result<usize, Option<Mono>>, StoreError> {
        let now = self.clock.wall();
        match self.queues.next_due(&self.store_queue).await? {
            None => return Ok(Err(None)),
            Some(due) if due > now => {
                let wait = due.checked_duration_since(now).unwrap_or_default();
                return Ok(Err(Some(self.clock.mono() + wait)));
            }
            Some(_) => {}
        }
        let running = self.running.len();
        let start = random((self.name.as_str(), self.clock.mono()));
        let Some(slots) = self.slots.as_mut() else {
            return Ok(Ok(free));
        };
        slots
            .take(running + free, start, self.worker.visibility)
            .await?;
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
            slots.trim(running).await;
        }
    }

    /// Deletes the dead jobs of the worker's queue older than the
    /// retention.
    async fn purge_dead(&self) -> Result<u64, StoreError> {
        let before = self.clock.wall().saturating_sub(self.worker.dead_retention);
        self.queues.purge_dead(&self.store_queue, before).await
    }

    /// Starts a claimed job in its own task, or settles it at once when it
    /// cannot run here.
    async fn start(&mut self, claim: ClaimedJob) {
        if let Some(run) = self.running.get_mut(&claim.id) {
            // The claim of a job still running here lapsed (renewals failed,
            // or the wall clock jumped) and the store handed the job out
            // again, to this worker. Keep the running attempt under the new
            // claim rather than starting a second run of the same job.
            tracing::warn!(job = %claim.id, name = run.name, "claimed a job that is still running here; its claim had lapsed, the running attempt continues");
            run.token.store(claim.claim, Ordering::Release);
            run.claim = claim;
            run.adopted = true;
            return;
        }
        let jobs = &self.worker.jobs;
        let mut payload = claim.payload.clone();
        let Some((name, version, body)) = envelope::decode(&mut payload) else {
            tracing::error!(job = %claim.id, "a job is not in a known format; it moves to the dead jobs");
            let error = "the saved job is not in a known format".to_owned();
            self.write(&claim, Write::Bury(DeadReason::Undecodable, error))
                .await;
            return;
        };
        let Some((&name, handler)) = jobs.registry.get_key_value(name.as_str()) else {
            return self.unknown(claim, &name).await;
        };
        self.unknown.remove(&claim.id);
        if version > handler.version() {
            // Saved by a newer build during a rolling deploy: leave it to
            // the processes that can read it.
            tracing::warn!(job = %claim.id, name, version, supported = handler.version(), "a job was saved by a newer version of its payload; it waits for a worker that reads it");
            let at = self.clock.wall().saturating_add(UNKNOWN_DELAY);
            self.write(&claim, Write::Release(Retry::at(at).refund()))
                .await;
            return;
        }
        let options = handler.options();
        if claim.attempt > options.max_attempts {
            // Every attempt was counted when it started, so the earlier
            // runs ended without a result: they took the process down (an
            // abort, a stack overflow, a kill) or were lost with it.
            tracing::error!(
                job = %claim.id,
                name,
                attempt = claim.attempt,
                max_attempts = options.max_attempts,
                "job failed for good: its attempts were used up by runs that never finished \
                 (the process stopped while they ran); it moves to the dead jobs"
            );
            let error = "the run never finished (the process stopped while it ran)".to_owned();
            self.write(&claim, Write::Bury(DeadReason::AttemptsExhausted, error))
                .await;
            return;
        }
        let late_by = self
            .clock
            .wall()
            .checked_duration_since(claim.due_at)
            .unwrap_or_default();
        if options.misfire.expires(late_by) {
            tracing::warn!(job = %claim.id, name, ?late_by, misfire = ?options.misfire, "job expired: it was picked up too late for its misfire policy and does not run");
            self.write(&claim, Write::Expire).await;
            return;
        }
        if late_by > Misfire::THRESHOLD {
            tracing::info!(job = %claim.id, name, ?late_by, "job runs late");
        }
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
        let run = match handler.start(ctx, version, body) {
            Ok(run) => run,
            Err(error) => {
                tracing::error!(job = %claim.id, name, %error, "a job's payload does not parse; it moves to the dead jobs");
                let error = format!("the payload does not parse: {error}");
                self.write(&claim, Write::Bury(DeadReason::Undecodable, error))
                    .await;
                return;
            }
        };
        let id = claim.id;
        self.runs += 1;
        let number = self.runs;
        let mut timeout = self.clock.sleep(options.timeout);
        let abort = self.tasks.spawn(async move {
            let outcome = tokio::select! {
                result = CatchUnwind(run) => match result {
                    Ok(Ok(())) => Outcome::Done,
                    Ok(Err(error)) => Outcome::Failed(error),
                    Err(()) => Outcome::Panicked,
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
                name,
                options,
                stop,
                abort,
            },
        );
    }

    /// Puts back a job of an unregistered type: another process, or a
    /// later build, may know it. After this worker has seen it for a day it
    /// moves to the dead jobs. The first sighting is kept in memory, so a
    /// restart starts the day again.
    async fn unknown(&mut self, claim: ClaimedJob, name: &str) {
        let now = self.clock.mono();
        let tracked = self.unknown.len() < UNKNOWN_TRACKED || self.unknown.contains_key(&claim.id);
        let since = if tracked {
            *self.unknown.entry(claim.id).or_insert(now)
        } else {
            now
        };
        if now.saturating_duration_since(since) >= UNKNOWN_LIMIT {
            self.unknown.remove(&claim.id);
            tracing::error!(job = %claim.id, name, "a job of an unregistered type was not picked up by any worker for a day; it moves to the dead jobs");
            let error = format!("no job named `{name}` is registered");
            return self
                .write(&claim, Write::Bury(DeadReason::UnknownKind, error))
                .await;
        }
        tracing::warn!(job = %claim.id, name, "a job of an unregistered type is due; register it with `Jobs::register`");
        let at = self.clock.wall().saturating_add(UNKNOWN_DELAY);
        self.write(&claim, Write::Release(Retry::at(at).refund()))
            .await;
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
        let claim = &run.claim;
        let (name, attempt) = (run.name, run.attempt);
        let error = match outcome {
            Outcome::Done => {
                tracing::debug!(job = %id, name, attempt, "job done");
                return self.write(claim, Write::Complete).await;
            }
            Outcome::Failed(error) => error,
            Outcome::Panicked => Error::internal("the job panicked"),
            Outcome::TimedOut => Error::internal(format!(
                "the job ran longer than its timeout of {:?}",
                run.options.timeout
            )),
        };
        let interrupted = error.downcast_ref::<Interrupted>().is_some();
        if self.stopping || (interrupted && run.stop.is_cancelled()) {
            tracing::info!(job = %id, name, attempt, %error, "job stopped for shutdown; it runs again later");
            let retry = Retry::at(self.clock.wall()).refund();
            return self.write(claim, Write::Release(retry)).await;
        }
        let delay = run.options.backoff.delay(attempt, random((id, attempt)));
        let at = self.clock.wall().saturating_add(delay);
        if interrupted {
            tracing::debug!(job = %id, name, attempt, retry_in = ?delay, "job interrupted itself; it continues later");
            return self
                .write(claim, Write::Release(Retry::at(at).refund()))
                .await;
        }
        let reason = if error.downcast_ref::<GiveUp>().is_some() {
            Some(DeadReason::GaveUp)
        } else {
            (attempt >= run.options.max_attempts).then_some(DeadReason::AttemptsExhausted)
        };
        if let Some(reason) = reason {
            tracing::error!(job = %id, name, attempt, %error, "job failed for good; it moves to the dead jobs");
            let error = error.to_string();
            return self.write(claim, Write::Bury(reason, error)).await;
        }
        tracing::warn!(job = %id, name, attempt, %error, retry_in = ?delay, "job failed; retrying");
        // A claim adopted during the run counted a second attempt for one
        // run; give that one back.
        let retry = if run.adopted {
            Retry::at(at).refund()
        } else {
            Retry::at(at)
        };
        self.write(claim, Write::Fail(retry, error.to_string()))
            .await;
    }

    /// Renews the claims of the running jobs; stops a job whose claim was
    /// taken over or cancelled.
    async fn renew(&mut self) {
        if let Some(slots) = self.slots.as_mut() {
            slots.renew(self.worker.visibility).await;
        }
        let mut lost = Vec::new();
        for (id, run) in &self.running {
            match self
                .queues
                .heartbeat(&run.claim, self.worker.visibility)
                .await
            {
                Ok(_) => {}
                Err(error) if error.is_conflict() => lost.push(*id),
                Err(error) => {
                    tracing::warn!(job = %id, %error, "could not renew a job's claim");
                }
            }
        }
        for id in lost {
            if let Some(run) = self.running.remove(&id) {
                super::counters::bump(&self.worker.jobs.shared.counters.lost, 1);
                if let Some(sink) = self.sink() {
                    sink.increment(metrics::JOB_LEASE_LOST_TOTAL, &[run.name]);
                }
                tracing::warn!(job = %id, name = run.name, "lost the claim on a running job (cancelled, or taken over); stopping it");
                run.stop.cancel();
                run.abort.abort();
            }
        }
        self.trim_slots().await;
    }

    /// Stops the running jobs: signals them, waits up to the grace
    /// period, then puts the rest back on the queue.
    async fn drain(&mut self, beat: Duration) {
        self.stopping = true;
        for run in self.running.values() {
            run.stop.cancel();
        }
        let deadline = self.clock.mono() + self.worker.grace;
        while !self.running.is_empty() && self.clock.mono() < deadline {
            let wake = deadline.min(self.clock.mono() + beat);
            tokio::select! {
                Some(done) = self.tasks.join_next() => self.finish(done).await,
                () = self.clock.sleep_until(wake) => self.renew().await,
            }
        }
        let now = self.clock.wall();
        for (id, run) in std::mem::take(&mut self.running) {
            run.abort.abort();
            tracing::info!(job = %id, name = run.name, "job did not finish within the shutdown grace; it runs again later");
            self.write(&run.claim, Write::Release(Retry::at(now).refund()))
                .await;
        }
        self.tasks.shutdown().await;
        self.trim_slots().await;
    }

    /// Completes or releases `claim`, logging failures: the job then runs
    /// again once its claim lapses.
    async fn write(&self, claim: &ClaimedJob, write: Write) {
        let counters = &self.worker.jobs.shared.counters;
        let (result, counter, outcome) = match write {
            Write::Complete => (self.queues.complete(claim).await, &counters.done, "done"),
            Write::Expire => (
                self.queues.complete(claim).await,
                &counters.expired,
                "expired",
            ),
            Write::Release(retry) => (
                self.queues.release(claim, retry).await,
                &counters.snoozed,
                "snooze",
            ),
            Write::Fail(retry, error) => (
                self.queues.fail(claim, retry, &error).await,
                &counters.retried,
                "retry",
            ),
            Write::Bury(reason, error) => (
                self.queues.bury(claim, reason.as_str(), Some(&error)).await,
                &counters.dead,
                "dead",
            ),
        };
        let kind = self.kind_of(claim);
        match result {
            Ok(()) => {
                super::counters::bump(counter, 1);
                if let Some(sink) = self.sink() {
                    sink.increment(metrics::JOBS_FINISHED_TOTAL, &[kind, outcome]);
                }
            }
            Err(error) if error.is_conflict() => {
                super::counters::bump(&counters.lost, 1);
                if let Some(sink) = self.sink() {
                    sink.increment(metrics::JOBS_FINISHED_TOTAL, &[kind, "fenced"]);
                    sink.increment(metrics::JOB_LEASE_LOST_TOTAL, &[kind]);
                }
                tracing::debug!(job = %claim.id, "the job was cancelled or taken over while it ran");
            }
            Err(error) => {
                tracing::warn!(job = %claim.id, %error, "could not record a job's result; it runs again when its claim lapses");
            }
        }
    }
}

/// What to record for a claimed job.
enum Write {
    Complete,
    /// Complete without running: the job expired by its misfire policy.
    Expire,
    Release(Retry),
    /// Release after a failed attempt, recording the error.
    Fail(Retry, String),
    /// Move to the dead set, recording the last error.
    Bury(DeadReason, String),
}
