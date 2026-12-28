//! Recurring tasks: work that runs on a schedule while the bot runs.
//!
//! A task is a [`TaskHandler`]: a name, [`TaskOptions`] that say when it
//! runs, and an async function. The [`task`](crate::task) attribute writes
//! one from a function; [`Tasks::add`] takes a closure:
//!
//! ```
//! use rda::prelude::*;
//! use rda::tasks::{TaskCtx, TaskOptions, Tasks};
//!
//! let tasks = Tasks::new().add("status", TaskOptions::every(mins(5)), async |ctx: TaskCtx| {
//!     println!("{} is still running", ctx.name());
//!     Ok(())
//! });
//! # let _ = tasks;
//! ```
//!
//! Give the tasks to the client with
//! [`ClientBuilder::tasks`](crate::client::ClientBuilder::tasks); they
//! start with the client and stop at shutdown. Without a client, run them
//! with [`Tasks::runner`].
//!
//! # Timing
//!
//! - [`TaskOptions::every`] runs at a **fixed rate**: at the start, then
//!   every period after it (`start + k · period`), whatever a run takes.
//!   Ticks missed while the process was stalled are skipped, not caught
//!   up. [`start_after`](TaskOptions::start_after) delays the first run.
//! - [`TaskOptions::fixed_delay`] waits the period *after* each run
//!   finishes, so runs never overlap.
//! - [`TaskOptions::cron`] (feature `cron`) runs at the times a cron
//!   pattern matches in an IANA time zone, with daylight saving time
//!   handled as people expect (see [`Cron`]).
//! - When a fixed-rate run is still going at the next tick, the
//!   [`Overlap`] policy decides: skip the tick (the default), run once
//!   more when the current run ends, or start a second run alongside.
//! - [`jitter`](TaskOptions::jitter) delays each run by a random time up
//!   to the given duration, so many bots (or processes) do not all run at
//!   the same moment.
//!
//! All times come from the client's clock, so tests drive tasks with a
//! test clock.
//!
//! # Singletons
//!
//! A bot that runs in several processes runs every task in each of them.
//! For work that must happen in one place only (polling a feed and
//! posting new items, a long-lived connection to another service), make
//! the task a [singleton](TaskScope::Singleton): it runs only in the
//! process that holds its *lease* in the bot's [`Store`](crate::store::Store),
//! which the runner needs then ([`Runner::store`]; the client gives it
//! the store of [`ClientBuilder::store`](crate::client::ClientBuilder::store)).
//!
//! The holder renews the lease every third of its
//! [TTL](TaskOptions::lease_ttl); the other processes try to take it every
//! half TTL, with jitter, and one of them takes over within about a TTL
//! when the holder stops or crashes. At shutdown the holder gives the
//! lease up at once. A holder that cannot renew (the store is
//! unreachable, another process took the lease after a long pause) stops
//! its runs: [`TaskCtx::stopping`] completes and [`TaskCtx::guard`] fails
//! with [`TaskStopped::LeaseLost`]. It stops on its own once 60% of the
//! TTL passed without a renewal, before another process can take over.
//!
//! The store guarantees one holder *at a time*, not that two runs never
//! overlap in real time: a process that was frozen (a suspend, a long
//! garbage-collection pause of the machine) may still be in the middle
//! of a run when it wakes up after its lease passed to another process.
//! Call [`TaskCtx::guard`] before each side effect; it fails when the lease
//! was not renewed for 60% of its time, and asks the store when the clock
//! jumped. Writes to your own storage can carry [`TaskCtx::fence`], a
//! number that grows with every new holder, so a write from an old
//! holder can be recognised and rejected.
//!
//! # Cluster tasks
//!
//! A task with [`TaskScope::Cluster`] runs once per occurrence across all
//! the processes that share the bot's store, whichever of them is free:
//! a weekly report, an hourly sync with another service. Its schedule is
//! tied to the clock, not to the start of a process: `every(hours(1))`
//! runs at every full hour (multiples of the period since the Unix
//! epoch, in the store's time), so every process agrees on the
//! occurrences; a [cron] schedule works as well. A
//! `fixed_delay` schedule cannot be a cluster task.
//!
//! Each process watches the schedule; when an occurrence is due, the
//! first process to record it in the store enqueues it as a job, and any
//! [job worker](crate::jobs::Worker) runs it. The client registers that
//! job by itself, so the bot only needs a store:
//!
//! ```
//! use rda::client::Client;
//! use rda::prelude::*;
//! use rda::store::Store;
//! use rda::tasks::{TaskScope, TaskCtx, TaskOptions, Tasks};
//!
//! # fn demo(store: Store) {
//! let tasks = Tasks::new().add(
//!     "hourly-sync",
//!     TaskOptions::every(hours(1)).scope(TaskScope::Cluster),
//!     async |ctx: TaskCtx| Ok(()),
//! );
//! let client = Client::builder(Token::new("token").unwrap())
//!     .store(store)
//!     .tasks(tasks);
//! # let _ = client;
//! # }
//! ```
//!
//! With a [`Runner`] or a [`Worker`](crate::jobs::Worker) of your own,
//! register [`Tasks::occurrences`] on their [`Jobs`](crate::jobs::Jobs).
//!
//! Each occurrence is scheduled exactly once and runs at least once: as a
//! job, it is retried (three attempts) when a run fails or its process
//! dies, so make it safe to repeat. Occurrences missed while no process
//! ran are handled by the task's [`TaskMisfire`] policy when a process starts
//! again; [`TaskCtx::scheduled_for`], [`late_by`](TaskCtx::late_by) and
//! [`missed`](TaskCtx::missed) tell a run which occurrence it is. A run
//! may take up to an hour. Two occurrences can overlap when a run takes
//! longer than the period.
//!
//! # Control and hooks
//!
//! [`Tasks::get`] and [`Tasks::of`] return a [`TaskControl`] that pauses,
//! resumes, triggers or reschedules a task while it runs (in this
//! process; see its docs for singletons and cluster tasks).
//! [`count`](TaskOptions::count) stops a task after some runs, and
//! [`before`](TaskOptions::before) and [`after`](TaskOptions::after) run
//! once before its first run and after its last one.
//!
//! # Errors
//!
//! An error returned by a run, or a panic, is logged with the task's name;
//! the task runs again at its next tick. [`retry`](TaskOptions::retry)
//! repeats a failed run sooner, and [`Tasks::on_error`] is told about every
//! run that failed for good, for example to post it in a log channel.
//!
//! # Tracing
//!
//! Every run of a plain or [singleton](TaskScope::Singleton) task is a
//! `task.run` span that starts a trace of its own (nothing outside asked
//! for the run), recording the task's name (`task`), its own `trace_id`
//! and its `outcome` (`ok`, or `error` or `panic` with the span status
//! `ERROR`). The
//! run's log lines and REST requests carry that trace. An occurrence of
//! a cluster task runs as a job, so its trace starts with the job's
//! `job.run` span (see [`jobs`](crate::jobs#tracing)), with a `task.run`
//! span inside.
//!
//! # Shutdown
//!
//! When the runner stops, no new runs start, and running ones are told so
//! through [`TaskCtx::stopping`] (and [`TaskCtx::guard`] returns an
//! error). They get a [grace period](Runner::shutdown_grace) (5 seconds by
//! default) to finish; runs still going then are dropped.
//!
#![cfg_attr(
    not(feature = "cron"),
    doc = "[`TaskOptions::cron`]: crate#feature-flags"
)]
//!
#![cfg_attr(not(feature = "cron"), doc = "[`Cron`]: crate#feature-flags")]
#![cfg_attr(feature = "cron", doc = "[cron]: TaskOptions::cron")]
#![cfg_attr(not(feature = "cron"), doc = "[cron]: crate#feature-flags")]

mod cluster;
mod control;
#[cfg(feature = "cron")]
mod cron;
mod ctx;
mod runner;
mod singleton;
#[cfg(feature = "cron")]
mod zone;

use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::BoxFuture;

pub use self::cluster::TaskOccurrences;
pub use self::control::{TaskControl, TaskControlError, TaskHook};
#[cfg(feature = "cron")]
pub use self::cron::{Cron, CronError};
pub use self::ctx::{TaskCtx, TaskStopped};
pub use self::runner::Runner;
#[cfg(feature = "cron")]
pub use self::zone::{LocalTime, TimeZone, UnknownTimeZone, Weekday};
use crate::error::{Error, Result};
use crate::unwind::CatchPanic;

/// A recurring task: its name, when it runs and what it does. Usually
/// written by the [`task`](crate::task) attribute; see the
/// [module docs](self).
///
/// Implement it by hand on a type that holds data:
///
/// ```
/// use rda::prelude::*;
/// use rda::tasks::{TaskCtx, TaskHandler, TaskOptions};
/// use rda_base::rt::BoxFuture;
///
/// struct Prune {
///     days: u32,
/// }
///
/// impl TaskHandler for Prune {
///     const NAME: &'static str = "prune";
///
///     fn options(&self) -> TaskOptions {
///         TaskOptions::every(hours(6))
///     }
///
///     fn run(&self, _ctx: TaskCtx) -> BoxFuture<'static, rda::Result> {
///         let days = self.days;
///         Box::pin(async move {
///             let _ = days;
///             Ok(())
///         })
///     }
/// }
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a task",
    label = "expected a `#[task(..)]` function",
    note = "put `#[task(..)]` on the function; several tasks go in as a tuple of up to 16, and tuples nest"
)]
pub trait TaskHandler: Send + Sync + 'static {
    /// The task's name, unique among the bot's tasks: 1 to 64 ASCII
    /// letters, digits, `_`, `-`, `.` or `:`. It appears in logs and names
    /// the task's shared state in the store.
    const NAME: &'static str;

    /// When the task runs.
    fn options(&self) -> TaskOptions;

    /// Runs the task once.
    fn run(&self, ctx: TaskCtx) -> BoxFuture<'static, Result>;
}

/// When a task runs; see [`TaskOptions`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Trigger {
    /// At a fixed rate: at the start and then every period after it.
    Every(Duration),
    /// The period after each run finishes.
    FixedDelay(Duration),
    /// At the times a cron pattern matches (feature `cron`).
    #[cfg(feature = "cron")]
    Cron(Cron),
}

/// What a fixed-rate task does when a run is still going at its next
/// tick.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Overlap {
    /// Skips the tick (the default): at most one run at a time, and a run
    /// that takes longer than the period makes the task miss ticks.
    #[default]
    Skip,
    /// Runs once more as soon as the current run ends, however many ticks
    /// passed meanwhile: at most one run at a time, none lost entirely.
    Queue1,
    /// Starts another run alongside: runs may overlap.
    Allow,
}

/// Where a task runs when the bot runs in several processes.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TaskScope {
    /// In every process, on its own schedule (the default).
    #[default]
    Process,
    /// In one process at a time: the one that holds the task's lease in the
    /// store; see [singletons](self#singletons).
    Singleton,
    /// Once per occurrence across all processes that share the store; see
    /// [cluster tasks](self#cluster-tasks).
    Cluster,
}

/// What a [cluster](TaskScope::Cluster) task does with occurrences that were
/// missed because no process ran (an outage, a deploy at the wrong
/// moment). An occurrence counts as missed when it is found more than a
/// minute after its time.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TaskMisfire {
    /// Runs once for all of them (the default); [`TaskCtx::missed`] says
    /// how many runs it stands in for. For aggregating work: statistics,
    /// cleanups.
    #[default]
    Coalesce,
    /// Drops them: the task runs at its next occurrence. For work that
    /// makes no sense late, like a "good morning" post.
    Skip,
    /// Runs each of the newest `max` missed occurrences (1 to 1000), the
    /// others are dropped. For work where each occurrence counts.
    FireAll {
        /// How many missed occurrences to run at most.
        max: u32,
    },
}

/// How and when a task runs.
///
/// # Examples
///
/// ```
/// use rda::prelude::*;
/// use rda::tasks::{Overlap, TaskOptions};
///
/// let options = TaskOptions::every(mins(10))
///     .start_after(secs(30))
///     .jitter(secs(5))
///     .overlap(Overlap::Queue1);
/// assert_eq!(options.jitter, secs(5));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TaskOptions {
    /// When the task runs.
    pub trigger: Trigger,
    /// How long after the start the first run of a fixed-rate or
    /// fixed-delay task comes. Default: at once.
    pub start_after: Duration,
    /// What a fixed-rate task does when a run is still going at its next
    /// tick. Default [`Overlap::Skip`].
    pub overlap: Overlap,
    /// The longest random delay added before each run. Default none.
    pub jitter: Duration,
    /// Where the task runs when the bot runs in several processes: in every
    /// one, in one at a time or once across them. Default
    /// [`TaskScope::Process`].
    pub scope: TaskScope,
    /// How long a [singleton](TaskScope::Singleton)'s lease lasts without being
    /// renewed (default 15 seconds, at least 3). It is renewed every third
    /// of that; it bounds how long a crashed holder blocks the task.
    pub lease_ttl: Duration,
    /// What a [cluster](TaskScope::Cluster) task does with missed
    /// occurrences. Default [`TaskMisfire::Coalesce`].
    pub misfire: TaskMisfire,
    /// How many runs the task makes in this process before it stops for
    /// good (at least 1), [`run_now`](TaskControl::run_now) runs
    /// included. Default `None`: no limit. Not for cluster tasks.
    pub count: Option<u64>,
    /// How many times a failed run is repeated before it counts as failed;
    /// see [`retry`](Self::retry). Default 0. Not for cluster tasks.
    pub retries: u32,
    /// How long after a failed run the first repetition comes; the time
    /// doubles after each one. Default none.
    pub retry_delay: Duration,
    /// How long one run may take; see [`timeout`](Self::timeout). Default
    /// `None`: no limit (one hour for a [cluster](TaskScope::Cluster)
    /// task).
    pub timeout: Option<Duration>,
    /// What runs once before the task's first run in this process; see
    /// [`before`](Self::before).
    pub before: Option<TaskHook>,
    /// What runs once after the task's last run in this process; see
    /// [`after`](Self::after).
    pub after: Option<TaskHook>,
}

impl TaskOptions {
    /// Runs at a fixed rate: at the start, then every `period` (at least
    /// 1 millisecond).
    pub const fn every(period: Duration) -> Self {
        Self::with(Trigger::Every(period))
    }

    /// Runs at the start, then `delay` after each run finishes.
    pub const fn fixed_delay(delay: Duration) -> Self {
        Self::with(Trigger::FixedDelay(delay))
    }

    /// Runs at the times `cron` matches (feature `cron`). Missed times
    /// are skipped like the ticks of [`every`](Self::every), and the
    /// [`Overlap`] policy applies.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::tasks::{Cron, TaskScope, TaskOptions};
    ///
    /// // Weekdays at 09:00 in Berlin, once across all processes.
    /// let options = TaskOptions::cron(Cron::new("0 9 * * MON-FRI", "Europe/Berlin")?)
    ///     .scope(TaskScope::Cluster);
    /// # let _ = options;
    /// # Ok::<(), rda::tasks::CronError>(())
    /// ```
    #[cfg(feature = "cron")]
    pub const fn cron(cron: Cron) -> Self {
        Self::with(Trigger::Cron(cron))
    }

    const fn with(trigger: Trigger) -> Self {
        Self {
            trigger,
            start_after: Duration::ZERO,
            overlap: Overlap::Skip,
            jitter: Duration::ZERO,
            scope: TaskScope::Process,
            lease_ttl: LEASE_TTL,
            misfire: TaskMisfire::Coalesce,
            count: None,
            retries: 0,
            retry_delay: Duration::ZERO,
            timeout: None,
            before: None,
            after: None,
        }
    }

    /// Sets [`start_after`](Self::start_after).
    #[must_use]
    pub const fn start_after(mut self, delay: Duration) -> Self {
        self.start_after = delay;
        self
    }

    /// Sets [`overlap`](Self::overlap).
    #[must_use]
    pub const fn overlap(mut self, overlap: Overlap) -> Self {
        self.overlap = overlap;
        self
    }

    /// Sets [`jitter`](Self::jitter).
    #[must_use]
    pub const fn jitter(mut self, jitter: Duration) -> Self {
        self.jitter = jitter;
        self
    }

    /// Sets [`lease_ttl`](Self::lease_ttl) (at least 3 seconds).
    #[must_use]
    pub fn lease_ttl(mut self, ttl: Duration) -> Self {
        self.lease_ttl = ttl.max(Duration::from_secs(3));
        self
    }

    /// Sets [`scope`](Self::scope).
    #[must_use]
    pub const fn scope(mut self, scope: TaskScope) -> Self {
        self.scope = scope;
        self
    }

    /// Sets [`misfire`](Self::misfire).
    #[must_use]
    pub const fn misfire(mut self, misfire: TaskMisfire) -> Self {
        self.misfire = misfire;
        self
    }

    /// Sets [`count`](Self::count): the task stops after `runs` runs in
    /// this process (and its [`after`](Self::after) hook runs).
    #[must_use]
    pub const fn count(mut self, runs: u64) -> Self {
        self.count = Some(runs);
        self
    }

    /// Runs `hook` once before the task's first run in this process: to
    /// warm a cache up, or to wait until something the task needs is
    /// ready, such as the bot itself (`ctx.ready().await`). The schedule starts when it returns (a `start_after` delay
    /// counts from then). A [singleton](TaskScope::Singleton) runs it each time
    /// this process takes the lease.
    ///
    /// When the hook fails, the error is logged and the task does not run
    /// in this process until it restarts ([`TaskControl::is_finished`]);
    /// the [`after`](Self::after) hook does not run then. At shutdown the
    /// hook is told to stop through [`TaskCtx::stopping`] and gets the
    /// runner's [grace period](Runner::shutdown_grace).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    /// use rda::tasks::{TaskCtx, TaskOptions};
    ///
    /// let options = TaskOptions::every(mins(5))
    ///     .before(async |ctx: TaskCtx| {
    ///         println!("{} starts", ctx.name());
    ///         Ok(())
    ///     })
    ///     .after(async |ctx: TaskCtx| {
    ///         println!("{} stopped", ctx.name());
    ///         Ok(())
    ///     })
    ///     .count(10);
    /// # let _ = options;
    /// ```
    #[must_use]
    pub fn before<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn(TaskCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.before = Some(TaskHook::new(hook));
        self
    }

    /// Repeats a run that failed (an error or a panic) up to `retries`
    /// times: the first time after `delay`, then after twice the time of
    /// the attempt before, at most an hour.
    ///
    /// The repetitions belong to the run: the [`Overlap`] policy sees one
    /// long run, and [`count`](Self::count) counts it once. They stop when
    /// the task should stop. Only the last failure is logged as an error
    /// and reaches [`Tasks::on_error`]. The function starts over each
    /// time, so make its work safe to repeat.
    ///
    /// Not for [cluster](TaskScope::Cluster) tasks, whose occurrences are
    /// jobs with three attempts already.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    /// use rda::tasks::TaskOptions;
    ///
    /// // After 5, 10 and 20 seconds.
    /// let options = TaskOptions::every(hours(1)).retry(3, secs(5));
    /// assert_eq!(options.retries, 3);
    /// ```
    #[must_use]
    pub const fn retry(mut self, retries: u32, delay: Duration) -> Self {
        self.retries = retries;
        self.retry_delay = delay;
        self
    }

    /// Ends a run that takes longer than `limit`: it is dropped at its next
    /// `.await` and counts as failed with
    /// [`ErrorKind::HandlerTimeout`](crate::error::ErrorKind::HandlerTimeout),
    /// so [`retry`](Self::retry) and [`Tasks::on_error`] apply. Each
    /// repetition has the whole time again.
    ///
    /// Without a limit, a run that hangs, for example on a request to a
    /// service that never answers, stops the task: with the default
    /// [`overlap`](Self::overlap) no later run starts. RDA only warns in the
    /// log then, as it cannot know how long a run is meant to take.
    ///
    /// An occurrence of a [cluster](TaskScope::Cluster) task never runs
    /// longer than an hour, also with a longer limit.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    /// use rda::tasks::TaskOptions;
    ///
    /// let options = TaskOptions::every(mins(5)).timeout(mins(2));
    /// assert_eq!(options.timeout, Some(mins(2)));
    /// ```
    #[must_use]
    pub const fn timeout(mut self, limit: Duration) -> Self {
        self.timeout = Some(limit);
        self
    }

    /// Runs `hook` once after the task's last run in this process, when
    /// the runs that were going on have ended: at shutdown, after its
    /// [`count`](Self::count) of runs, and for a
    /// [singleton](TaskScope::Singleton) when this process loses or gives up
    /// the lease. It gets the runner's
    /// [grace period](Runner::shutdown_grace) to finish, and its context
    /// is not stopping (a singleton that lost its lease still fails
    /// [`TaskCtx::guard`]). An error is logged.
    #[must_use]
    pub fn after<F, Fut>(mut self, hook: F) -> Self
    where
        F: Fn(TaskCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.after = Some(TaskHook::new(hook));
        self
    }

    /// Why the options cannot work, if they cannot.
    fn problem(&self) -> Option<&'static str> {
        if self.count == Some(0) {
            return Some("its count is zero; a task runs at least once");
        }
        if self.scope == TaskScope::Cluster
            && (self.count.is_some()
                || self.before.is_some()
                || self.after.is_some()
                || self.retries > 0)
        {
            return Some(
                "a cluster task runs as separate jobs across processes: `count`, `retry`, \
                 `before` and `after` do not apply",
            );
        }
        self.schedule_problem()
    }

    /// Why the schedule cannot work, if it cannot.
    fn schedule_problem(&self) -> Option<&'static str> {
        if self.scope == TaskScope::Cluster {
            match self.trigger {
                Trigger::FixedDelay(_) => {
                    return Some(
                        "a cluster task needs a fixed schedule (`every` or a cron pattern), \
                         not `fixed_delay`",
                    );
                }
                _ if self.overlap != Overlap::Skip || !self.start_after.is_zero() => {
                    return Some(
                        "a cluster task follows the clock: `overlap` and `start_after` do not apply",
                    );
                }
                _ => {}
            }
        }
        match &self.trigger {
            Trigger::Every(period) | Trigger::FixedDelay(period) if period.is_zero() => {
                Some("its period is zero")
            }
            Trigger::FixedDelay(_) if self.overlap != Overlap::Skip => {
                Some("a fixed-delay task never overlaps; remove the overlap policy")
            }
            _ => None,
        }
    }
}

/// From how far back the system clock has to be set for tasks to count
/// their times anew: after a smaller step they wait for the time that was
/// next, so ordinary corrections repeat no run.
const CLOCK_SET_BACK: Duration = Duration::from_secs(5 * 60);

/// The default [`TaskOptions::lease_ttl`]: renewed every 5 seconds.
const LEASE_TTL: Duration = Duration::from_secs(15);

/// A registered task with its handler type erased.
trait Erased: Send + Sync {
    fn run(&self, ctx: TaskCtx) -> BoxFuture<'static, Result>;
}

impl<T: TaskHandler> Erased for T {
    fn run(&self, ctx: TaskCtx) -> BoxFuture<'static, Result> {
        TaskHandler::run(self, ctx)
    }
}

/// A task given as a closure to [`Tasks::add`].
struct FnTask<F>(F);

impl<F, Fut> Erased for FnTask<F>
where
    F: Fn(TaskCtx) -> Fut + Send + Sync,
    Fut: Future<Output = Result> + Send + 'static,
{
    fn run(&self, ctx: TaskCtx) -> BoxFuture<'static, Result> {
        Box::pin((self.0)(ctx))
    }
}

/// One registered task.
struct Entry {
    name: Arc<str>,
    options: TaskOptions,
    handler: Arc<dyn Erased>,
    control: Arc<control::Control>,
    /// The handler of the plugin's registry, told about failed runs of this
    /// task instead of the bot's ([`Tasks::on_error`]).
    on_error: Option<OnError>,
}

/// Recurring tasks to give the client
/// ([`ClientBuilder::tasks`](crate::client::ClientBuilder::tasks)): one
/// [`task`](crate::task) function, a tuple of up to 16 (tuples nest, so
/// `((a, b), c)` works for more), or a [`Tasks`] registry.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a task",
    label = "expected a `#[task(..)]` function",
    note = "put `#[task(..)]` on the function; several tasks go in as a tuple of up to 16, and tuples nest"
)]
pub trait IntoTasks {
    /// Adds the tasks to `tasks`.
    ///
    /// # Panics
    ///
    /// As for [`Tasks::register`]: an invalid or taken name, or options
    /// that cannot work.
    fn add_to(self, tasks: Tasks) -> Tasks;
}

impl<T: TaskHandler> IntoTasks for T {
    fn add_to(self, tasks: Tasks) -> Tasks {
        tasks.register(self)
    }
}

impl IntoTasks for Tasks {
    fn add_to(self, tasks: Tasks) -> Tasks {
        tasks.merge(self)
    }
}

macro_rules! task_tuples {
    ($first:ident $($rest:ident)*) => {
        impl<$first: IntoTasks, $($rest: IntoTasks),*> IntoTasks for ($first, $($rest,)*) {
            #[allow(non_snake_case)]
            fn add_to(self, tasks: Tasks) -> Tasks {
                let ($first, $($rest,)*) = self;
                let tasks = $first.add_to(tasks);
                $(let tasks = $rest.add_to(tasks);)*
                tasks
            }
        }

        task_tuples!($($rest)*);
    };
    () => {};
}

task_tuples!(A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15 A16);

/// The bot's recurring tasks. Register them with
/// [`register`](Self::register) or [`add`](Self::add) and give them to the
/// client ([`ClientBuilder::tasks`](crate::client::ClientBuilder::tasks)),
/// or run them with a [`Runner`]. Cheap to clone.
#[derive(Clone, Default)]
pub struct Tasks {
    entries: Arc<Vec<Arc<Entry>>>,
    /// The shutdown grace of the runners made from these tasks, when set.
    grace: Option<Duration>,
    on_error: Option<OnError>,
}

/// What [`Tasks::on_error`] was given.
type OnError = Arc<dyn Fn(TaskErrorCtx) -> BoxFuture<'static, Result> + Send + Sync>;

/// A failed run of a task, for [`Tasks::on_error`].
#[derive(Debug)]
pub struct TaskErrorCtx {
    error: Error,
    ctx: TaskCtx,
}

impl TaskErrorCtx {
    /// Why the run failed.
    pub fn error(&self) -> &Error {
        &self.error
    }

    /// The [name](TaskCtx::name) of the task.
    pub fn task(&self) -> &str {
        self.ctx.name()
    }

    /// The context the run had: the shared values and the REST client. Pass
    /// it to the message helpers, as in `channel.send(failed.ctx(), ..)`.
    pub fn ctx(&self) -> &TaskCtx {
        &self.ctx
    }

    /// The error, to keep or to hand on.
    pub fn into_error(self) -> Error {
        self.error
    }
}

impl Tasks {
    /// No tasks yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `task`, usually a [`task`](crate::task) function.
    ///
    /// # Panics
    ///
    /// When the name is invalid (see [`TaskHandler::NAME`]) or taken, or
    /// the options cannot work (a zero period, an overlap policy on a
    /// fixed-delay task).
    #[must_use]
    pub fn register<T: TaskHandler>(self, task: T) -> Self {
        let options = task.options();
        self.push(T::NAME.into(), options, Arc::new(task))
    }

    /// Registers a task named `name` that runs `run` with `options`.
    ///
    /// # Panics
    ///
    /// Like [`register`](Self::register).
    #[must_use]
    pub fn add<F, Fut>(self, name: &str, options: TaskOptions, run: F) -> Self
    where
        F: Fn(TaskCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.push(name.into(), options, Arc::new(FnTask(run)))
    }

    fn push(mut self, name: Arc<str>, options: TaskOptions, handler: Arc<dyn Erased>) -> Self {
        assert!(
            valid_name(&name),
            "task name `{name}` is invalid: use 1 to 64 ASCII letters, digits, `_`, `-`, `.` or `:`"
        );
        if let Some(problem) = options.problem() {
            panic!("task `{name}` cannot run: {problem}");
        }
        assert!(
            self.entries.iter().all(|entry| entry.name != name),
            "two tasks are named `{name}`; give one another name"
        );
        Arc::make_mut(&mut self.entries).push(Arc::new(Entry {
            name,
            options,
            handler,
            control: Arc::default(),
            on_error: None,
        }));
        self
    }

    /// Adds the tasks of the plugin `plugin`. One whose name is taken gets
    /// the plugin's name in front: `music:forget_old`. The registry's
    /// [`on_error`](Self::on_error) stays with these tasks.
    ///
    /// # Panics
    ///
    /// When one of the two is known by its name outside this process.
    pub(crate) fn merge_plugin(self, mut other: Tasks, plugin: &str) -> Self {
        // The store has the progress of a cluster task and the lease of a
        // singleton under the name. Which task gets the plain name depends on
        // the order of the plugins, so another order would hand one task's
        // progress to the other.
        let shared = |entry: &Entry| entry.options.scope != TaskScope::Process;
        for entry in other.entries.iter() {
            let same = self.entries.iter().find(|known| known.name == entry.name);
            assert!(
                !same.is_some_and(|known| shared(known) || shared(entry)),
                "the plugin `{plugin}` has a task named `{}`, and there is one of that name \
                 already; a cluster task or a singleton is saved under its name, so give one of \
                 them another name",
                entry.name
            );
        }
        let taken = |name: &str| self.entries.iter().any(|entry| *entry.name == *name);
        let on_error = other.on_error.take();
        if on_error.is_some() || other.entries.iter().any(|entry| taken(&entry.name)) {
            for entry in Arc::make_mut(&mut other.entries) {
                // Without a free name, `merge` says what to do.
                let renamed = name_in_plugin(plugin, &entry.name)
                    .filter(|name| taken(&entry.name) && !taken(name));
                *entry = Arc::new(Entry {
                    name: renamed.map_or_else(|| Arc::clone(&entry.name), Into::into),
                    options: entry.options.clone(),
                    handler: Arc::clone(&entry.handler),
                    control: Arc::clone(&entry.control),
                    on_error: entry.on_error.clone().or_else(|| on_error.clone()),
                });
            }
        }
        self.merge(other)
    }

    /// The shutdown grace, when one was set.
    pub(crate) fn grace(&self) -> Option<Duration> {
        self.grace
    }

    /// Adds every task of `other`, in its order.
    ///
    /// # Panics
    ///
    /// When a task of `other` has the name of one already registered.
    #[must_use]
    pub fn merge(mut self, other: Tasks) -> Self {
        for entry in other.entries.iter() {
            assert!(
                self.entries.iter().all(|known| known.name != entry.name),
                "two tasks are named `{}`; give one another name",
                entry.name
            );
            Arc::make_mut(&mut self.entries).push(Arc::clone(entry));
        }
        self.grace = self.grace.or(other.grace);
        self.on_error = self.on_error.or(other.on_error);
        self
    }

    /// How long running tasks may take to finish once the bot stops
    /// (default 5 seconds); runs still going then are dropped. It is the
    /// [`Runner::shutdown_grace`] of the runner the client starts, and of
    /// every other runner made from these tasks. The client waits as long,
    /// unless its own
    /// [`shutdown_grace`](crate::client::ClientBuilder::shutdown_grace) is
    /// shorter. A process manager must
    /// give the bot longer than this before it kills it.
    #[must_use]
    pub fn shutdown_grace(mut self, grace: Duration) -> Self {
        self.grace = Some(grace);
        self
    }

    /// Runs `handler` for every run that failed: [`TaskErrorCtx`] has its
    /// error (an internal error when it panicked), the task's name and the
    /// run's context.
    ///
    /// A task with [`retry`](TaskOptions::retry) comes here only when its
    /// last repetition failed too, a [cluster](TaskScope::Cluster) task
    /// when its job failed for good: the last attempt failed, or the run
    /// returned a [`GiveUp`](crate::jobs::GiveUp). For a cluster task the
    /// handler gets an internal error with the text of the run's error, and
    /// it is not told about a run that panicked or was still going after an
    /// hour, which end the job outside the task. It is told about one that
    /// took longer than its own [`timeout`](TaskOptions::timeout).
    ///
    /// The failure is logged in any case, and so is an error of `handler`
    /// itself. A second call replaces the handler; when two sets are
    /// [merged](Self::merge), the first set's stays. The handler of a
    /// registry that a plugin adds with
    /// [`App::tasks`](crate::plugin::App::tasks) is told about the tasks of
    /// that registry only, and the bot's then not.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::model::id::ChannelId;
    /// use rda::prelude::*;
    /// use rda::tasks::{TaskCtx, TaskErrorCtx, TaskOptions, Tasks};
    ///
    /// # let log = ChannelId::new(1).unwrap();
    /// let tasks = Tasks::new()
    ///     .add("digest", TaskOptions::every(hours(24)), async |_: TaskCtx| Ok(()))
    ///     .on_error(move |failed: TaskErrorCtx| async move {
    ///         let text = format!("Task {} failed: {}", failed.task(), failed.error());
    ///         log.send(failed.ctx(), text).await?;
    ///         Ok(())
    ///     });
    /// # let _ = tasks;
    /// ```
    #[must_use]
    pub fn on_error<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(TaskErrorCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.on_error = Some(Arc::new(move |failed| Box::pin(handler(failed))));
        self
    }

    /// The handler for failed runs of the task `name`: that of its plugin's
    /// registry, or the bot's.
    fn error_handler(&self, name: &str) -> Option<OnError> {
        let own = self.entry(name).and_then(|entry| entry.on_error.clone());
        own.or_else(|| self.on_error.clone())
    }

    /// Tells the handler of [`on_error`](Self::on_error) about a failed
    /// run.
    async fn report_error(&self, error: Error, ctx: TaskCtx) {
        let name = ctx.name().to_owned();
        let Some(handler) = self.error_handler(&name) else {
            return;
        };
        match CatchPanic::call(|| handler(TaskErrorCtx { error, ctx })).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::error!(task = %name, %error, "the tasks' `on_error` handler failed");
            }
            Err(panic) => {
                tracing::error!(task = %name, "the tasks' `on_error` handler panicked{panic}");
            }
        }
    }

    /// The job that runs the occurrences of these tasks' cluster tasks.
    /// See [cluster tasks](self#cluster-tasks).
    ///
    /// A client registers it by itself for the tasks it is given. Register
    /// it on a [`Jobs`](crate::jobs::Jobs) yourself where the jobs run
    /// without a client, or in a process that runs the occurrences of
    /// tasks that other processes schedule.
    pub fn occurrences(&self) -> TaskOccurrences {
        TaskOccurrences::new(self.clone())
    }

    /// Whether a task has [`TaskScope::Cluster`].
    pub(crate) fn has_cluster_tasks(&self) -> bool {
        self.entries
            .iter()
            .any(|entry| entry.options.scope == TaskScope::Cluster)
    }

    /// The names of the tasks that coordinate through a store, and so
    /// never run in a bot without one.
    pub(crate) fn needing_a_store(&self) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|entry| entry.options.scope != TaskScope::Process)
            .map(|entry| &*entry.name)
            .collect()
    }

    /// The task named `name`.
    fn entry(&self, name: &str) -> Option<Arc<Entry>> {
        self.entries
            .iter()
            .find(|entry| &*entry.name == name)
            .cloned()
    }

    /// The [control](TaskControl) of the task named `name`: pause, resume,
    /// run now, reschedule. `None` when no task has that name.
    pub fn get(&self, name: &str) -> Option<TaskControl> {
        self.entry(name).map(TaskControl::new)
    }

    /// The [control](TaskControl) of task `T`, usually a
    /// [`task`](crate::task) function: `tasks.of::<refresh>()`. `None`
    /// when it is not registered.
    pub fn of<T: TaskHandler>(&self) -> Option<TaskControl> {
        self.get(T::NAME)
    }

    /// The names of the registered tasks, in registration order.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| &*entry.name)
    }

    /// Whether no task is registered.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// A runner for these tasks on `clock`, whose tasks reach Discord
    /// through `http` ([`TaskCtx::http`]); see [`Runner`].
    pub fn runner(
        &self,
        clock: Arc<dyn rda_base::time::Clock>,
        http: rda_http::client::Http,
    ) -> Runner {
        Runner::new(self.clone(), clock, http)
    }
}

impl fmt::Debug for Tasks {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tasks")
            .field("tasks", &self.names().collect::<Vec<_>>())
            .finish()
    }
}

/// The name of the task `name` when another plugin has one of that name.
/// Of a plugin called after its path, such as `my_bot::music::plugin`, it
/// takes as many of the last parts as fit.
fn name_in_plugin(plugin: &str, name: &str) -> Option<String> {
    let mut plugin = plugin;
    loop {
        let full = format!("{plugin}:{name}");
        if valid_name(&full) {
            return Some(full);
        }
        plugin = plugin.split_once("::")?.1;
    }
}

/// Whether `name` is a valid [`TaskHandler::NAME`].
fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
}

#[cfg(test)]
mod tests;
