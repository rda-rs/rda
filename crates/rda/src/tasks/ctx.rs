//! [`TaskCtx`]: what a running task knows about its run and can reach.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Wall;
use rda_http::client::Http;
use rda_rt::tokio::Cancellation;

use crate::error::{Error, Result};
use crate::interaction::ctx::{State, States};

/// The context of one run of a task: its name, the run's schedule, the
/// REST client and shared state, and the signal to stop.
///
/// Cheap to clone; clones refer to the same run.
#[derive(Clone)]
pub struct TaskCtx {
    inner: Arc<Inner>,
}

struct Inner {
    name: Arc<str>,
    scheduled_for: Wall,
    late_by: Duration,
    missed: u64,
    stop: Cancellation,
    http: Option<Http>,
    states: States,
}

/// Where a run of a task comes from, for [`TaskCtx::new`].
pub(super) struct Run {
    pub(super) scheduled_for: Wall,
    pub(super) late_by: Duration,
    pub(super) missed: u64,
}

impl TaskCtx {
    pub(super) fn new(
        name: Arc<str>,
        run: Run,
        stop: Cancellation,
        http: Option<Http>,
        states: States,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                name,
                scheduled_for: run.scheduled_for,
                late_by: run.late_by,
                missed: run.missed,
                stop,
                http,
                states,
            }),
        }
    }

    /// The task's name.
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// The time this run was scheduled for (wall-clock time): the tick it
    /// belongs to.
    pub fn scheduled_for(&self) -> Wall {
        self.inner.scheduled_for
    }

    /// How late the run started compared to
    /// [`scheduled_for`](Self::scheduled_for): zero for a run on time
    /// (apart from its [jitter](super::TaskOptions::jitter)), more for a
    /// run that waited for the previous one
    /// ([`Overlap::Queue1`](super::Overlap::Queue1)).
    pub fn late_by(&self) -> Duration {
        self.inner.late_by
    }

    /// How many earlier ticks this run stands in for because they were
    /// missed; 0 for an ordinary run.
    pub fn missed(&self) -> u64 {
        self.inner.missed
    }

    /// Completes when the run should stop early: the runner is shutting
    /// down. Select on it in a long run, then return.
    pub async fn stopping(&self) {
        self.inner.stop.cancelled().await;
    }

    /// Whether the run should stop early (see [`stopping`](Self::stopping)).
    pub fn is_stopping(&self) -> bool {
        self.inner.stop.is_cancelled()
    }

    /// Checks that the run may go on, before a side effect: an error
    /// ([`TaskStopped`]) once the run should stop. Use it with `?` in
    /// long loops:
    ///
    /// ```
    /// # async fn demo(ctx: rda::tasks::TaskCtx) -> rda::Result {
    /// loop {
    ///     ctx.guard().await?;
    ///     // .. one step of work ..
    /// #   break;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`TaskStopped`] when the runner is shutting down.
    pub async fn guard(&self) -> Result<()> {
        if self.inner.stop.is_cancelled() {
            return Err(Error::from(TaskStopped::Stopping));
        }
        Ok(())
    }

    /// The REST client.
    ///
    /// # Errors
    ///
    /// An error when the runner has none (a [`Runner`](super::Runner)
    /// started without [`Runner::http`](super::Runner::http)).
    pub fn http(&self) -> Result<&Http> {
        self.inner.http.as_ref().ok_or_else(|| {
            Error::internal(
                "this task runner has no REST client; give it one with `Runner::http` \
                 or let the client run the tasks",
            )
        })
    }

    /// The shared value of type `T` given to the client with
    /// [`ClientBuilder::state`](crate::client::ClientBuilder::state).
    ///
    /// # Errors
    ///
    /// An error when no value of type `T` was given.
    pub fn state<T: Send + Sync + 'static>(&self) -> Result<State<T>> {
        self.inner.states.get()
    }
}

impl fmt::Debug for TaskCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskCtx")
            .field("name", &self.name())
            .field("scheduled_for", &self.scheduled_for())
            .field("late_by", &self.late_by())
            .field("missed", &self.missed())
            .finish_non_exhaustive()
    }
}

/// The error of [`TaskCtx::guard`]: the run must stop.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TaskStopped {
    /// The runner is shutting down.
    Stopping,
}

impl fmt::Display for TaskStopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopping => f.write_str("the task runner is stopping"),
        }
    }
}

impl std::error::Error for TaskStopped {}
