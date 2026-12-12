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
//!
//! Handlers are isolated: a panic or a timeout loses only that event (it is
//! counted in [`ExecutorStats`]). A key whose queue goes over its byte cap
//! loses its oldest events, counted as abandoned, instead of growing without
//! bound or stopping the shard.
//!
//! Bot code normally does not use this module directly: the client builds
//! the executor and registers the handlers.
//!
//! Not yet in this version: the guild barrier (`Key::Barrier` runs as an
//! ordinary guild key), per-handler concurrency limits, the panic circuit
//! breaker, stuck-key warnings and the outbox for abandoned events.

mod lanes;

use std::future::Future;
use std::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_gateway::dispatch::{Dispatch, Envelope, Overflow, Payload};
use rda_model::gateway::Key;
use rda_rt::tokio::TaskTracker;
use tokio::sync::Semaphore;

use self::lanes::{Lanes, Weigh};

/// The default limit of handlers running at once, across all keys.
pub const DEFAULT_MAX_CONCURRENT_HANDLERS: NonZeroUsize = NonZeroUsize::new(256).unwrap();

/// The default time a handler may run before it is cancelled.
pub const DEFAULT_HANDLER_TIMEOUT: Duration = Duration::from_secs(60);

/// The default byte cap of one key's queue: 8 MiB, an eighth of the default
/// per-shard byte cap of the gateway.
pub const DEFAULT_KEY_CAP: usize = 8 * 1024 * 1024;

/// How many events a drain task runs before it yields, so one hot key does
/// not monopolize a worker thread.
const EVENTS_PER_TURN: usize = 32;

/// Runs the handler for one event.
///
/// The executor calls it once per event, with the event's
/// [`Envelope`]; the returned future runs as the event's handler. Dropping
/// the envelope (when the future finishes) completes the event's sequence
/// number, so keep it until the work for the event is done.
pub trait EventHandler: Send + Sync + 'static {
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
#[non_exhaustive]
pub struct ExecutorConfig {
    /// The most handlers running at once, across all keys. Default 256.
    pub max_concurrent_handlers: NonZeroUsize,
    /// How long a handler may run before it is cancelled. Default 60 s.
    pub handler_timeout: Duration,
    /// The most bytes one key may have waiting; beyond it the key's oldest
    /// events are abandoned. Default 8 MiB.
    pub key_cap: usize,
}

impl Default for ExecutorConfig {
    fn default() -> Self {
        Self {
            max_concurrent_handlers: DEFAULT_MAX_CONCURRENT_HANDLERS,
            handler_timeout: DEFAULT_HANDLER_TIMEOUT,
            key_cap: DEFAULT_KEY_CAP,
        }
    }
}

/// Counters of an [`Executor`], from [`Executor::stats`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ExecutorStats {
    /// Keys with queued or running events.
    pub active_keys: usize,
    /// Events waiting across all keys.
    pub queued: usize,
    /// Events dropped because their key's queue was over its cap or the
    /// backpressure ladder abandoned the key.
    pub abandoned: u64,
    /// Handlers that panicked.
    pub panics: u64,
    /// Handlers cancelled after the handler timeout.
    pub timeouts: u64,
}

impl Weigh for Envelope {
    fn weight(&self) -> usize {
        self.charge
            .as_ref()
            .map_or(0, |charge| charge.kib() as usize * 1024)
    }
}

struct Inner {
    lanes: Lanes<Key, Envelope>,
    permits: Arc<Semaphore>,
    handler: Arc<dyn EventHandler>,
    clock: Arc<dyn Clock>,
    tracker: TaskTracker,
    timeout: Duration,
    abandoned: AtomicU64,
    panics: AtomicU64,
    timeouts: AtomicU64,
}

/// The keyed executor. See the [module docs](self).
///
/// Cloning gives another handle to the same executor.
#[derive(Clone)]
pub struct Executor {
    inner: Arc<Inner>,
}

impl Executor {
    /// An executor that runs `handler` for every event, with drain tasks
    /// tracked by `tracker`. When the tracker is cancelled, drain tasks stop
    /// and the events still queued are dropped.
    pub fn new(
        handler: impl EventHandler,
        clock: Arc<dyn Clock>,
        tracker: TaskTracker,
        config: ExecutorConfig,
    ) -> Self {
        let shards = std::thread::available_parallelism().map_or(4, |cores| cores.get() * 4);
        Self {
            inner: Arc::new(Inner {
                lanes: Lanes::new(shards, config.key_cap),
                permits: Arc::new(Semaphore::new(config.max_concurrent_handlers.get())),
                handler: Arc::new(handler),
                clock,
                tracker,
                timeout: config.handler_timeout,
                abandoned: AtomicU64::new(0),
                panics: AtomicU64::new(0),
                timeouts: AtomicU64::new(0),
            }),
        }
    }

    /// The executor's counters.
    pub fn stats(&self) -> ExecutorStats {
        let inner = &self.inner;
        ExecutorStats {
            active_keys: inner.lanes.active_keys(),
            queued: inner.lanes.queued(),
            abandoned: inner.abandoned.load(Ordering::Relaxed),
            panics: inner.panics.load(Ordering::Relaxed),
            timeouts: inner.timeouts.load(Ordering::Relaxed),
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
        let key = key_of(&envelope);
        let enqueued = self.inner.lanes.enqueue(key, envelope);
        if !enqueued.abandoned.is_empty() {
            // Dropping them completes their sequence numbers.
            self.inner
                .abandoned
                .fetch_add(enqueued.abandoned.len() as u64, Ordering::Relaxed);
        }
        if enqueued.start {
            start_drain(&self.inner, key);
        }
        Ok(())
    }

    fn abandon_heaviest_key(&self) -> usize {
        let abandoned = self.inner.lanes.abandon_heaviest().len();
        self.inner
            .abandoned
            .fetch_add(abandoned as u64, Ordering::Relaxed);
        abandoned
    }
}

/// The ordering key of an envelope. Events RDA could not parse, and session
/// lifecycle notices, run on the shard's lane.
fn key_of(envelope: &Envelope) -> Key {
    match &envelope.payload {
        Payload::Event(event) => match event.key() {
            // Not yet a real barrier: an ordinary guild key.
            Key::Barrier(guild) => Key::Guild(guild),
            key => key,
        },
        _ => Key::Shard,
    }
}

fn start_drain(inner: &Arc<Inner>, key: Key) {
    let guard = DrainGuard {
        inner: Arc::clone(inner),
        key,
        finished: false,
    };
    drop(inner.tracker.spawn(drain(guard)));
}

/// The drain task of one key: runs its events until the lane retires.
async fn drain(mut guard: DrainGuard) {
    let inner = Arc::clone(&guard.inner);
    let cancel = inner.tracker.cancellation().clone();
    loop {
        for _ in 0..EVENTS_PER_TURN {
            let Some(envelope) = inner.lanes.pop_or_retire(&guard.key) else {
                guard.finished = true;
                return;
            };
            // The permit is taken right before running, never while queued.
            let permit = tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                permit = Arc::clone(&inner.permits).acquire_owned() => permit,
            };
            let Ok(_permit) = permit else {
                return;
            };
            run(&inner, envelope).await;
        }
        tokio::task::yield_now().await;
    }
}

/// Runs the handler for one event, isolated from panics and bounded by the
/// handler timeout.
async fn run(inner: &Inner, envelope: Envelope) {
    let handler = CatchUnwind(inner.handler.handle(envelope));
    let deadline = inner.clock.mono().saturating_add(inner.timeout);
    tokio::select! {
        result = handler => {
            if result.is_err() {
                inner.panics.fetch_add(1, Ordering::Relaxed);
            }
        }
        () = inner.clock.sleep_until(deadline) => {
            inner.timeouts.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Polls a future inside `catch_unwind`; `Err` if it panicked.
struct CatchUnwind(BoxFuture<'static, ()>);

impl Future for CatchUnwind {
    type Output = Result<(), ()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let future = &mut self.0;
        match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
            Ok(Poll::Ready(())) => Poll::Ready(Ok(())),
            Ok(Poll::Pending) => Poll::Pending,
            Err(_) => Poll::Ready(Err(())),
        }
    }
}

/// Keeps a key from being left with a lane but no drain task: if the drain
/// task ends without retiring the lane (cancelled, or a panic outside a
/// handler), the guard starts a new one, or after shutdown empties the lane.
struct DrainGuard {
    inner: Arc<Inner>,
    key: Key,
    finished: bool,
}

impl Drop for DrainGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        if self.inner.tracker.cancellation().is_cancelled() {
            while self.inner.lanes.pop_or_retire(&self.key).is_some() {}
        } else {
            start_drain(&self.inner, self.key);
        }
    }
}

#[cfg(test)]
mod tests;
