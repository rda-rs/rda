//! [`TaskControl`]: pausing, resuming, triggering and rescheduling a
//! registered task while the bot runs.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use std::future::Future;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Mono, Wall};
use rda_model::timestamp::Timestamp;
use tokio::sync::watch;

use super::{Entry, TaskCtx, TaskOptions, TaskScope, Trigger};
use crate::context::timestamp;
use crate::error::Result;

/// The runtime state of one registered task, shared by every clone of
/// its [`Tasks`](super::Tasks) and by the runner's schedule loop.
pub(super) struct Control {
    paused: AtomicBool,
    runs: AtomicU64,
    /// Runs that have not ended yet.
    running: AtomicUsize,
    /// Whether the task stopped for good in this process: it made its
    /// count of runs, or its `before` hook failed.
    finished: AtomicBool,
    /// Schedule loops of this task running now (one per runner).
    active: AtomicUsize,
    /// A schedule set with `set_every` or `set_cron`.
    trigger: Mutex<Option<Trigger>>,
    next_run: Mutex<Option<Wall>>,
    /// Counts `run_now` requests; every change wakes the schedule loops.
    signal: watch::Sender<u64>,
}

impl Default for Control {
    fn default() -> Self {
        Self {
            paused: AtomicBool::new(false),
            runs: AtomicU64::new(0),
            running: AtomicUsize::new(0),
            finished: AtomicBool::new(false),
            active: AtomicUsize::new(0),
            trigger: Mutex::new(None),
            next_run: Mutex::new(None),
            signal: watch::Sender::new(0),
        }
    }
}

impl Control {
    /// The schedule in force: the one set at runtime, else `options`'.
    pub(super) fn trigger(&self, options: &TaskOptions) -> Trigger {
        self.trigger
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_else(|| options.trigger.clone())
    }

    pub(super) fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    /// Counts a run that starts, and counts it as running until the returned
    /// guard drops.
    pub(super) fn count_run(self: &Arc<Self>) -> Running {
        self.running.fetch_add(1, Ordering::AcqRel);
        self.runs.fetch_add(1, Ordering::AcqRel);
        Running(Arc::clone(self))
    }

    /// How many runs started in this process, so also the number of the last
    /// one.
    pub(super) fn started(&self) -> u64 {
        self.runs.load(Ordering::Acquire)
    }

    /// Whether the task made the runs `options` allow in this process.
    pub(super) fn is_spent(&self, options: &TaskOptions) -> bool {
        options
            .count
            .is_some_and(|count| self.runs.load(Ordering::Acquire) >= count)
    }

    pub(super) fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    pub(super) fn finish(&self) {
        self.finished.store(true, Ordering::Release);
    }

    /// Marks a schedule loop as running until the returned guard drops,
    /// and gives it the receiver of `run_now` requests and changes.
    pub(super) fn enter(&self) -> (Active<'_>, watch::Receiver<u64>) {
        self.active.fetch_add(1, Ordering::AcqRel);
        let mut signals = self.signal.subscribe();
        signals.mark_unchanged();
        (Active(self), signals)
    }

    /// Records the next run of a schedule loop: `next` on the monotonic
    /// clock, or `wall` for a schedule given in wall-clock times.
    pub(super) fn publish(&self, clock: &dyn Clock, next: Option<Mono>, wall: Option<Wall>) {
        let at = wall.or_else(|| {
            next.map(|next| {
                clock
                    .wall()
                    .saturating_add(next.saturating_duration_since(clock.mono()))
            })
        });
        *self.next_run.lock().unwrap_or_else(PoisonError::into_inner) = at;
    }

    fn wake(&self) {
        self.signal.send_modify(|_| {});
    }
}

/// Keeps a run of a task counted as running.
pub(super) struct Running(Arc<Control>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Keeps a schedule loop counted as running.
pub(super) struct Active<'a>(&'a Control);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        if self.0.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            *self
                .0
                .next_run
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
        }
    }
}

/// Controls a registered task at runtime: pause and resume it, run it
/// once now, change its schedule, and read how it is doing.
///
/// Get one from the bot's tasks by name or by the task function:
///
/// ```
/// use rda::prelude::*;
/// use rda::tasks::{TaskCtx, Tasks};
///
/// #[task(every = mins(5))]
/// async fn refresh(ctx: TaskCtx) -> Result {
///     Ok(())
/// }
///
/// let tasks = Tasks::new().register(refresh);
/// let control = tasks.of::<refresh>().unwrap();
/// control.pause()?;
/// assert!(control.is_paused());
/// assert_eq!(tasks.get("refresh").unwrap().name(), "refresh");
/// # Ok::<(), rda::tasks::TaskControlError>(())
/// ```
///
/// In a handler, [`Context::tasks`](crate::context::Context::tasks) gives
/// the bot's tasks (`ctx.tasks().get("refresh")`), and so does
/// [`Client::tasks`](crate::client::Client::tasks).
///
/// # Scope
///
/// The control state belongs to this process: pausing a task, running it
/// now or changing its schedule affects the runs of this process only,
/// and lasts until the process ends (it is not saved).
///
/// - A [singleton](super::TaskScope::Singleton) runs only in the
///   process that holds its lease. Paused there, it keeps the lease and
///   its runs stop everywhere, until it is resumed or the process ends;
///   paused in another process, the pause takes effect if that process
///   takes the lease over. [`run_now`](Self::run_now) works only in the
///   holder.
/// - A [cluster](super::TaskScope::Cluster) task follows one schedule
///   shared by all processes, so it cannot be paused, triggered or
///   rescheduled from one of them: those methods return
///   [`TaskControlError::Cluster`].
///
/// Cheap to clone; clones control the same task.
#[derive(Clone)]
pub struct TaskControl {
    entry: Arc<Entry>,
}

impl TaskControl {
    pub(super) fn new(entry: Arc<Entry>) -> Self {
        Self { entry }
    }

    fn control(&self) -> &Control {
        &self.entry.control
    }

    fn local(&self) -> Result<&Control, TaskControlError> {
        match self.entry.options.scope {
            TaskScope::Cluster => Err(TaskControlError::Cluster),
            _ => Ok(self.control()),
        }
    }

    /// The task's name.
    pub fn name(&self) -> &str {
        &self.entry.name
    }

    /// Pauses the task: its scheduled runs are skipped until
    /// [`resume`](Self::resume). A run that is going on finishes; the
    /// schedule keeps ticking, so the task resumes at its next regular
    /// time. Pausing a paused task does nothing.
    ///
    /// # Errors
    ///
    /// [`TaskControlError::Cluster`] for a cluster task.
    pub fn pause(&self) -> Result<(), TaskControlError> {
        let control = self.local()?;
        control.paused.store(true, Ordering::Release);
        control.wake();
        Ok(())
    }

    /// Resumes a [paused](Self::pause) task at its next scheduled time.
    /// Resuming a running task does nothing.
    ///
    /// # Errors
    ///
    /// [`TaskControlError::Cluster`] for a cluster task.
    pub fn resume(&self) -> Result<(), TaskControlError> {
        let control = self.local()?;
        control.paused.store(false, Ordering::Release);
        control.wake();
        Ok(())
    }

    /// Whether the task is [paused](Self::pause).
    pub fn is_paused(&self) -> bool {
        self.control().is_paused()
    }

    /// Runs the task once more now, outside its schedule, even when it is
    /// paused; the schedule is not moved. The [`Overlap`](super::Overlap)
    /// policy still holds: when a run is going on, the extra run starts
    /// as soon as it ends (alongside it with
    /// [`Overlap::Allow`](super::Overlap::Allow)). Several calls during
    /// one run add one extra run.
    ///
    /// # Errors
    ///
    /// [`TaskControlError::Cluster`] for a cluster task, and
    /// [`TaskControlError::NotRunning`] when the task is not scheduled in
    /// this process: the runner has not started or has stopped, or a
    /// singleton's lease is held by another process.
    pub fn run_now(&self) -> Result<(), TaskControlError> {
        let control = self.local()?;
        if control.active.load(Ordering::Acquire) == 0 {
            return Err(TaskControlError::NotRunning);
        }
        control.signal.send_modify(|requests| *requests += 1);
        Ok(())
    }

    /// Sets the period of a fixed-rate or fixed-delay task. A fixed-rate
    /// task runs next one new period after its last scheduled run (at
    /// once, if that time has passed), and every new period from there; a
    /// fixed-delay task waits the new delay after its current or last run.
    /// A cron task becomes a fixed-rate task.
    ///
    /// The change lasts until the process ends, also across a restart of
    /// the runner.
    ///
    /// # Errors
    ///
    /// [`TaskControlError::Cluster`] for a cluster task, and
    /// [`TaskControlError::ZeroPeriod`] when `period` is zero.
    pub fn set_every(&self, period: Duration) -> Result<(), TaskControlError> {
        let control = self.local()?;
        if period.is_zero() {
            return Err(TaskControlError::ZeroPeriod);
        }
        let trigger = match control.trigger(&self.entry.options) {
            Trigger::FixedDelay(_) => Trigger::FixedDelay(period),
            _ => Trigger::Every(period),
        };
        self.set(control, trigger);
        Ok(())
    }

    /// Makes the task run at the times `cron` matches (feature `cron`),
    /// from now on; a fixed-rate task becomes a cron task. The change
    /// lasts until the process ends.
    ///
    /// # Errors
    ///
    /// [`TaskControlError::Cluster`] for a cluster task, and
    /// [`TaskControlError::FixedDelay`] for a fixed-delay task, whose
    /// runs follow each other rather than the clock.
    #[cfg(feature = "cron")]
    pub fn set_cron(&self, cron: super::Cron) -> Result<(), TaskControlError> {
        let control = self.local()?;
        if let Trigger::FixedDelay(_) = control.trigger(&self.entry.options) {
            return Err(TaskControlError::FixedDelay);
        }
        self.set(control, Trigger::Cron(cron));
        Ok(())
    }

    fn set(&self, control: &Control, trigger: Trigger) {
        *control
            .trigger
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(trigger);
        control.wake();
    }

    /// The schedule in force: the registered one, or the one set with
    /// [`set_every`](Self::set_every) or `set_cron`.
    pub fn schedule(&self) -> Trigger {
        self.control().trigger(&self.entry.options)
    }

    /// When the task runs next in this process, before
    /// [jitter](super::TaskOptions::jitter). `None` when it is
    /// [paused](Self::pause) or not scheduled here (the runner is not
    /// running, a singleton's lease is elsewhere, a cluster task), and for
    /// a fixed-delay task while a run is going on.
    pub fn next_run(&self) -> Option<Timestamp> {
        let control = self.control();
        if control.is_paused() || control.active.load(Ordering::Acquire) == 0 {
            return None;
        }
        let next = *control
            .next_run
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        next.map(timestamp)
    }

    /// Whether the task stopped for good in this process: it made its
    /// [`count`](super::TaskOptions::count) of runs, or its
    /// [`before`](super::TaskOptions::before) hook failed. It does not run
    /// here again until the process restarts.
    pub fn is_finished(&self) -> bool {
        self.control().is_finished()
    }

    /// How many runs of the task started in this process so far,
    /// including [`run_now`](Self::run_now) runs and, for a cluster task,
    /// the occurrences this process ran. A run counts from the moment it is
    /// due, also while it still waits for its
    /// [`jitter`](super::TaskOptions::jitter).
    pub fn runs(&self) -> u64 {
        self.control().runs.load(Ordering::Acquire)
    }

    /// Whether a run of the task is under way in this process now. One that
    /// still waits for its [`jitter`](super::TaskOptions::jitter) counts as
    /// under way: pausing the task does not stop it.
    ///
    /// After [`run_now`](Self::run_now) it takes a moment until the run
    /// starts; [`runs`](Self::runs) tells when it has.
    pub fn is_running(&self) -> bool {
        self.control().running.load(Ordering::Acquire) > 0
    }
}

impl fmt::Debug for TaskControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskControl")
            .field("name", &self.name())
            .field("paused", &self.is_paused())
            .field("runs", &self.runs())
            .finish_non_exhaustive()
    }
}

/// A hook of a task, run once before its first run or after its last
/// one in this process; see [`TaskOptions::before`] and
/// [`TaskOptions::after`]. Two hooks are equal when they are the same
/// function value (clones of one hook).
#[derive(Clone)]
pub struct TaskHook(Arc<dyn Fn(TaskCtx) -> BoxFuture<'static, Result> + Send + Sync>);

impl TaskHook {
    /// A hook that runs `hook`.
    pub fn new<F, Fut>(hook: F) -> Self
    where
        F: Fn(TaskCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        Self(Arc::new(move |ctx| Box::pin(hook(ctx))))
    }

    /// Starts the hook with `ctx`.
    pub(super) fn call(&self, ctx: TaskCtx) -> BoxFuture<'static, Result> {
        (self.0)(ctx)
    }
}

impl PartialEq for TaskHook {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for TaskHook {}

impl fmt::Debug for TaskHook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("TaskHook(..)")
    }
}

/// Why a [`TaskControl`] call could not be done.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TaskControlError {
    /// The task is a [cluster](super::TaskScope::Cluster) task: its
    /// schedule is shared by all processes and cannot be changed from
    /// one of them.
    Cluster,
    /// The task is not scheduled in this process: the runner has not
    /// started or has stopped, or a singleton's lease is held elsewhere.
    NotRunning,
    /// A schedule's period was zero.
    ZeroPeriod,
    /// A fixed-delay task cannot follow a cron pattern.
    FixedDelay,
}

impl fmt::Display for TaskControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Cluster => {
                "a cluster task follows a schedule shared by all processes; \
                 it cannot be paused, run now or rescheduled from one of them"
            }
            Self::NotRunning => {
                "the task is not scheduled in this process: the runner is not running, \
                 or another process holds the singleton's lease"
            }
            Self::ZeroPeriod => "a task's period must be longer than zero",
            Self::FixedDelay => {
                "a fixed-delay task cannot follow a cron pattern; use `set_every` to change \
                 its delay"
            }
        })
    }
}

impl std::error::Error for TaskControlError {}

#[cfg(test)]
mod tests;
