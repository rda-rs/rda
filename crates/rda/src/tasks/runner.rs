//! [`Runner`]: runs registered tasks on their schedules.

use std::fmt;
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::time::Duration;

use rda_base::metrics;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, JumpKind, Mono, Wall};
use rda_http::client::{Http, Priority};
use rda_rt::tokio::Cancellation;
use tokio::task::{JoinError, JoinSet};
use tracing::Instrument as _;

use super::ctx::Run;
use super::{CLOCK_SET_BACK, Entry, Overlap, TaskCtx, TaskHook, Tasks, Trigger};
use super::{TaskOccurrences, TaskScope};
use crate::error::Error;
use crate::interaction::background::OwnTracker;
use crate::interaction::ctx::States;
use crate::jobs::{JobHandler, Jobs};
use crate::store::Store;
use crate::unwind::CatchPanic;

/// The longest time between two repetitions of a failed run.
const LONGEST_RETRY_DELAY: Duration = Duration::from_secs(60 * 60);

/// How long a run takes at least before the log warns that it keeps the
/// task from running again; a schedule with a period gets three of them.
const LONG_RUN: Duration = Duration::from_secs(10 * 60);

/// The same for a task that follows the clock (cron), whose runs may be
/// long.
const LONG_WALL_RUN: Duration = Duration::from_secs(60 * 60);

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
/// # async fn demo(tasks: rda::tasks::Tasks, clock: std::sync::Arc<dyn rda::time::Clock>) {
/// let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
/// # let http: rda::http::client::Http = unimplemented!();
/// let runner = tokio::spawn(tasks.runner(clock, http).run(async move {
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
    pub(super) http: Http,
    pub(super) states: States,
    pub(super) grace: Duration,
    /// The set the tasks belong to, for its error handler.
    pub(super) tasks: Tasks,
}

impl Runner {
    pub(super) fn new(tasks: Tasks, clock: Arc<dyn Clock>, http: Http) -> Self {
        let grace = tasks.grace.unwrap_or(Duration::from_secs(5));
        Self {
            common: Common {
                tasks: tasks.clone(),
                clock,
                http,
                states: States::default(),
                grace,
            },
            tasks,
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
    /// [singleton](super::TaskScope::Singleton) tasks; without one they
    /// do not run (an error is logged). Processes that share a task's
    /// singleton must share the store.
    #[must_use]
    pub fn store(mut self, store: Store) -> Self {
        self.store = Some(store);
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
    /// [`shutdown_grace`](Self::shutdown_grace), and for what they started
    /// with [`TaskCtx::spawn`].
    ///
    /// It needs a tokio runtime: each run is a task of its own.
    pub async fn run(mut self, stop: impl Future<Output = ()>) {
        // Lets a run reach the controls of its tasks (`Context::tasks`)
        // when the runner was started by hand.
        if self.common.states.get::<Tasks>().is_err() {
            self.common.states.insert(self.tasks.clone());
        }
        let spawned = OwnTracker::of(&mut self.common.states);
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
                        "a cluster task runs as jobs, which need a store: give the client one \
                         with `ClientBuilder::store` (or the runner `Jobs` that have \
                         `tasks.occurrences()` registered, with `Runner::jobs`)"
                    );
                    continue;
                };
                loops.spawn(super::cluster::run(entry, common, stop, jobs.clone()));
                continue;
            }
            if entry.options.scope == TaskScope::Singleton {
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
        let clock = &*self.common.clock;
        let deadline = clock.mono().saturating_add(self.common.grace);
        root.cancel();
        spawned.cancel();
        while loops.join_next().await.is_some() {}
        spawned.shutdown(clock, deadline).await;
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
///
/// The task's control can pause it, ask for an extra run and change its
/// schedule meanwhile.
pub(super) async fn schedule(
    entry: &Entry,
    common: &Common,
    stop: &Cancellation,
    make: &MakeCtx<'_>,
) {
    let clock = &common.clock;
    let control = &entry.control;
    if control.is_finished() || control.is_spent(&entry.options) {
        return;
    }
    let (_active, mut signals) = control.enter();
    if let Some(before) = &entry.options.before {
        let ctx = make(Run::now(clock.wall()), stop.child());
        match hook(entry, common, Some(stop), before, ctx).await {
            Some(Ok(())) => {}
            // The stop (or a lost singleton lease) may have caused it: the
            // task may run here again.
            Some(Err(error)) if stop.is_cancelled() => {
                tracing::warn!(task = %entry.name, %error, "the task's `before` hook failed while the task was stopping");
                return;
            }
            Some(Err(error)) => {
                tracing::error!(task = %entry.name, %error, "the task's `before` hook failed; the task does not run in this process");
                control.finish();
                return;
            }
            // Stopped meanwhile.
            None => return,
        }
    }
    let mut requested = *signals.borrow();
    let mut trigger = control.trigger(&entry.options);
    let mut runs: JoinSet<()> = JoinSet::new();
    // A cron task's next tick is a wall-clock time; its monotonic
    // deadline is computed again after a clock jump.
    let mut wall_next = wall_after(&trigger, clock.wall());
    let to_mono =
        |at: Wall| clock.mono() + at.checked_duration_since(clock.wall()).unwrap_or_default();
    let mut next = match wall_next {
        Some(at) => Some(to_mono(at)),
        None if is_wall(&trigger) => None,
        None => Some(clock.mono() + entry.options.start_after),
    };
    let mut jumps = clock.subscribe_jumps();
    // The tick of a run waiting for the current one (`Overlap::Queue1`,
    // or a `run_now` during a run).
    let mut queued: Option<Mono> = None;
    // The last tick of a fixed-rate schedule, and since when a
    // fixed-delay task waits: what a new period counts from.
    let mut last_tick: Option<Mono> = None;
    let mut idle_since = clock.mono();
    let start = |runs: &mut JoinSet<()>, tick: Mono| {
        if control.is_spent(&entry.options) {
            return;
        }
        let running = control.count_run();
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
        let (http, tasks) = (common.http.clone(), common.tasks.clone());
        let (mut retries, mut delay) = (entry.options.retries, entry.options.retry_delay);
        let timeout = entry.options.timeout;
        runs.spawn(async move {
            let _running = running;
            if !jitter.is_zero() {
                tokio::select! {
                    () = clock.sleep(jitter) => {}
                    () = ctx.stopping() => return,
                }
            }
            // Each run is a trace of its own: nothing outside asked for it.
            let span = tracing::info_span!(
                parent: None,
                "task.run",
                task = &*name,
                outcome = tracing::field::Empty,
                otel.status_code = tracing::field::Empty,
                trace_id = tracing::field::Empty,
            );
            let trace = crate::traces::begin(&span, None);
            // A task is background work: its requests yield to event
            // handlers under contention unless they set a priority.
            let work = async {
                loop {
                    let (outcome, error) = match CatchPanic::call(|| {
                        limited(handler.run(ctx.clone()), timeout, &clock)
                    })
                    .await
                    {
                        Ok(Ok(())) => return "ok",
                        Ok(Err(error)) => ("error", error),
                        Err(panic) => (
                            "panic",
                            Error::internal(format!("the task run panicked{panic}")),
                        ),
                    };
                    if retries > 0 && !ctx.is_stopping() {
                        retries -= 1;
                        tracing::warn!(task = %name, %error, ?delay, "task run failed; trying again");
                        tokio::select! {
                            () = clock.sleep(delay) => {
                                delay = delay.saturating_mul(2).min(LONGEST_RETRY_DELAY);
                                continue;
                            }
                            () = ctx.stopping() => {}
                        }
                    }
                    tracing::error!(task = %name, %error, "task run failed");
                    tracing::Span::current().record("otel.status_code", "ERROR");
                    tasks.report_error(error, ctx).await;
                    return outcome;
                }
            };
            let run = Priority::Background.scope(work);
            let outcome = trace.scope(run).instrument(span.clone()).await;
            span.record("outcome", outcome);
            record_run(Some(&http), &name, outcome);
        });
    };
    let mut long = LongRun::default();
    loop {
        if runs.is_empty() && control.is_spent(&entry.options) {
            tracing::debug!(task = %entry.name, "the task made its count of runs");
            control.finish();
            break;
        }
        control.publish(&**clock, next, wall_next);
        let wake = next;
        let (period, fixed_delay) = shape(&trigger);
        // Runs beside each other do not wait for a long one.
        let alone = !runs.is_empty() && entry.options.overlap != Overlap::Allow;
        let long_at = long.next(
            alone.then(|| control.started()),
            clock.mono(),
            if is_wall(&trigger) {
                LONG_WALL_RUN
            } else {
                LONG_RUN.max(period.saturating_mul(3))
            },
        );
        tokio::select! {
            biased;
            () = stop.cancelled() => break,
            Some(done) = runs.join_next(), if !runs.is_empty() => {
                report(&entry.name, Some(&common.http), done);
                if let Some(tick) = queued.take_if(|_| runs.is_empty()) {
                    start(&mut runs, tick);
                } else if fixed_delay && runs.is_empty() {
                    idle_since = clock.mono();
                    next = Some(idle_since + period);
                }
            }
            Ok(()) = signals.changed() => {
                let requests = *signals.borrow_and_update();
                let changed = control.trigger(&entry.options);
                if changed != trigger {
                    trigger = changed;
                    let (period, fixed_delay) = shape(&trigger);
                    wall_next = wall_after(&trigger, clock.wall());
                    next = if is_wall(&trigger) {
                        wall_next.map(to_mono)
                    } else if fixed_delay {
                        runs.is_empty().then_some(idle_since + period)
                    } else {
                        let from = last_tick.unwrap_or_else(|| clock.mono());
                        Some((from + period).max(clock.mono()))
                    };
                }
                if requests != requested {
                    requested = requests;
                    let now = clock.mono();
                    if runs.is_empty() || entry.options.overlap == Overlap::Allow {
                        start(&mut runs, now);
                        if fixed_delay {
                            next = None;
                        }
                    } else {
                        queued.get_or_insert(now);
                    }
                }
            }
            Some(jump) = jumps.next(), if wall_next.is_some() => {
                let now = clock.wall();
                // Set far back, the clock was wrong before: the time that
                // was next by it would leave the task silent until then.
                let set_back = jump.kind == JumpKind::Backward && jump.by >= CLOCK_SET_BACK;
                if set_back {
                    tracing::warn!(task = %entry.name, by = ?jump.by, "the system clock was set back; counting the task's times from the new time");
                }
                // Times the jump stepped over are missed: skipped.
                if set_back || wall_next.is_some_and(|at| at < now) {
                    wall_next = wall_after(&trigger, now);
                }
                next = wall_next.map(to_mono);
            }
            () = sleep_until(clock, long_at), if long_at.is_some() => {
                let running_for = long.warned(clock.mono());
                tracing::warn!(
                    task = %entry.name,
                    ?running_for,
                    "a run of the task is still going, and no other starts before it ends; if it \
                     can hang, give the task a `timeout`"
                );
            }
            () = sleep_until(clock, wake), if wake.is_some() => {
                if let Some(at) = wall_next.filter(|at| clock.wall() < *at) {
                    // Woke before the time (the wall clock went back).
                    next = Some(to_mono(at));
                    continue;
                }
                let tick = wake.unwrap_or_else(|| clock.mono());
                let paused = control.is_paused();
                if fixed_delay {
                    if paused {
                        // Looks again a delay later.
                        idle_since = clock.mono();
                        next = Some(idle_since + period);
                    } else {
                        start(&mut runs, tick);
                        next = None;
                    }
                    continue;
                }
                last_tick = Some(tick);
                if paused {
                    tracing::debug!(task = %entry.name, "skipping a tick: the task is paused");
                } else {
                    if !runs.is_empty() {
                        crate::observe::count_with(
                            &common.http,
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
                            record_run(Some(&common.http), &entry.name, "skipped");
                        }
                    }
                }
                next = match wall_next {
                    // Times missed meanwhile are skipped, as with `every`.
                    Some(at) => {
                        wall_next = wall_after(&trigger, at.max(clock.wall()));
                        wall_next.map(to_mono)
                    }
                    None => Some(next_tick(tick, period, clock.mono())),
                };
            }
        }
    }
    finish(&entry.name, Some(&common.http), clock, common.grace, runs).await;
    if let Some(after) = &entry.options.after {
        // Not stopping: the hook may still do its clean-up, within the
        // grace period.
        let ctx = make(Run::now(clock.wall()), Cancellation::new());
        let outcome = hook(entry, common, None, after, ctx).await;
        if let Some(Err(error)) = outcome {
            tracing::error!(task = %entry.name, %error, "the task's `after` hook failed");
        }
    }
}

/// `work`, which is dropped and fails once it took longer than `limit`.
pub(super) fn limited(
    work: BoxFuture<'static, crate::error::Result>,
    limit: Option<Duration>,
    clock: &Arc<dyn Clock>,
) -> BoxFuture<'static, crate::error::Result> {
    let Some(limit) = limit else {
        return work;
    };
    let clock = Arc::clone(clock);
    Box::pin(async move {
        tokio::select! {
            biased;
            outcome = work => outcome,
            () = clock.sleep(limit) => Err(Error::timeout(limit)),
        }
    })
}

/// Watches for a run that keeps its task from running again.
#[derive(Default)]
pub(super) struct LongRun {
    /// The number of the run, when it was first seen, and after how long
    /// the next warning comes.
    watched: Option<(u64, Mono, Duration)>,
}

impl LongRun {
    /// When to warn about `run`, the run that is going (`None`: none is).
    /// The first warning comes after `patience`.
    pub(super) fn next(&mut self, run: Option<u64>, now: Mono, patience: Duration) -> Option<Mono> {
        let run = run?;
        let (_, since, after) = match self.watched {
            Some(watched) if watched.0 == run => watched,
            _ => *self.watched.insert((run, now, patience)),
        };
        Some(since.saturating_add(after))
    }

    /// How long the watched run has been going; the next warning comes
    /// after twice that time.
    pub(super) fn warned(&mut self, now: Mono) -> Duration {
        let Some((_, since, after)) = &mut self.watched else {
            return Duration::ZERO;
        };
        *after = after.saturating_mul(2);
        now.saturating_duration_since(*since)
    }
}

/// Runs `hook` of `entry` with `ctx` at background priority, until it
/// returns or, once `stop` fires (at once without a `stop`), for the grace
/// period; `None` when it did not finish in time. A panic is an error.
async fn hook(
    entry: &Entry,
    common: &Common,
    stop: Option<&Cancellation>,
    hook: &TaskHook,
    ctx: TaskCtx,
) -> Option<crate::error::Result> {
    let run = CatchPanic::call(|| hook.call(ctx));
    let run = async {
        run.await.unwrap_or_else(|panic| {
            Err(Error::internal(format!("the task's hook panicked{panic}")))
        })
    };
    let run = Priority::Background.scope(run);
    tokio::pin!(run);
    if let Some(stop) = stop {
        tokio::select! {
            outcome = &mut run => return Some(outcome),
            () = stop.cancelled() => {}
        }
    }
    tokio::select! {
        outcome = &mut run => Some(outcome),
        () = common.clock.sleep(common.grace) => {
            tracing::warn!(task = %entry.name, "the task's hook did not finish in time; dropping it");
            None
        }
    }
}

/// The period of a fixed-rate or fixed-delay schedule (1 millisecond for
/// cron, which has none), and whether it is fixed-delay.
fn shape(trigger: &Trigger) -> (Duration, bool) {
    let (period, fixed_delay) = match trigger {
        Trigger::Every(period) => (*period, false),
        Trigger::FixedDelay(delay) => (*delay, true),
        #[cfg(feature = "cron")]
        Trigger::Cron(_) => (Duration::ZERO, false),
    };
    (period.max(Duration::from_millis(1)), fixed_delay)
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
        Trigger::Cron(cron) => cron
            .next_after(after)
            .map(rda_model::timestamp::Timestamp::to_wall),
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
