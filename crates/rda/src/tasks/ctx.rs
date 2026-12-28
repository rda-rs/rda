//! [`TaskCtx`]: what a running task knows about its run and can reach.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_model::timestamp::Timestamp;
use rda_rt::tokio::Cancellation;

use super::singleton::Held;
use crate::context::timestamp;
use crate::error::{Error, Result};
use crate::interaction::ctx::{State, States};
use crate::middleware::{Chain, OutgoingMiddleware, point};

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
    http: Http,
    states: States,
    /// The client's outgoing middleware, from `states`.
    outgoing: Option<Chain<point::Outgoing>>,
    lease: Option<Arc<Held>>,
    clock: Arc<dyn Clock>,
}

/// Where a run of a task comes from, for [`TaskCtx::new`].
pub(super) struct Run {
    pub(super) scheduled_for: Wall,
    pub(super) late_by: Duration,
    pub(super) missed: u64,
}

impl Run {
    /// A run outside the schedule (a hook) at `now`.
    pub(super) fn now(now: Wall) -> Self {
        Self {
            scheduled_for: now,
            late_by: Duration::ZERO,
            missed: 0,
        }
    }
}

impl TaskCtx {
    pub(super) fn new(
        name: Arc<str>,
        run: Run,
        stop: Cancellation,
        http: Http,
        states: States,
        lease: Option<Arc<Held>>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                name,
                scheduled_for: run.scheduled_for,
                late_by: run.late_by,
                missed: run.missed,
                stop,
                http,
                outgoing: OutgoingMiddleware::from_states(&states),
                states,
                lease,
                clock,
            }),
        }
    }

    /// The task's name.
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// The time this run was scheduled for: the tick it belongs to. Use it
    /// instead of [`now`](Self::now) for work that belongs to a day or an
    /// hour, such as "the messages of yesterday", so that a late or repeated
    /// run does the same work.
    pub fn scheduled_for(&self) -> Timestamp {
        timestamp(self.inner.scheduled_for)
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

    /// The fence of a [singleton](super::TaskScope::Singleton)'s lease:
    /// a number that grows every time another process takes the lease
    /// over, and `None` for a task that is not a singleton.
    ///
    /// Save it with writes to your own storage and reject a write whose
    /// fence is lower than the last one saved: it comes from a process
    /// that lost the lease (see [singletons](super#singletons)).
    pub fn fence(&self) -> Option<u64> {
        self.inner.lease.as_ref().map(|held| held.fence())
    }

    /// Completes when the run should stop early: the runner is shutting
    /// down, or a singleton lost its lease. Select on it in a long run,
    /// then return.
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
    /// For a [singleton](super::TaskScope::Singleton) it also fails once
    /// the lease was not renewed for 60% of its time, and asks the store who
    /// holds it when the clock jumped since the last renewal, so a process
    /// that was frozen finds out it lost the lease before it acts.
    ///
    /// # Errors
    ///
    /// [`TaskStopped`] when the runner is shutting down or the singleton
    /// lost its lease.
    pub async fn guard(&self) -> Result<()> {
        let lease = self.inner.lease.as_deref();
        let held = match lease {
            Some(held) => held.check().await,
            None => true,
        };
        if !held || self.inner.stop.is_cancelled() {
            let lost = lease.is_some_and(Held::is_lost);
            return Err(Error::from(if lost {
                TaskStopped::LeaseLost
            } else {
                TaskStopped::Stopping
            }));
        }
        Ok(())
    }

    /// The REST client.
    ///
    /// Messages sent with it directly skip the client's outgoing
    /// middleware (and its `allowed_mentions` default), and the helpers
    /// called with it skip the permission preflight; pass the context
    /// itself to the helpers (`channel.send(&ctx, ..)`) to keep both.
    ///
    /// A task runs at [`Priority::Background`]: its requests yield to
    /// event handlers when they compete for the global rate limit, unless
    /// a request sets its own
    /// [`priority`](rda_http::request::Request::priority). Tasks it spawns
    /// with `spawn` keep that default.
    ///
    /// [`Priority::Background`]: rda_http::client::Priority::Background
    pub fn http(&self) -> &Http {
        &self.inner.http
    }

    /// The shared value of type `T` given to the client with
    /// [`ClientBuilder::state`](crate::client::ClientBuilder::state).
    ///
    /// # Errors
    ///
    /// An error when no value of type `T` was given.
    pub fn state<T: rda_base::rt::MaybeSend + rda_base::rt::MaybeSync + 'static>(
        &self,
    ) -> Result<State<T>> {
        self.inner.states.get()
    }

    /// The clock of the runner: what [`now`](Self::now) reads.
    pub(crate) fn clock(&self) -> &Arc<dyn Clock> {
        &self.inner.clock
    }

    /// The shards this process runs, by number: whether each is ready and
    /// how fast Discord answers it (see [`shards`](crate::shards)). Empty
    /// when no gateway client runs this handler.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn shards(&self) -> Vec<crate::shards::ShardInfo> {
        crate::shards::list_from(self.states())
    }

    /// Waits until the bot is ready: every shard this process runs is
    /// connected and its servers arrived, so the cache knows them. The first
    /// run of a task may start before that. Completes at once when the bot
    /// was ready before, also if a shard is offline now, and in a process
    /// without a gateway connection (a worker, or a runner started by
    /// hand).
    ///
    /// In a [`before`](super::TaskOptions::before) hook the schedule starts
    /// only then.
    ///
    /// # Errors
    ///
    /// [`TaskStopped`] when the run should stop before the bot is ready, as
    /// from [`guard`](Self::guard).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    /// use rda::tasks::TaskCtx;
    ///
    /// #[task(every = mins(10))]
    /// async fn count_shards(ctx: TaskCtx) -> Result {
    ///     ctx.ready().await?;
    ///     let connected = ctx.shards().len();
    ///     // .. post the number ..
    /// #   let _ = connected;
    ///     Ok(())
    /// }
    /// # let _ = count_shards;
    /// ```
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub async fn ready(&self) -> Result<()> {
        tokio::select! {
            biased;
            () = self.stopping() => {}
            () = crate::shards::ready_from(self.states()) => {}
        }
        self.guard().await
    }

    /// The time between a shard's last heartbeat and
    /// Discord's answer, the number a `/ping` command shows; the average of
    /// all shards together. `None` until the first answer, within about 41
    /// seconds of connecting, and when no gateway client runs this handler.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn latency(&self) -> Option<Duration> {
        crate::shards::latency_from(self.states(), None)
    }

    /// The shared values the run was given.
    pub(crate) fn states(&self) -> &States {
        &self.inner.states
    }

    /// The signal that stops the run.
    pub(crate) fn stop(&self) -> &Cancellation {
        &self.inner.stop
    }
}

/// Lets a task reach Discord through the message helpers
/// (`channel.send(&ctx, ..)`, see [`ext`](crate::ext)), as handler contexts
/// do. Messages sent or edited this way pass the client's
/// [outgoing middleware](crate::middleware::point::Outgoing) first, and
/// the helpers run the client's permission preflight when it is on. A
/// runner started by hand has neither.
impl crate::ext::AsHttp for TaskCtx {
    fn as_http(&self) -> &Http {
        &self.inner.http
    }

    fn outgoing_middleware(&self) -> Option<&Chain<point::Outgoing>> {
        self.inner.outgoing.as_ref()
    }

    #[cfg(feature = "cache")]
    fn preflighter(&self) -> Option<crate::helpers::preflight::Preflighter> {
        self.inner
            .states
            .get::<crate::helpers::preflight::Preflighter>()
            .ok()
            .map(|state| crate::helpers::preflight::Preflighter::clone(&state.0))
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
    /// The task is a singleton and its process lost the lease: another
    /// process may run it now.
    LeaseLost,
}

impl fmt::Display for TaskStopped {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stopping => f.write_str("the task runner is stopping"),
            Self::LeaseLost => f.write_str(
                "this process lost the singleton task's lease; another process may run it now",
            ),
        }
    }
}

impl std::error::Error for TaskStopped {}
