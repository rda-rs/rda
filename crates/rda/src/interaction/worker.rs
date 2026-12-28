//! The interaction worker: takes `INTERACTION_CREATE` frames from the
//! gateway's interaction channel, reads their core, arms the automatic
//! defer and runs the handler in a pool of its own.

use std::fmt;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::{Clock, Mono};
use rda_base::trace::TraceContext;
#[cfg(feature = "gateway")]
use rda_gateway::shard::interaction::InteractionFrame;
#[cfg(feature = "gateway")]
use rda_gateway::shard::peek::peek;
#[cfg(feature = "gateway")]
use rda_gateway::waiter::{Registry, WaitKey};
use rda_http::client::Http;
use rda_model::decode::DecodeReport;
#[cfg(feature = "gateway")]
use rda_model::id::InteractionId;
use rda_model::interaction::{InteractionData, InteractionDetails, InteractionType};
#[cfg(feature = "gateway")]
use rda_model::json::FromJson;
use rda_model::raw::RawValue;
#[cfg(feature = "gateway")]
use rda_rt::tokio::Cancellation;
#[cfg(feature = "gateway")]
use tokio::sync::mpsc;
use tracing::Instrument as _;

use super::command::{Defer, ResponseSettings};
use super::ctx::States;
use super::responder::{InteractionKind, InteractionTarget, Responder};
use super::view::Views;
use crate::skew::ClockSkewTracker;
use crate::sync::SendFnOnce;
use crate::sync::{Either, OwnedSemaphorePermit, Semaphore, TaskTracker, first, oneshot};
use crate::unwind::CatchUnwind;

mod incoming;

pub use incoming::{IncomingInteraction, InteractionCore};
pub(crate) use incoming::{Invoker, Parts};
use incoming::{read_entitlements, read_invoker};

/// The default limit of interaction handlers running at once. Interactions
/// have a pool of their own, so slow event handlers never delay them.
pub const DEFAULT_MAX_CONCURRENT_INTERACTIONS: NonZeroUsize = NonZeroUsize::new(128).unwrap();

/// The default time an interaction handler may run: a little less than the
/// interaction token's fifteen minutes.
pub const DEFAULT_INTERACTION_TIMEOUT: Duration = Duration::from_secs(14 * 60);

/// The time an autocomplete handler may run: its answer cannot be
/// deferred, so it is due within Discord's three seconds.
pub const AUTOCOMPLETE_TIMEOUT: Duration = Duration::from_millis(2500);

/// How long past its deadline a handler may still run its error handlers.
/// The router stops the handler itself at the deadline and hands a
/// timeout error to its error handlers; the worker cancels whatever still
/// runs after this extra time. Autocomplete requests get none: past their
/// deadline no answer can reach Discord, so the work is cancelled there.
const ERROR_GRACE: Duration = Duration::from_secs(10);

/// How long before its deadline the waits of a handler end at the latest: a
/// tenth of its time, and at most this.
const LAST_CALL: Duration = Duration::from_secs(15);

/// The responder of an interaction received over HTTP and the channel its
/// initial response arrives on.
pub(crate) type HttpBodyHandle = (
    Responder,
    oneshot::Receiver<super::responder::InitialResponse>,
);

/// Where an interaction came from, which decides where its initial response
/// goes.
enum Origin {
    /// The gateway: a REST callback.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    Gateway,
    /// An HTTP request: its response body.
    #[cfg_attr(not(feature = "http-mode"), allow(dead_code))]
    Http,
    /// The program itself, which answers every request with the token.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    Local(rda_http::local::LocalToken),
}

/// When an interaction's handler must be done, for handlers that stop
/// their own work in time and report it (the router does).
#[derive(Debug)]
pub(crate) struct HandlerDeadline {
    /// The deadline: the receive time plus the timeout.
    pub(crate) at: Mono,
    /// The timeout the deadline was computed from.
    pub(crate) limit: Duration,
    /// Set by the handler when it stopped its work at the deadline, so
    /// the worker counts the timeout.
    expired: AtomicBool,
}

impl HandlerDeadline {
    /// When a wait of the handler has to end, so that the handler can still
    /// answer and take the buttons off its messages.
    pub(crate) fn last_call(&self) -> Mono {
        let margin = LAST_CALL.min(self.limit / 10);
        self.at.checked_sub(margin).unwrap_or(self.at)
    }

    /// Records that the handler's work was cancelled at the deadline.
    pub(crate) fn expire(&self) {
        self.expired.store(true, Ordering::Relaxed);
    }

    fn is_expired(&self) -> bool {
        self.expired.load(Ordering::Relaxed)
    }
}

/// The settings of interactions no route sets anything for.
fn fallback_settings(config: &WorkerConfig) -> ResponseSettings {
    ResponseSettings::new()
        .defer(match (config.auto_defer, config.ephemeral_defer) {
            (false, _) => Defer::Off,
            (true, false) => Defer::Auto,
            (true, true) => Defer::Ephemeral,
        })
        .ephemeral(false)
}

/// What a gateway proxy may defer for `handler`, with `fallback` for what
/// no route sets, if it is a router; nothing is known about other
/// handlers.
#[cfg(feature = "redis-broker")]
fn router_defer_registry(
    handler: &dyn std::any::Any,
    fallback: ResponseSettings,
) -> Option<rda_redis::broker::claims::DeferRegistry> {
    use super::router::Router;
    handler
        .downcast_ref::<Router>()
        .or_else(|| {
            handler
                .downcast_ref::<Arc<Router>>()
                .map(|router| &**router)
        })
        .map(|router| router.defer_registry(fallback))
}

/// The shared values of `handler` if it is a router.
fn router_states(handler: &dyn std::any::Any) -> Option<States> {
    use super::router::Router;
    handler
        .downcast_ref::<Router>()
        .or_else(|| {
            handler
                .downcast_ref::<Arc<Router>>()
                .map(|router| &**router)
        })
        .map(Router::states)
}

/// What comes after the interaction middleware: a wait for the interaction,
/// a View or the handler. For handlers that wrap a
/// [`Router`](super::router::Router).
#[doc(hidden)]
pub struct Onward(Box<dyn SendFnOnce<IncomingInteraction, BoxFuture<'static, ()>>>);

impl Onward {
    /// Runs `work` for the interaction.
    pub fn new(
        work: impl FnOnce(IncomingInteraction) -> BoxFuture<'static, ()> + MaybeSend + 'static,
    ) -> Self {
        Self(Box::new(work))
    }

    /// Goes on with `interaction`.
    pub fn run(self, interaction: IncomingInteraction) -> BoxFuture<'static, ()> {
        (self.0)(interaction)
    }
}

impl fmt::Debug for Onward {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Onward").finish_non_exhaustive()
    }
}

/// Runs the handler for one interaction.
pub trait InteractionHandler: MaybeSend + MaybeSync + 'static {
    /// The work for `interaction`.
    fn handle(&self, interaction: IncomingInteraction) -> BoxFuture<'static, ()>;

    /// How `interaction` is answered by default; unset fields fall back
    /// to the [`WorkerConfig`]. Called by the worker before it waits for
    /// a free slot, so it must be quick. Default: nothing set.
    fn settings(&self, interaction: &IncomingInteraction) -> ResponseSettings {
        let _ = interaction;
        ResponseSettings::new()
    }

    /// The work for a click on an in-memory View's component (a custom ID
    /// starting with [`VIEW_PREFIX`](super::view::VIEW_PREFIX)), which
    /// `views` runs instead of a route. Default: run it with
    /// [`Views::dispatch`] and answer an error with
    /// [`present_error`](super::router::present_error). A
    /// [`Router`](super::router::Router) hands the error to its error
    /// handlers first.
    fn handle_view(
        &self,
        interaction: IncomingInteraction,
        views: Views,
    ) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            let responder = interaction.responder.clone();
            if let Err(error) = views.dispatch(interaction).await {
                super::router::log_handler_error(Some("view"), &error);
                super::router::present_error(&responder, &error).await;
            }
        })
    }

    /// Whether [`enter`](Self::enter) does anything; asked once.
    #[doc(hidden)]
    fn has_interaction_middleware(&self) -> bool {
        false
    }

    /// Runs `onward` for `interaction` inside the interaction middleware
    /// ([`point::Interaction`](crate::middleware::point::Interaction)).
    #[doc(hidden)]
    fn enter(&self, interaction: IncomingInteraction, onward: Onward) -> BoxFuture<'static, ()> {
        onward.run(interaction)
    }
}

impl<F, Fut> InteractionHandler for F
where
    F: Fn(IncomingInteraction) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = ()> + MaybeSend + 'static,
{
    fn handle(&self, interaction: IncomingInteraction) -> BoxFuture<'static, ()> {
        Box::pin(self(interaction))
    }
}

impl<H: InteractionHandler> InteractionHandler for Arc<H> {
    fn handle(&self, interaction: IncomingInteraction) -> BoxFuture<'static, ()> {
        (**self).handle(interaction)
    }

    fn settings(&self, interaction: &IncomingInteraction) -> ResponseSettings {
        (**self).settings(interaction)
    }

    fn handle_view(
        &self,
        interaction: IncomingInteraction,
        views: Views,
    ) -> BoxFuture<'static, ()> {
        (**self).handle_view(interaction, views)
    }

    fn has_interaction_middleware(&self) -> bool {
        (**self).has_interaction_middleware()
    }

    fn enter(&self, interaction: IncomingInteraction, onward: Onward) -> BoxFuture<'static, ()> {
        (**self).enter(interaction, onward)
    }
}

/// Settings of an [`InteractionWorker`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct WorkerConfig {
    /// The most interaction handlers running at once. Default 128. A
    /// handler that waits for a user in one of the framework's waits (a
    /// prompt, a modal, a click) does not count while it waits.
    pub max_concurrent: NonZeroUsize,
    /// How long a handler may run. Default 14 minutes; autocomplete
    /// handlers always get [`AUTOCOMPLETE_TIMEOUT`].
    ///
    /// A [`Router`](super::router::Router) cancels a handler that runs
    /// longer and passes an
    /// [`ErrorKind::HandlerTimeout`](crate::error::ErrorKind::HandlerTimeout) error to
    /// its error handlers, which get ten more seconds to answer. Other
    /// handlers, and error handlers that are still running then, are
    /// cancelled after those ten seconds and the user gets a short
    /// generic note.
    pub timeout: Duration,
    /// Whether to defer interactions that have no answer after 2.5 s.
    /// Default on. A command's `defer` setting overrides it.
    pub auto_defer: bool,
    /// Whether an automatic defer with a placeholder is ephemeral. Default
    /// off.
    pub ephemeral_defer: bool,
    /// Collectors waiting for components and modals (see
    /// [`collect`](crate::interaction::collect)). An interaction a waiter
    /// claims goes to it instead of the handler. Default none.
    #[cfg(feature = "gateway")]
    pub waiters: Option<Registry<IncomingInteraction>>,
    /// Open in-memory Views. Clicks on View components (custom IDs
    /// starting with `v:`) go to them instead of the handler, and
    /// handlers open Views here (see
    /// [`Ctx::reply_view`](super::ctx::Ctx::reply_view)). Default none:
    /// the worker then keeps a store of its own whose Views close after
    /// [`DEFAULT_VIEW_TIMEOUT`](super::view::DEFAULT_VIEW_TIMEOUT)
    /// without clicks. Set it to share one store between workers or to
    /// choose another timeout.
    pub views: Option<Views>,
    /// The clock skew estimate. The worker records every interaction's
    /// creation time in it and, while it is valid, defers interactions
    /// that were already old on arrival earlier than 2.5 s after receipt.
    /// Default none: the worker then keeps an estimate of its own, fed
    /// only by interactions. A [`Client`] passes
    /// its own, which `MESSAGE_CREATE` events feed too.
    ///
    #[cfg_attr(feature = "gateway", doc = "[`Client`]: crate::client::Client")]
    #[cfg_attr(not(feature = "gateway"), doc = "[`Client`]: crate#feature-flags")]
    pub clock_skew: Option<ClockSkewTracker>,
    /// Told when an interaction is over, for the test client of `rda-test`.
    #[cfg(feature = "gateway")]
    pub(crate) watch: Option<Watch>,
}

/// Called with the ID of each interaction once its handler has ended, or with
/// `true` once a waiting handler has taken it.
#[cfg(feature = "gateway")]
#[derive(Clone)]
pub(crate) struct Watch(pub(crate) Arc<dyn Fn(InteractionId, bool) + Send + Sync>);

#[cfg(feature = "gateway")]
impl std::fmt::Debug for Watch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Watch")
    }
}

/// Reports the end of a handler to a [`Watch`], however it ends: when the
/// last clone of its `Arc` goes.
#[cfg(feature = "gateway")]
struct Watched {
    watch: Option<Watch>,
    id: InteractionId,
    /// Whether a waiting handler took the interaction, which is reported at
    /// once.
    claimed: AtomicBool,
}

#[cfg(feature = "gateway")]
impl Watched {
    fn claim(&self) {
        self.claimed.store(true, Ordering::Relaxed);
        if let Some(watch) = &self.watch {
            (watch.0)(self.id, true);
        }
    }
}

#[cfg(feature = "gateway")]
impl Drop for Watched {
    fn drop(&mut self) {
        if let Some(watch) = &self.watch
            && !self.claimed.load(Ordering::Relaxed)
        {
            (watch.0)(self.id, false);
        }
    }
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            max_concurrent: DEFAULT_MAX_CONCURRENT_INTERACTIONS,
            timeout: DEFAULT_INTERACTION_TIMEOUT,
            auto_defer: true,
            ephemeral_defer: false,
            #[cfg(feature = "gateway")]
            waiters: None,
            views: None,
            clock_skew: None,
            #[cfg(feature = "gateway")]
            watch: None,
        }
    }
}

/// Counters of an [`InteractionWorker`].
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct WorkerStats {
    /// Interactions handed to the handler.
    pub handled: u64,
    /// Interactions a collector claimed.
    pub claimed: u64,
    /// Frames whose core could not be read; they cannot be answered.
    pub malformed: u64,
    /// Interactions of a type the worker does not handle (pings over the
    /// gateway, or types newer than RDA); nothing answers them.
    pub unknown_kind: u64,
    /// Handlers that panicked.
    pub panics: u64,
    /// Handlers cancelled after their timeout, by the router or by the
    /// worker.
    pub timeouts: u64,
    /// Interactions with a part RDA could not read (in the data, the
    /// details or the entitlements): the
    /// `interaction_parse_partial_total` metric. Their handlers ran with
    /// that part [`Unparsed`](rda_model::interaction::Parsed::Unparsed) or
    /// `None`.
    /// A count that keeps rising means Discord changed a payload this
    /// version does not handle; update RDA.
    pub parse_partial: u64,
}

/// Takes interaction frames and runs a handler for each. See the
/// [module docs](crate::interaction). Cloning gives another handle to the
/// same worker.
#[derive(Clone)]
pub struct InteractionWorker {
    inner: Arc<Inner>,
    /// Where the handlers run.
    tracker: TaskTracker,
}

/// An [`InteractionWorker`] that may be gone; from
/// [`InteractionWorker::downgrade`].
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(crate) struct WeakWorker {
    inner: std::sync::Weak<Inner>,
    tracker: TaskTracker,
}

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
impl WeakWorker {
    pub(crate) fn upgrade(&self) -> Option<InteractionWorker> {
        Some(InteractionWorker {
            inner: self.inner.upgrade()?,
            tracker: self.tracker.clone(),
        })
    }
}

/// What the worker knows about an interaction it started.
struct Started {
    /// The trace the source carried.
    trace: Option<TraceContext>,
    /// When the work is cancelled.
    cutoff: Mono,
    #[cfg(feature = "gateway")]
    watched: Arc<Watched>,
}

struct Inner {
    http: Http,
    handler: Arc<dyn InteractionHandler>,
    /// The shared values of the handler when it is a
    /// [`Router`](super::router::Router): every interaction carries them
    /// from the start, so what the worker and the Views answer without
    /// the router (an expired View, a handler that panicked) is
    /// translated like the router's answers.
    states: States,
    clock: Arc<dyn Clock>,
    permits: Arc<Semaphore>,
    config: WorkerConfig,
    /// When the log last said that the pool is full.
    full_pool_warned: std::sync::Mutex<Option<Mono>>,
    /// Whether the handler has interaction middleware.
    entered: bool,
    handled: AtomicU64,
    claimed: AtomicU64,
    malformed: AtomicU64,
    unknown_kind: AtomicU64,
    panics: AtomicU64,
    timeouts: AtomicU64,
    parse_partial: AtomicU64,
    /// The claim each responder takes before its initial response, on a
    /// worker whose gateway proxy may defer interactions.
    #[cfg(feature = "redis-broker")]
    claim: std::sync::OnceLock<super::responder::ClaimHook>,
    /// What a gateway proxy may defer for this worker, when the handler is
    /// a router.
    #[cfg(feature = "redis-broker")]
    defer_registry: Option<rda_redis::broker::claims::DeferRegistry>,
}

/// How long an interaction waits for a place among the running handlers
/// before the log says that the pool is full.
const FULL_POOL_WARNING: Duration = Duration::from_secs(1);

/// The shortest time between two such warnings.
const FULL_POOL_WARNING_PAUSE: Duration = Duration::from_secs(60);

impl Inner {
    /// Waits for a place among the running handlers, and warns when that
    /// takes long.
    async fn free_place(&self) -> OwnedSemaphorePermit {
        if let Some(permit) = self.permits.try_acquire_arc() {
            return permit;
        }
        let mut place = std::pin::pin!(self.permits.acquire_arc());
        match first(place.as_mut(), self.clock.sleep(FULL_POOL_WARNING)).await {
            Either::Left(permit) => permit,
            Either::Right(()) => {
                self.warn_of_full_pool();
                place.await
            }
        }
    }

    fn warn_of_full_pool(&self) {
        let now = self.clock.mono();
        {
            let mut warned = self
                .full_pool_warned
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if warned.is_some_and(|at| now < at.saturating_add(FULL_POOL_WARNING_PAUSE)) {
                return;
            }
            *warned = Some(now);
        }
        tracing::warn!(
            limit = self.config.max_concurrent.get(),
            "commands and clicks wait because as many interaction handlers as allowed are \
             running; look for slow handlers, or raise the limit with \
             `max_concurrent_interactions` of the bot's builder"
        );
    }
}

impl fmt::Debug for InteractionWorker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InteractionWorker")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

impl InteractionWorker {
    /// A worker that answers with `http` and runs `handler` for every
    /// interaction, in tasks of `tracker`. Without
    /// [`WorkerConfig::views`] it opens a View store of its own, timed
    /// by `clock`, whose expiry tasks run in `tracker`.
    ///
    /// When `handler` is a [`Router`](super::router::Router) (or an
    /// `Arc` of one), the notes the worker and the Views send on their
    /// own, such as "This menu expired.", use the router's
    /// translations too.
    pub fn new(
        http: Http,
        handler: impl InteractionHandler,
        clock: Arc<dyn Clock>,
        tracker: TaskTracker,
        mut config: WorkerConfig,
    ) -> Self {
        if config.clock_skew.is_none() {
            config.clock_skew = Some(ClockSkewTracker::new(Arc::clone(&clock)));
        }
        if config.views.is_none() {
            config.views = Some(Views::new(
                Arc::clone(&clock),
                tracker.clone(),
                super::view::DEFAULT_VIEW_TIMEOUT,
            ));
        }
        let states = router_states(&handler).unwrap_or_default();
        #[cfg(feature = "redis-broker")]
        let defer_registry = router_defer_registry(&handler, fallback_settings(&config));
        Self {
            inner: Arc::new(Inner {
                #[cfg(feature = "redis-broker")]
                claim: std::sync::OnceLock::new(),
                #[cfg(feature = "redis-broker")]
                defer_registry,
                http,
                states,
                entered: handler.has_interaction_middleware(),
                handler: Arc::new(handler),
                clock,
                permits: Arc::new(Semaphore::new(config.max_concurrent.get())),
                config,
                full_pool_warned: std::sync::Mutex::new(None),
                handled: AtomicU64::new(0),
                claimed: AtomicU64::new(0),
                malformed: AtomicU64::new(0),
                unknown_kind: AtomicU64::new(0),
                panics: AtomicU64::new(0),
                timeouts: AtomicU64::new(0),
                parse_partial: AtomicU64::new(0),
            }),
            tracker,
        }
    }

    /// The same worker with the handlers it starts, and their background
    /// work, in `tracker`.
    #[cfg(all(feature = "worker-09", target_arch = "wasm32"))]
    pub(crate) fn in_tracker(&self, tracker: TaskTracker) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            tracker,
        }
    }

    /// Connects the worker to its Redis source's interaction claims: every
    /// responder takes the interaction's claim before its initial
    /// response, and the source publishes the worker's defer registry for
    /// the gateway proxy. Only the first call counts.
    #[cfg(feature = "redis-broker")]
    pub(crate) fn link_claims(&self, link: &crate::broker::ClaimLink) {
        if self.inner.claim.set(link.hook()).is_ok() {
            link.set_registry(self.inner.defer_registry.clone());
        }
    }

    /// The worker's counters.
    pub fn stats(&self) -> WorkerStats {
        let inner = &self.inner;
        WorkerStats {
            handled: inner.handled.load(Ordering::Relaxed),
            claimed: inner.claimed.load(Ordering::Relaxed),
            malformed: inner.malformed.load(Ordering::Relaxed),
            unknown_kind: inner.unknown_kind.load(Ordering::Relaxed),
            panics: inner.panics.load(Ordering::Relaxed),
            timeouts: inner.timeouts.load(Ordering::Relaxed),
            parse_partial: inner.parse_partial.load(Ordering::Relaxed),
        }
    }

    /// Takes frames from `frames` until it closes or `cancel` fires, then
    /// ends every open collector with
    /// [`EndReason::Shutdown`](rda_gateway::waiter::EndReason::Shutdown):
    /// no more interactions will feed them, so handlers waiting for a
    /// click stop waiting instead of holding up the shutdown.
    #[cfg(feature = "gateway")]
    pub async fn run(&self, mut frames: mpsc::Receiver<InteractionFrame>, cancel: Cancellation) {
        while let Some(Some(frame)) = cancel.run_until_cancelled(frames.recv()).await {
            self.accept(frame);
        }
        if let Some(waiters) = &self.inner.config.waiters {
            waiters.shutdown();
        }
    }

    /// Reads one frame and, if it is an interaction the worker handles,
    /// starts its handler.
    #[cfg(feature = "gateway")]
    pub fn accept(&self, frame: InteractionFrame) {
        let inner = &self.inner;
        let InteractionFrame {
            shard,
            frame: bytes,
            received_at,
            seq,
            trace,
            ..
        } = frame;
        let parsed = peek(&bytes)
            .ok()
            .and_then(|envelope| envelope.data)
            .and_then(|range| RawValue::from_json(&mut bytes[range].to_vec()).ok())
            .and_then(|payload| InteractionCore::parse(&payload).map(|core| (core, payload)));
        // The sequence number is complete once the frame is read: handling
        // an interaction never holds the watermark back.
        drop(seq);
        let Some(((core, token), payload)) = parsed else {
            inner.malformed.fetch_add(1, Ordering::Relaxed);
            return;
        };
        let _ = self.start(
            shard,
            core,
            token,
            payload,
            received_at,
            trace,
            Origin::Gateway,
        );
    }

    /// Starts the handler for an interaction received over HTTP, whose
    /// initial response must be the HTTP response body: returns its
    /// responder and the channel the initial response arrives on, or
    /// `None` (counted) when the payload is not an interaction the worker
    /// handles. Recorded as shard 0.
    #[cfg(feature = "http-mode")]
    pub(crate) fn accept_http(
        &self,
        payload: RawValue,
        received_at: Mono,
    ) -> Option<HttpBodyHandle> {
        let Some((core, token)) = InteractionCore::parse(&payload) else {
            self.inner.malformed.fetch_add(1, Ordering::Relaxed);
            return None;
        };
        self.start(0, core, token, payload, received_at, None, Origin::Http)
    }

    /// Starts the handler for an interaction the program made itself, whose
    /// requests `local` answers. Recorded as shard 0.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn accept_local(
        &self,
        payload: RawValue,
        received_at: Mono,
        local: rda_http::local::LocalToken,
    ) {
        if let Some((core, token)) = InteractionCore::parse(&payload) {
            let origin = Origin::Local(local);
            let _ = self.start(0, core, token, payload, received_at, None, origin);
        }
    }

    /// The REST client it answers with.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn http(&self) -> &Http {
        &self.inner.http
    }

    /// The shared values of its handler.
    #[cfg(all(feature = "gateway", feature = "cache", not(target_arch = "wasm32")))]
    pub(crate) fn states(&self) -> &States {
        &self.inner.states
    }

    /// A handle that does not keep the worker alive.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn downgrade(&self) -> WeakWorker {
        WeakWorker {
            inner: Arc::downgrade(&self.inner),
            tracker: self.tracker.clone(),
        }
    }

    /// Builds the interaction, arms its automatic defer and starts its
    /// handler. For [`Origin::Http`], the initial response goes to the
    /// returned channel instead of a REST callback.
    #[allow(clippy::too_many_arguments)] // internal; each argument is distinct
    fn start(
        &self,
        shard: u32,
        core: InteractionCore,
        token: String,
        payload: RawValue,
        received_at: Mono,
        trace: Option<TraceContext>,
        origin: Origin,
    ) -> Option<HttpBodyHandle> {
        let inner = &self.inner;
        let kind = match core.kind {
            InteractionType::ApplicationCommand => InteractionKind::Command,
            InteractionType::MessageComponent => InteractionKind::Component,
            InteractionType::ModalSubmit => InteractionKind::ModalSubmit,
            InteractionType::ApplicationCommandAutocomplete => InteractionKind::Autocomplete,
            _ => {
                inner.unknown_kind.fetch_add(1, Ordering::Relaxed);
                return None;
            }
        };
        let mut target =
            InteractionTarget::new(core.id, core.application_id, token, kind, received_at);
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        let from_discord = !matches!(origin, Origin::Local(_));
        #[cfg(not(all(feature = "gateway", not(target_arch = "wasm32"))))]
        let from_discord = true;
        // The ID of the program's own interaction says nothing about
        // Discord's clock.
        if let Some(skew) = &inner.config.clock_skew
            && from_discord
        {
            // The interaction ID's time is when Discord created it.
            let created_at = core.id.created_at().to_wall();
            skew.record(shard, received_at, created_at);
            // The latest REST response's `Date` cross-checks the estimate.
            if let Some(date) = inner.http.server_date() {
                skew.record_server_date(date.received, date.date);
            }
            if let Some(age) = skew.age_at_receipt(received_at, created_at) {
                target = target.age_at_receipt(age);
            }
        }
        if let Some(message) = core.message_id {
            target = target.source_message(message);
        }
        let responder = Responder::new(
            inner.http.clone(),
            target,
            Arc::clone(&inner.clock),
            self.tracker.clone(),
        );
        #[cfg(feature = "redis-broker")]
        if let Some(claim) = inner.claim.get()
            && from_discord
        {
            responder.set_claim(Arc::clone(claim));
        }
        // Before anything can answer: the automatic defer is armed below.
        let body = match origin {
            Origin::Gateway => None,
            Origin::Http => Some((responder.clone(), responder.initial_in_http_body())),
            #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
            Origin::Local(token) => {
                responder.keep_local(token);
                None
            }
        };
        let timeout = if kind == InteractionKind::Autocomplete {
            AUTOCOMPLETE_TIMEOUT
        } else {
            inner.config.timeout
        };
        let deadline = received_at.saturating_add(timeout);
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Responding to an Interaction": the initial response is due
        // within 3 seconds, and an autocomplete request has no other.
        let cutoff = if kind == InteractionKind::Autocomplete {
            deadline
        } else {
            deadline.saturating_add(ERROR_GRACE)
        };
        // The second stage: never fails, keeps what it cannot read raw,
        // and counts what it tolerated in the client's drift metrics.
        let mut report = DecodeReport::new();
        let data = InteractionData::parse_borrowed(core.kind, payload.get("data"), &mut report)
            .with_guild_id(core.guild_id);
        let details = InteractionDetails::parse_reported(&payload, &mut report);
        let (entitlements, odd_entitlements) =
            read_entitlements(payload.get("entitlements"), &mut report);
        let (invoker, odd_invoker) =
            read_invoker(&payload, core.user_id, core.guild_id, &mut report);
        if let Some(sink) = inner.http.metrics() {
            report.record(&**sink);
        }
        let unparsed =
            data.unparsed_fields() + details.unparsed_fields() + odd_entitlements + odd_invoker;
        if unparsed > 0 {
            inner.parse_partial.fetch_add(1, Ordering::Relaxed);
            crate::observe::count(
                &inner.http,
                rda_base::metrics::INTERACTION_PARSE_PARTIAL_TOTAL,
            );
            tracing::debug!(
                kind = ?core.kind,
                name = core.name.as_deref(),
                unparsed,
                "parts of the interaction could not be read",
            );
        }
        let interaction = IncomingInteraction {
            shard,
            core,
            payload,
            parts: Arc::new(Parts {
                data,
                details,
                entitlements,
                invoker,
                message: std::sync::OnceLock::new(),
            }),
            responder,
            states: inner.states.clone(),
            #[cfg(feature = "gateway")]
            waiters: inner.config.waiters.clone(),
            views: inner.config.views.clone(),
            view_click: None,
            deadline: Some(Arc::new(HandlerDeadline {
                at: deadline,
                limit: timeout,
                expired: AtomicBool::new(false),
            })),
            origin: None,
            opener: None,
            this_use: Arc::default(),
        };
        let fallback = fallback_settings(&inner.config);
        let settings = inner.handler.settings(&interaction).or(fallback);
        let ephemeral = settings.ephemeral == Some(true);
        interaction.responder.set_ephemeral_by_default(ephemeral);
        match settings.defer {
            // Armed before the handler waits for a permit: time in the pool
            // counts against the deadline too.
            Some(Defer::Auto) => interaction.responder.arm_auto_defer(ephemeral),
            Some(Defer::Ephemeral) => interaction.responder.arm_auto_defer(true),
            Some(Defer::Reply) => interaction.responder.arm_auto_defer_reply(ephemeral),
            _ => {}
        }
        #[cfg(feature = "gateway")]
        let watched = Arc::new(Watched {
            watch: inner.config.watch.clone(),
            id: interaction.core.id,
            claimed: AtomicBool::new(false),
        });
        let start = Started {
            trace,
            cutoff,
            #[cfg(feature = "gateway")]
            watched,
        };
        if !inner.entered {
            if let Some(work) = self.go_on(interaction, start) {
                drop(self.tracker.spawn(work));
            }
            return body;
        }
        let worker = self.clone();
        drop(self.tracker.spawn(async move {
            // Held to the end: the interaction is over after the answer to
            // one a middleware stopped, too.
            #[cfg(feature = "gateway")]
            let _watched = Arc::clone(&start.watched);
            let inner = Arc::clone(&worker.inner);
            let responder = interaction.responder.clone();
            let translator =
                crate::texts::Translator::new(&interaction.states, &interaction.payload);
            let onward = Onward::new(move |interaction| {
                worker
                    .go_on(interaction, start)
                    .unwrap_or_else(|| Box::pin(async {}))
            });
            let work = CatchUnwind(inner.handler.enter(interaction, onward));
            // The handler has a limit of its own, which ends first; this one
            // is for the middleware.
            let limit = inner.clock.sleep_until(cutoff.saturating_add(ERROR_GRACE));
            match first(work, limit).await {
                Either::Left(Ok(())) => {}
                Either::Left(Err(())) => {
                    inner.panics.fetch_add(1, Ordering::Relaxed);
                    responder.answer_failure(&translator).await;
                }
                Either::Right(()) => {
                    inner.timeouts.fetch_add(1, Ordering::Relaxed);
                    responder.answer_failure(&translator).await;
                }
            }
        }));
        body
    }

    /// Hands `interaction` to the handler that waits for it (`None` then),
    /// or gives the work of its View or its handler, to run in a task.
    fn go_on(
        &self,
        interaction: IncomingInteraction,
        start: Started,
    ) -> Option<BoxFuture<'static, ()>> {
        let inner = &self.inner;
        // Waiters first: a handler waiting for this click must get it even
        // if the pool is busy with handlers.
        #[cfg(feature = "gateway")]
        let interaction = match &inner.config.waiters {
            Some(waiters) if !waiters.is_empty() => {
                let mut keys = Vec::with_capacity(3);
                if let Some(message) = interaction.core.message_id {
                    keys.push(WaitKey::Message(message));
                }
                if let Some(custom_id) = &interaction.core.custom_id {
                    keys.push(WaitKey::CustomId(custom_id.clone()));
                    if let Some(prompt) = super::collect::prompt_of(custom_id) {
                        keys.push(WaitKey::CustomId(prompt.to_owned()));
                    }
                }
                match waiters.feed_exclusive(&keys, interaction) {
                    Ok(()) => {
                        inner.claimed.fetch_add(1, Ordering::Relaxed);
                        start.watched.claim();
                        return None;
                    }
                    Err(interaction) => interaction,
                }
            }
            _ => interaction,
        };
        inner.handled.fetch_add(1, Ordering::Relaxed);
        let inner = Arc::clone(inner);
        let cancel = self.tracker.cancellation().clone();
        Some(Box::pin(async move {
            let Started {
                trace,
                cutoff,
                #[cfg(feature = "gateway")]
                    watched: _watched,
            } = start;
            let responder = interaction.responder.clone();
            let translator =
                crate::texts::Translator::new(&interaction.states, &interaction.payload);
            let Some(permit) = cancel.run_until_cancelled(inner.free_place()).await else {
                // The bot shuts down before a handler slot came free: the
                // handler never runs, so tell the user rather than leave
                // the interaction to fail without a word.
                responder.answer_failure(&translator).await;
                return;
            };
            let handler_deadline = interaction.deadline.clone();
            let last_call = handler_deadline
                .as_ref()
                .map(|deadline| crate::waiting::LastCall {
                    at: deadline.last_call(),
                    clock: Arc::clone(&inner.clock),
                });
            // The command name, never the custom ID: custom IDs can carry
            // data the bot put there.
            let span = tracing::info_span!(
                "handler",
                kind = ?interaction.core.kind,
                name = interaction.core.name.as_deref(),
                command = interaction.command_path().as_deref(),
                shard = interaction.shard,
                guild = interaction.core.guild_id.map(|id| id.get()),
                interaction = interaction.core.id.get(),
                trace_id = tracing::field::Empty,
            );
            // The interaction continues the trace its source carried, if
            // any; its errors take their reference from the trace.
            let trace = crate::traces::begin(&span, trace);
            let to_view = interaction
                .core
                .custom_id
                .as_deref()
                .is_some_and(Views::is_view_id);
            let work = match &inner.config.views {
                Some(views) if to_view => inner.handler.handle_view(interaction, views.clone()),
                _ => inner.handler.handle(interaction),
            };
            // A handler that waits for the user (a prompt, a modal, a
            // click) does not keep others from running.
            let handler = CatchUnwind(Box::pin(crate::waiting::without_permit_while_waiting(
                trace.scope(work).instrument(span),
                permit,
                Arc::clone(&inner.permits),
                last_call,
            )));
            let (failed, timed_out) = match first(handler, inner.clock.sleep_until(cutoff)).await {
                Either::Left(result) => {
                    let panicked = result.is_err();
                    if panicked {
                        inner.panics.fetch_add(1, Ordering::Relaxed);
                    }
                    (panicked, false)
                }
                Either::Right(()) => (true, true),
            };
            if timed_out || handler_deadline.is_some_and(|deadline| deadline.is_expired()) {
                inner.timeouts.fetch_add(1, Ordering::Relaxed);
            }
            if failed {
                responder.answer_failure(&translator).await;
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rda_model::decode::Degradation;
    use rda_model::id::GuildId;
    use rda_model::id::UserId;
    use rda_model::interaction::Parsed;
    use rda_model::permissions::Permissions;

    fn payload(json: &str) -> RawValue {
        RawValue::from_json(&mut json.as_bytes().to_vec()).unwrap()
    }

    fn user_id(id: u64) -> Option<UserId> {
        UserId::new(id)
    }

    #[test]
    fn a_dm_invoker_is_the_user() {
        let payload = payload(r#"{"user": {"id": "7", "username": "ada", "discriminator": "0"}}"#);
        let (invoker, unparsed) = read_invoker(
            &payload,
            user_id(7),
            GuildId::new(5),
            &mut DecodeReport::new(),
        );
        let invoker = invoker.unwrap();
        assert_eq!(unparsed, 0);
        assert_eq!(invoker.user.username, "ada");
        assert!(invoker.member.is_none());
    }

    #[test]
    fn a_guild_invoker_has_the_member_and_its_permissions() {
        let payload = payload(
            r#"{"member": {"user": {"id": "7", "username": "ada", "discriminator": "0"},
                "nick": "Ada", "roles": ["9"], "joined_at": null, "flags": 0,
                "deaf": false, "mute": false, "permissions": "2048"}}"#,
        );
        let (invoker, unparsed) = read_invoker(
            &payload,
            user_id(7),
            GuildId::new(5),
            &mut DecodeReport::new(),
        );
        let invoker = invoker.unwrap();
        assert_eq!(unparsed, 0);
        assert_eq!(invoker.user.username, "ada");
        let member = invoker.member.as_ref().unwrap();
        assert_eq!(member.display_name(), "Ada");
        assert_eq!(member.user.id.get(), 7);
        assert_eq!(member.permissions, Some(Permissions::SEND_MESSAGES));
    }

    #[test]
    fn an_unreadable_user_keeps_its_id_and_an_unreadable_member_is_left_out() {
        let payload =
            payload(r#"{"member": {"user": {"id": "7", "username": 5}, "roles": "none"}}"#);
        let mut report = DecodeReport::new();
        let (invoker, unparsed) = read_invoker(&payload, user_id(7), GuildId::new(5), &mut report);
        let invoker = invoker.unwrap();
        assert_eq!(unparsed, 2);
        let missing = |field| Degradation::missing_field("Interaction", field);
        assert_eq!(report.count(missing("user")), 1);
        assert_eq!(report.count(missing("member")), 1);
        assert_eq!(invoker.user.id.get(), 7);
        assert!(invoker.user.username.is_empty());
        assert!(invoker.member.is_none());
    }

    #[test]
    fn unreadable_entitlements_are_kept_raw_and_counted() {
        // discord: developers/resources/entitlement.mdx, "Entitlement
        // Object": `sku_id` is a snowflake.
        let items = payload(
            r#"[{"id":"20","sku_id":"21","application_id":"3","user_id":"42","type":8,
                "deleted":false,"consumed":false},
               {"id":"22","sku_id":true,"application_id":"3","type":8,"deleted":false}]"#,
        );
        let mut report = DecodeReport::new();
        let (entitlements, unparsed) = read_entitlements(Some(&items), &mut report);
        assert!(matches!(
            entitlements[..],
            [Parsed::Value(_), Parsed::Unparsed(_)]
        ));
        assert_eq!(unparsed, 1);
        let dropped = Degradation::dropped_element("Entitlement");
        assert_eq!(report.count(dropped), 1);

        let (entitlements, unparsed) = read_entitlements(Some(&payload("7")), &mut report);
        assert!(entitlements.is_empty());
        assert_eq!(unparsed, 1);
        let missing = Degradation::missing_field("Interaction", "entitlements");
        assert_eq!(report.count(missing), 1);
        assert_eq!(report.total(), 2, "{report:?}");
    }

    #[test]
    fn a_ping_has_no_invoker() {
        let (invoker, unparsed) =
            read_invoker(&payload("{}"), None, None, &mut DecodeReport::new());
        assert!(invoker.is_none());
        assert_eq!(unparsed, 0);
    }
}
