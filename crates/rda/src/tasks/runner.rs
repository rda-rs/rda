//! [`Runner`]: runs registered tasks on their schedules.

use std::fmt;
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::time::Duration;

use rda_base::metrics;
use rda_base::time::{Clock, Mono, Wall};
use rda_http::client::{Http, Priority};
use rda_rt::tokio::Cancellation;
use tokio::task::{JoinError, JoinSet};

use super::ctx::Run;
use super::{Entry, Overlap, TaskCtx, Tasks, Trigger};
use super::{TaskOccurrences, TaskScope};
use crate::interaction::ctx::States;
use crate::jobs::{JobHandler, Jobs};
use crate::store::Store;

/// Runs the tasks of a [`Tasks`] on their schedules until it is stopped.
///
/// The client starts one when it has tasks
/// ([`ClientBuilder::tasks`](crate::client::ClientBuilder::tasks)); start
/// one yourself with [`run`](Self::run) elsewhere (a test, a process
/// without a gateway).
///
/// # Examples
///
/// ```no_run
/// # async fn demo(tasks: rda::tasks::Tasks, clock: std::sync::Arc<dyn rda_base::time::Clock>) {
/// let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
/// let runner = tokio::spawn(tasks.runner(clock).run(async move {
///     let _ = stopped.await;
/// }));
/// // ... later: stop the tasks and wait for running ones.
/// let _ = stop.send(());
/// runner.await.unwrap();
/// # }
/// ```
pub struct Runner {
    tasks: Tasks,
    common: Common,
    store: Option<Store>,
    jobs: Option<Jobs>,
}

/// What every task loop of a runner shares.
#[derive(Clone)]
pub(super) struct Common {
    pub(super) clock: Arc<dyn Clock>,
    pub(super) http: Option<Http>,
    pub(super) states: States,
    pub(super) grace: Duration,
}

impl Runner {
    pub(super) fn new(tasks: Tasks, clock: Arc<dyn Clock>) -> Self {
        Self {
            tasks,
            common: Common {
                clock,
                http: None,
                states: States::default(),
                grace: Duration::from_secs(5),
            },
            store: None,
            jobs: None,
        }
    }

    /// The jobs that run the occurrences of
    /// [cluster](super::TaskScope::Cluster) tasks, with
    /// [`Tasks::occurrences`] registered; without them cluster tasks do
    /// not run (an error is logged). Its store also holds singleton leases
    /// when the runner has no [`store`](Self::store).
    #[must_use]
    pub fn jobs(mut self, jobs: Jobs) -> Self {
        self.jobs = Some(jobs);
        self
    }

    /// The store that holds the leases of
    /// [singleton](super::TaskOptions::singleton) tasks; without one they
    /// do not run (an error is logged). Processes that share a task's
    /// singleton must share the store.
    #[must_use]
    pub fn store(mut self, store: Store) -> Self {
        self.store = Some(store);
        self
    }

    /// The REST client tasks reach with [`TaskCtx::http`].
    #[must_use]
    pub fn http(mut self, http: Http) -> Self {
        self.common.http = Some(http);
        self
    }

    /// How long running tasks may take to finish once the runner is told
    /// to stop (default 5 seconds). Runs still going then are dropped.
    #[must_use]
    pub fn shutdown_grace(mut self, grace: Duration) -> Self {
        self.common.grace = grace;
        self
    }

    /// The shared values tasks reach with [`TaskCtx::state`].
    pub(crate) fn states(mut self, states: States) -> Self {
        self.common.states = states;
        self
    }

    /// Runs the tasks until `stop` completes, then signals the running
    /// ones ([`TaskCtx::stopping`]) and waits for them within the
    /// [`shutdown_grace`](Self::shutdown_grace).
    ///
    /// It needs a tokio runtime: each run is a task of its own.
    pub async fn run(self, stop: impl Future<Output = ()>) {
        let root = Cancellation::new();
        let mut loops = JoinSet::new();
        // Identifies this runner as a lease holder.
        let owner: Arc<str> = format!(
            "rda-{:016x}",
            RandomState::new().hash_one(self.common.clock.mono())
        )
        .into();
        for entry in self.tasks.entries.iter() {
            let (entry, common, stop) = (Arc::clone(entry), self.common.clone(), root.child());
            if entry.options.scope == TaskScope::Cluster {
                let jobs = self
                    .jobs
                    .as_ref()
                    .filter(|jobs| jobs.is_registered(TaskOccurrences::NAME));
                let Some(jobs) = jobs else {
                    tracing::error!(
                        task = %entry.name,
                        "a cluster task runs as jobs; register `tasks.occurrences()` on the bot's \
                         `Jobs` and give them to the client with `ClientBuilder::jobs` \
                         (or the runner with `Runner::jobs`)"
                    );
                    continue;
                };
                loops.spawn(super::cluster::run(entry, common, stop, jobs.clone()));
                continue;
            }
            if entry.options.singleton {
                let store = self.store.as_ref().or(self.jobs.as_ref().map(Jobs::store));
                let Some(store) = store else {
                    tracing::error!(
                        task = %entry.name,
                        "a singleton task needs a store for its lease; give the client one \
                         with `ClientBuilder::store` (or the runner with `Runner::store`)"
                    );
                    continue;
                };
                let (leases, owner) = (Arc::clone(store.leases()), Arc::clone(&owner));
                loops.spawn(super::singleton::run(entry, common, stop, leases, owner));
                continue;
            }
            loops.spawn(async move {
                let make = |run, stop| plain_ctx(&entry, &common, run, stop);
                schedule(&entry, &common, &stop, &make).await;
            });
        }
        stop.await;
        root.cancel();
        while loops.join_next().await.is_some() {}
    }
}

impl fmt::Debug for Runner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runner")
            .field("tasks", &self.tasks)
            .field("shutdown_grace", &self.common.grace)
            .finish_non_exhaustive()
    }
}

/// The context of a run of a task without lease or occurrence.
fn plain_ctx(entry: &Entry, common: &Common, run: Run, stop: Cancellation) -> TaskCtx {
    TaskCtx::new(
        Arc::clone(&entry.name),
        run,
        stop,
        common.http.clone(),
        common.states.clone(),
        None,
        Arc::clone(&common.clock),
    )
}

/// Makes the context of one run; `stop` fires when the run should end.
pub(super) type MakeCtx<'a> = dyn Fn(Run, Cancellation) -> TaskCtx + Send + Sync + 'a;

/// Runs `entry` on its schedule in this process until `stop` fires, then
/// lets the running runs finish within the grace period.
pub(super) async fn schedule(
    entry: &Entry,
    common: &Common,
    stop: &Cancellation,
    make: &MakeCtx<'_>,
) {
    let clock = &common.clock;
    let trigger = &entry.options.trigger;
    let (period, fixed_delay) = match trigger {
        Trigger::Every(period) => (*period, false),
        Trigger::FixedDelay(delay) => (*delay, true),
        #[cfg(feature = "cron")]
        Trigger::Cron(_) => (Duration::ZERO, false),
    };
    let period = period.max(Duration::from_millis(1));
    let mut runs: JoinSet<()> = JoinSet::new();
    // A cron task's next tick is a wall-clock time; its monotonic
    // deadline is computed again after a clock jump.
    let mut wall_next = wall_after(trigger, clock.wall());
    let to_mono =
        |at: Wall| clock.mono() + at.checked_duration_since(clock.wall()).unwrap_or_default();
    let mut next = match wall_next {
        Some(at) => Some(to_mono(at)),
        None if is_wall(trigger) => None,
        None => Some(clock.mono() + entry.options.start_after),
    };
    let mut jumps = clock.subscribe_jumps();
    // The tick of a run waiting for the current one (`Overlap::Queue1`).
    let mut queued: Option<Mono> = None;
    let start = |runs: &mut JoinSet<()>, tick: Mono| {
        let late_by = clock.mono().saturating_duration_since(tick);
        let run = Run {
            scheduled_for: clock.wall().saturating_sub(late_by),
            late_by,
            missed: 0,
        };
        let ctx = make(run, stop.child());
        let handler = Arc::clone(&entry.handler);
        let (clock, jitter) = (Arc::clone(clock), jitter(entry.options.jitter, tick));
        let name = Arc::clone(&entry.name);
        let http = common.http.clone();
        runs.spawn(async move {
            if !jitter.is_zero() {
                tokio::select! {
                    () = clock.sleep(jitter) => {}
                    () = ctx.stopping() => return,
                }
            }
            // A task is background work: its requests yield to event
            // handlers under contention unless they set a priority.
            let outcome = match Priority::Background.scope(handler.run(ctx)).await {
                Ok(()) => "ok",
                Err(error) => {
                    tracing::error!(task = %name, %error, "task run failed");
                    "error"
                }
            };
            record_run(http.as_ref(), &name, outcome);
        });
    };
    loop {
        let wake = next;
        tokio::select! {
            biased;
            () = stop.cancelled() => break,
            Some(done) = runs.join_next(), if !runs.is_empty() => {
                report(&entry.name, common.http.as_ref(), done);
                if fixed_delay {
                    next = Some(clock.mono() + period);
                } else if let Some(tick) = queued.take_if(|_| runs.is_empty()) {
                    start(&mut runs, tick);
                }
            }
            Some(_) = jumps.next(), if wall_next.is_some() => {
                // Times the jump stepped over are missed: skipped.
                let now = clock.wall();
                if wall_next.is_some_and(|at| at < now) {
                    wall_next = wall_after(trigger, now);
                }
                next = wall_next.map(to_mono);
            }
            () = sleep_until(clock, wake), if wake.is_some() => {
                if let Some(at) = wall_next.filter(|at| clock.wall() < *at) {
                    // Woke before the time (the wall clock went back).
                    next = Some(to_mono(at));
                    continue;
                }
                let tick = wake.unwrap_or_else(|| clock.mono());
                if fixed_delay {
                    start(&mut runs, tick);
                    next = None;
                    continue;
                }
                if !runs.is_empty()
                    && let Some(http) = &common.http
                {
                    crate::observe::count_with(
                        http,
                        metrics::TASK_OVERRUNS_TOTAL,
                        &[&entry.name],
                    );
                }
                match entry.options.overlap {
                    _ if runs.is_empty() => start(&mut runs, tick),
                    Overlap::Allow => start(&mut runs, tick),
                    Overlap::Queue1 => {
                        queued.get_or_insert(tick);
                    }
                    _ => {
                        tracing::debug!(task = %entry.name, "skipping a tick: the last run is still going");
                        record_run(common.http.as_ref(), &entry.name, "skipped");
                    }
                }
                next = match wall_next {
                    // Times missed meanwhile are skipped, as with `every`.
                    Some(at) => {
                        wall_next = wall_after(trigger, at.max(clock.wall()));
                        wall_next.map(to_mono)
                    }
                    None => Some(next_tick(tick, period, clock.mono())),
                };
            }
        }
    }
    finish(&entry.name, common.http.as_ref(), clock, common.grace, runs).await;
}

/// Counts a run of the task `name` with `outcome` (`ok`, `error`,
/// `panic` or `skipped`).
fn record_run(http: Option<&Http>, name: &str, outcome: &str) {
    if let Some(http) = http {
        crate::observe::count_with(http, metrics::TASK_RUNS_TOTAL, &[name, outcome]);
    }
}

/// The next tick after `after` of a schedule given in wall-clock times
/// (cron), `None` for other schedules.
fn wall_after(trigger: &Trigger, after: Wall) -> Option<Wall> {
    match trigger {
        #[cfg(feature = "cron")]
        Trigger::Cron(cron) => cron.next_after(after),
        _ => {
            let _ = after;
            None
        }
    }
}

/// Whether the schedule is given in wall-clock times (cron).
fn is_wall(trigger: &Trigger) -> bool {
    match trigger {
        #[cfg(feature = "cron")]
        Trigger::Cron(_) => true,
        _ => false,
    }
}

/// The first tick after `tick` (a period later) that is not before `now`:
/// ticks missed during a stall are skipped, not caught up.
fn next_tick(tick: Mono, period: Duration, now: Mono) -> Mono {
    let next = tick + period;
    let behind = now.saturating_duration_since(next);
    if behind.is_zero() {
        return next;
    }
    let skipped = behind.as_nanos() / period.as_nanos() + 1;
    let skip = period.saturating_mul(u32::try_from(skipped).unwrap_or(u32::MAX));
    next + skip
}

/// Sleeps until `wake`, or forever without one.
async fn sleep_until(clock: &Arc<dyn Clock>, wake: Option<Mono>) {
    match wake {
        Some(wake) => clock.sleep_until(wake).await,
        None => std::future::pending().await,
    }
}

/// Logs and counts a run that panicked.
pub(super) fn report(name: &str, http: Option<&Http>, done: Result<(), JoinError>) {
    if let Err(error) = done
        && error.is_panic()
    {
        tracing::error!(task = %name, "task run panicked");
        record_run(http, name, "panic");
    }
}

/// Waits for the running runs of a stopping task within `grace`, then
/// drops the rest.
pub(super) async fn finish(
    name: &str,
    http: Option<&Http>,
    clock: &Arc<dyn Clock>,
    grace: Duration,
    mut runs: JoinSet<()>,
) {
    let deadline = clock.sleep(grace);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            done = runs.join_next() => match done {
                Some(done) => report(name, http, done),
                None => return,
            },
            () = &mut deadline => {
                tracing::warn!(task = %name, runs = runs.len(), "task runs did not stop in time; dropping them");
                runs.abort_all();
                return;
            }
        }
    }
}

/// A random delay up to `max`; `seed` varies it between runs.
pub(super) fn jitter(max: Duration, seed: impl std::hash::Hash) -> Duration {
    if max.is_zero() {
        return Duration::ZERO;
    }
    let millis = u64::try_from(max.as_millis()).unwrap_or(u64::MAX);
    Duration::from_millis(RandomState::new().hash_one(seed) % millis.saturating_add(1))
}
