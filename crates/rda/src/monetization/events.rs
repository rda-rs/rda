//! [`EntitlementEvents`]: one stream of entitlement changes from the
//! gateway, webhook events and reconciliation, each change delivered once.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_model::id::EntitlementId;
use rda_model::monetization::Entitlement;
use rda_model::timestamp::Timestamp;
use rda_store::{Expect, StoreError};

use crate::error::{Error, Result};
use crate::ext::AsHttp;
use crate::store::Store;
use crate::sync::{Either, Event, SharedFn, first};

/// How long a delivery whose handlers are running holds back the same
/// change from other sources. A claim older than this is taken to be left
/// by a stopped process, and the change is delivered again.
pub const DELIVERY_CLAIM: Duration = Duration::from_secs(10 * 60);

/// How long [`EntitlementEvents::deliver`] waits for a REST client: a
/// webhook event can arrive while the client is still starting.
pub const REST_CLIENT_WAIT: Duration = Duration::from_secs(2 * 60);

/// How many states of one entitlement are remembered.
const STATES_KEPT: usize = 8;

/// What happened to an entitlement.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EntitlementChange {
    /// A user or guild got the entitlement: bought the SKU, was given it,
    /// or a test entitlement was created (`ENTITLEMENT_CREATE`).
    Created,
    /// The entitlement changed (`ENTITLEMENT_UPDATE`, or a new state found
    /// by reconciliation). Discord sends `ENTITLEMENT_UPDATE` when a
    /// subscription ends: `ends_at` then says when. Renewals do not
    /// change the entitlement, and consuming one is not reported as an
    /// event; reconciliation reports a consumed entitlement it finds.
    // discord: developers/events/gateway-events.mdx, "Entitlement
    // Update": for subscriptions, sent only when the subscription ends.
    Updated,
    /// Discord deleted the entitlement: a refund, removal by Discord, or a
    /// deleted test entitlement (`ENTITLEMENT_DELETE`). Ended entitlements
    /// are not deleted.
    Deleted,
}

/// Where a change was seen first.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EntitlementSource {
    /// A gateway event.
    Gateway,
    /// A webhook event.
    Webhook,
    /// The periodic reconciliation, which lists entitlements from Discord
    /// and found a change no event reported.
    Reconciliation,
}

/// One change of an entitlement, delivered once whatever the number of
/// sources that report it. Passes as `via` to REST helpers
/// ([`AsHttp`]), for example to redeem it with a
/// [`ConsumableLedger`](super::ConsumableLedger).
#[derive(Clone)]
#[non_exhaustive]
pub struct EntitlementEvent {
    /// What happened.
    pub change: EntitlementChange,
    /// The entitlement as the source reported it. A webhook event carries
    /// no `starts_at` or `ends_at`; when the client's cache knows the
    /// entitlement, they are filled in from it before delivery, otherwise
    /// they stay empty (see [`is_active`](Self::is_active)).
    pub entitlement: Entitlement,
    /// Where the change was seen first.
    pub source: EntitlementSource,
    /// Whether `entitlement`'s `starts_at` and `ends_at` are the real
    /// ones: false for a webhook payload whose dates the cache could not
    /// supply.
    times_known: bool,
    http: Http,
}

impl EntitlementEvent {
    /// Whether the entitlement grants its SKU at `now` after this change;
    /// `None` when that cannot be told from what was delivered.
    ///
    /// - `Some(false)` for a [`Deleted`](EntitlementChange::Deleted)
    ///   change and for a deleted or consumed entitlement, whatever the
    ///   dates.
    /// - Otherwise, when the dates are known, the answer of
    ///   [`EntitlementExt::is_active`](super::EntitlementExt::is_active):
    ///   started and not ended. Gateway events and reconciliation carry
    ///   full entitlements; a webhook event's missing dates are taken
    ///   from the client's cache when it knows the entitlement.
    /// - A [`Created`](EntitlementChange::Created) change whose dates are
    ///   unknown counts as active: a new entitlement has no end yet.
    /// - `None` for any other change reported by a webhook event whose
    ///   dates neither the payload nor the cache gave, and for an
    ///   [`Updated`](EntitlementChange::Updated) change from a webhook
    ///   event whose cached copy has no end: Discord sends
    ///   `ENTITLEMENT_UPDATE` when a subscription ends, so such a change
    ///   most likely carries an end the cache does not know yet. Fetch
    ///   the entitlement (or wait for reconciliation) to decide.
    ///
    /// Take `now` from the client's clock (`event.as_http().clock().wall()`).
    pub fn is_active(&self, now: impl Into<Wall>) -> Option<bool> {
        let now = now.into();
        let entitlement = &self.entitlement;
        if self.change == EntitlementChange::Deleted
            || entitlement.deleted
            || entitlement.consumed == Some(true)
        {
            return Some(false);
        }
        if self.times_known || self.change == EntitlementChange::Created {
            // discord: developers/change-log.mdx, entitlement migration:
            // `ENTITLEMENT_CREATE` has a null `ends_at` for ongoing
            // subscriptions.
            return Some(super::in_force(
                false,
                false,
                entitlement.starts_at,
                entitlement.ends_at,
                now,
            ));
        }
        None
    }
}

impl AsHttp for EntitlementEvent {
    fn as_http(&self) -> &Http {
        &self.http
    }
}

impl fmt::Debug for EntitlementEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntitlementEvent")
            .field("change", &self.change)
            .field("entitlement", &self.entitlement)
            .field("source", &self.source)
            .field("times_known", &self.times_known)
            .finish_non_exhaustive()
    }
}

type Handler = Arc<dyn SharedFn<EntitlementEvent, BoxFuture<'static, Result>>>;

/// The entitlement stream: merges the changes reported by the gateway,
/// by webhook events and by reconciliation, and runs its handlers once
/// per change. Cheap to clone; register the handlers before cloning.
///
/// Discord reports an entitlement change on the gateway and, when webhook
/// events are set up, over HTTP as well, and retries webhook events it
/// thinks were lost. Neither carries an event ID, so a change is
/// recognized by the entitlement's ID and its state: `starts_at`,
/// `ends_at`, `deleted` and `consumed`. The states each entitlement went
/// through are kept in the [`Store`] (key `rda:entitlement:{id}`), so the
/// processes sharing it, and a restarted process, recognize them too.
/// These keys never expire: a forgotten entitlement would be delivered
/// again as created by the next reconciliation. They take a few dozen
/// bytes per entitlement.
///
/// Webhook events carry neither `starts_at` nor `ends_at`. A payload
/// without both says nothing about them: it is the same state as any
/// known one with the same `deleted` and `consumed`. So a webhook copy of
/// a change the gateway reported is a duplicate, whichever comes first;
/// but the end of a subscription reported only by a webhook event cannot
/// be told from its creation, and reaches the handlers through
/// reconciliation, which lists full entitlements.
///
/// - A state seen before is a **duplicate**: its handlers do not run
///   ([`duplicates`](Self::duplicates) counts them).
/// - A **create** for an entitlement whose later states were seen, and
///   any change after a delete, arrive out of order and are dropped as
///   stale.
/// - A change is marked delivered only after every handler returned
///   `Ok`. While its handlers run, copies of the same change from other
///   sources are dropped, not queued; a claim older than
///   [`DELIVERY_CLAIM`] counts as left by a stopped process.
/// - If a handler fails, or the process stops, the change stays
///   undelivered, and only a later copy delivers it. The gateway never
///   sends an event again, and the webhook receiver acknowledges an event
///   before its handlers run, so Discord does not retry it either: the
///   copy that comes for sure is the next
///   [reconciliation](Self::reconcile), which runs hourly by default
///   while the stream is attached to a client
///   ([`reconcile_every`](Self::reconcile_every)). With reconciliation,
///   handlers run at least once per change that is still visible in
///   Discord's listing; without it, a failed change is lost unless
///   another copy happens to arrive.
///
/// Feed it with
/// [`ClientBuilder::entitlement_events`]
/// (gateway; also gives it the client's REST client) and
/// `WebhookEvents::entitlement_events` (webhook events; served by an
/// `HttpBot`, which also gives it its REST client), or call
/// [`deliver`](Self::deliver) from your own receiver.
///
/// # Examples
///
/// ```no_run
/// # fn setup(store: rda::store::Store, coins: rda::model::id::SkuId) {
/// use rda::monetization::{ConsumableLedger, EntitlementChange, EntitlementEvents};
///
/// let ledger = ConsumableLedger::new(store.clone());
/// let events = EntitlementEvents::new(store).on(move |event| {
///     let ledger = ledger.clone();
///     async move {
///         if event.change == EntitlementChange::Created && event.entitlement.sku_id == coins {
///             ledger
///                 .redeem_event(&event, async |_| Ok(/* add coins */ ()))
///                 .await?;
///         }
///         Ok(())
///     }
/// });
/// # let _ = events;
/// # }
/// ```
///
#[cfg_attr(
    feature = "gateway",
    doc = "[`ClientBuilder::entitlement_events`]: crate::client::ClientBuilder::entitlement_events"
)]
#[cfg_attr(
    not(feature = "gateway"),
    doc = "[`ClientBuilder::entitlement_events`]: crate#feature-flags"
)]
#[derive(Clone)]
pub struct EntitlementEvents {
    store: Store,
    handlers: Arc<Vec<Handler>>,
    pub(super) shared: Arc<Shared>,
    /// How often the client runs reconciliation; `None`: never.
    pub(super) reconcile_every: Option<Duration>,
    /// The ledger whose unfinished credits each reconciliation pass
    /// finishes.
    pub(super) ledger: Option<super::ConsumableLedger>,
}

/// What every clone shares.
pub(super) struct Shared {
    /// The REST client, once attached.
    http: Mutex<Option<Http>>,
    /// Notified when the REST client is attached, so deliveries can wait
    /// for it.
    attached: Event,
    duplicates: AtomicU64,
    pub(super) reconciled: AtomicU64,
    /// The client's cache, repaired with the changes the gateway missed.
    #[cfg(feature = "cache")]
    cache: Mutex<Option<Arc<rda_cache::Cache>>>,
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            http: Mutex::default(),
            attached: Event::new(),
            duplicates: AtomicU64::default(),
            reconciled: AtomicU64::default(),
            #[cfg(feature = "cache")]
            cache: Mutex::default(),
        }
    }
}

impl fmt::Debug for EntitlementEvents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntitlementEvents")
            .field("handlers", &self.handlers.len())
            .field("duplicates", &self.duplicates())
            .finish_non_exhaustive()
    }
}

impl EntitlementEvents {
    /// A stream keeping its merge state in `store`. A [`Store::in_memory`]
    /// recognizes duplicates within this process only.
    pub fn new(store: Store) -> Self {
        Self {
            store,
            handlers: Arc::default(),
            shared: Arc::default(),
            reconcile_every: Some(super::DEFAULT_RECONCILE_INTERVAL),
            ledger: None,
        }
    }

    /// Runs `handler` for every change. Handlers run one after the other,
    /// in registration order; an error stops nothing, but marks the change
    /// undelivered (see the [type docs](Self)).
    pub fn on<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(EntitlementEvent) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future<Output = Result> + MaybeSend + 'static,
    {
        Arc::make_mut(&mut self.handlers).push(Arc::new(move |event| Box::pin(handler(event))));
        self
    }

    /// Gives the stream the REST client its events carry. The gateway
    /// client sets it when it runs, and an `HttpBot` serving the stream's
    /// webhook events when it starts serving (keeping one set here); a
    /// stream fed only by a standalone `WebhookEvents` server, or by
    /// [`deliver`](Self::deliver) calls of your own, needs it set here. It
    /// applies to every clone.
    #[must_use]
    pub fn http(self, http: Http) -> Self {
        self.attach(http);
        self
    }

    /// Sets the REST client for every clone.
    pub(crate) fn attach(&self, http: Http) {
        *self
            .shared
            .http
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(http);
        self.shared.attached.notify(usize::MAX);
    }

    /// Drops the REST client and the cache the client attached, when the
    /// client shuts down: the REST client's background task ends only once
    /// every clone of it is gone, and shutdown waits for it. A delivery
    /// after this waits for a REST client again.
    #[cfg(feature = "gateway")]
    pub(crate) fn detach(&self) {
        *self
            .shared
            .http
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        #[cfg(feature = "cache")]
        {
            *self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = None;
        }
    }

    /// Sets the REST client unless one is set already: an `HttpBot`
    /// serving the stream's webhook events gives it its own client this
    /// way without replacing one given with [`http`](Self::http).
    #[cfg(all(
        feature = "http-mode",
        feature = "webhook-events",
        not(target_arch = "wasm32")
    ))]
    pub(crate) fn attach_if_absent(&self, http: &Http) {
        let mut slot = self
            .shared
            .http
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            *slot = Some(http.clone());
            drop(slot);
            self.shared.attached.notify(usize::MAX);
        }
    }

    /// The store the stream keeps its state in.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// How many deliveries were recognized as duplicates (or stale) and
    /// suppressed, by every clone. The
    /// [`ENTITLEMENT_DUPLICATES_TOTAL`](crate::metrics::ENTITLEMENT_DUPLICATES_TOTAL)
    /// metric counts the same in the sink of the stream's REST client.
    pub fn duplicates(&self) -> u64 {
        self.shared.duplicates.load(Ordering::Relaxed)
    }

    /// Delivers `change` of `entitlement`, seen in `source`, to the
    /// handlers unless it is a duplicate. Returns whether the handlers ran.
    ///
    /// # Errors
    ///
    /// The store's error, an error when the stream got no REST client
    /// within [`REST_CLIENT_WAIT`] ([`http`](Self::http)), or the first
    /// error a handler returned (the change then stays undelivered).
    ///
    /// Without a REST client yet (a webhook event that arrived while the
    /// client is starting), it waits up to [`REST_CLIENT_WAIT`] for one.
    pub async fn deliver(
        &self,
        change: EntitlementChange,
        entitlement: Entitlement,
        source: EntitlementSource,
    ) -> Result<bool> {
        let http = self.wait_for_http().await?;
        self.deliver_via(http, change, entitlement, source).await
    }

    /// The REST client given with [`http`](Self::http) or by the client.
    pub(super) fn attached_http(&self) -> Result<Http> {
        self.shared
            .http
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .ok_or_else(no_rest_client)
    }

    /// [`attached_http`](Self::attached_http), waiting up to
    /// [`REST_CLIENT_WAIT`] for it.
    async fn wait_for_http(&self) -> Result<Http> {
        let timeout = self.store.clock().sleep(REST_CLIENT_WAIT);
        let attached = async {
            loop {
                // Listening before the check: an attach in between still
                // wakes the listener.
                let listener = self.shared.attached.listen();
                if let Ok(http) = self.attached_http() {
                    return http;
                }
                listener.await;
            }
        };
        match first(attached, timeout).await {
            Either::Left(http) => Ok(http),
            Either::Right(()) => Err(no_rest_client()),
        }
    }

    /// Gives the stream the client's cache, which it then repairs with
    /// the changes that did not come from the gateway.
    #[cfg(feature = "cache")]
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn attach_cache(&self, cache: Arc<rda_cache::Cache>) {
        *self
            .shared
            .cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(cache);
    }

    /// The `starts_at` and `ends_at` the client's cache knows for
    /// `entitlement`; `None` without a cache or when it does not know the
    /// entitlement.
    #[cfg_attr(not(feature = "cache"), allow(unused_variables))]
    fn cached_times(
        &self,
        entitlement: EntitlementId,
    ) -> Option<(Option<Timestamp>, Option<Timestamp>)> {
        #[cfg(feature = "cache")]
        {
            let cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()?;
            let cached = cache.entitlement(entitlement)?;
            Some((cached.starts_at, cached.ends_at))
        }
        #[cfg(not(feature = "cache"))]
        None
    }

    /// Applies `entitlement` after `change` to the client's cache, if
    /// the stream has one.
    #[cfg_attr(not(feature = "cache"), allow(unused_variables))]
    pub(super) fn repair_cache(&self, change: EntitlementChange, entitlement: &Entitlement) {
        #[cfg(feature = "cache")]
        {
            use rda_model::gateway::DispatchEvent;
            let cache = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(cache) = cache {
                let mut payload = Box::new(entitlement.clone());
                // A webhook payload carries no start or end: keep the
                // cached ones rather than erase them.
                if partial(entitlement)
                    && let Some(cached) = cache.entitlement(entitlement.id)
                {
                    payload.starts_at = cached.starts_at;
                    payload.ends_at = cached.ends_at;
                }
                let _ = cache.apply(&match change {
                    EntitlementChange::Deleted => DispatchEvent::EntitlementDelete(payload),
                    _ => DispatchEvent::EntitlementUpdate(payload),
                });
            }
        }
    }

    /// Records `entitlement`'s state as delivered without running the
    /// handlers.
    pub(super) async fn remember(&self, entitlement: &Entitlement) -> Result {
        let state = fingerprint(EntitlementChange::Updated, entitlement);
        let key = key(entitlement.id);
        if let Some(claim) = self.claim(&key, &state, EntitlementChange::Updated).await? {
            self.finish(&key, &claim, true).await?;
        }
        Ok(())
    }

    /// How far the changes of `entitlement` got.
    pub(super) async fn progress(&self, entitlement: EntitlementId) -> Result<Progress> {
        let (states, _) = self.read(&key(entitlement)).await?;
        Ok(if states.is_empty() {
            Progress::Unknown
        } else if states.iter().any(|seen| seen.claimed_at.is_none()) {
            Progress::Delivered
        } else {
            Progress::Started
        })
    }

    /// Whether a delivery of a change of `entitlement` holds its claim: the
    /// handlers are running, or their process stopped not long ago.
    pub(super) async fn is_claimed(&self, entitlement: EntitlementId) -> Result<bool> {
        let (states, _) = self.read(&key(entitlement)).await?;
        let now = self.store.kv().now().await?;
        Ok(states
            .iter()
            .any(|seen| seen.claimed_at.is_some_and(|at| !lapsed(at, now))))
    }

    /// [`deliver`](Self::deliver) with the REST client to give the event.
    pub(crate) async fn deliver_via(
        &self,
        http: Http,
        change: EntitlementChange,
        entitlement: Entitlement,
        source: EntitlementSource,
    ) -> Result<bool> {
        let state = fingerprint(change, &entitlement);
        let key = key(entitlement.id);
        let Some(claim) = self.claim(&key, &state, change).await? else {
            // Reconciliation re-reads every entitlement; its repeats are
            // expected, not duplicates.
            if source == EntitlementSource::Reconciliation {
                return Ok(false);
            }
            self.shared.duplicates.fetch_add(1, Ordering::Relaxed);
            crate::observe::count(&http, rda_base::metrics::ENTITLEMENT_DUPLICATES_TOTAL);
            tracing::debug!(
                entitlement = entitlement.id.get(),
                ?source,
                "suppressed a repeated entitlement change"
            );
            return Ok(false);
        };
        let mut entitlement = entitlement;
        let mut times_known = true;
        if source != EntitlementSource::Gateway {
            if partial(&entitlement) {
                // A webhook payload has no dates: take the cached ones,
                // read before the repair below writes this payload.
                match self.cached_times(entitlement.id) {
                    Some((starts_at, ends_at)) => {
                        entitlement.starts_at = starts_at;
                        entitlement.ends_at = ends_at;
                        // discord: developers/events/gateway-events.mdx,
                        // "Entitlement Update": sent when a subscription
                        // ends, so a cached copy without an end is behind.
                        times_known = !(change == EntitlementChange::Updated && ends_at.is_none());
                    }
                    None => times_known = false,
                }
            }
            // The gateway's events reach the cache by themselves.
            self.repair_cache(change, &entitlement);
        }
        let event = EntitlementEvent {
            change,
            entitlement,
            source,
            times_known,
            http,
        };
        let mut failure = None;
        for handler in self.handlers.iter() {
            if let Err(error) = handler(event.clone()).await {
                failure.get_or_insert(error);
            }
        }
        self.finish(&key, &claim, failure.is_none()).await?;
        failure.map_or(Ok(true), Err)
    }

    /// Records a claim on `state`; `None` when it is a duplicate or
    /// stale.
    async fn claim(
        &self,
        key: &str,
        state: &str,
        change: EntitlementChange,
    ) -> Result<Option<Claim>> {
        let kv = self.store.kv();
        let now = kv.now().await?;
        for _ in 0..4 {
            let (mut states, expect) = self.read(key).await?;
            // A state that a stopped process left undelivered does not make
            // the creation old: no handler was done with it.
            let stale = states.iter().any(|seen| seen.deleted())
                || (change == EntitlementChange::Created
                    && states.iter().any(|seen| {
                        !same_state(state, &seen.state)
                            && seen.claimed_at.is_none_or(|at| !lapsed(at, now))
                    }));
            let claim = match states
                .iter()
                .position(|seen| same_state(state, &seen.state))
            {
                Some(index) => {
                    let seen = &mut states[index];
                    if seen.claimed_at.is_none_or(|at| !lapsed(at, now)) {
                        return Ok(None);
                    }
                    // Taken over from a stopped delivery; the state
                    // recorded first stays, as it may be the fuller one.
                    seen.claimed_at = Some(now);
                    seen.state.clone()
                }
                None if stale => return Ok(None),
                None => {
                    states.push(Seen {
                        state: state.to_owned(),
                        claimed_at: Some(now),
                    });
                    let excess = states.len().saturating_sub(STATES_KEPT);
                    states.drain(..excess);
                    state.to_owned()
                }
            };
            match kv.put(key, encode(&states), None, expect).await {
                Ok(_) => {
                    return Ok(Some(Claim {
                        state: claim,
                        at: now,
                    }));
                }
                Err(error) if error.is_conflict() => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(Error::from(StoreError::conflict(format!(
            "the merge state `{key}` kept changing while a change was claimed"
        ))))
    }

    /// Marks `claim` delivered, or removes it after a failure so the
    /// change can be delivered again. A claim another delivery took over
    /// (this one ran longer than [`DELIVERY_CLAIM`]) is left to it.
    async fn finish(&self, key: &str, claim: &Claim, delivered: bool) -> Result {
        for _ in 0..4 {
            let (mut states, expect) = self.read(key).await?;
            let Some(index) = states.iter().position(|seen| claim.holds(seen)) else {
                tracing::warn!(
                    key,
                    "an entitlement change was delivered again by another delivery while its \
                     handlers ran longer than the delivery claim"
                );
                return Ok(());
            };
            if delivered {
                states[index].claimed_at = None;
            } else {
                states.remove(index);
            }
            let written = if states.is_empty() {
                self.store.kv().delete(key, expect).await.map(drop)
            } else {
                self.store
                    .kv()
                    .put(key, encode(&states), None, expect)
                    .await
                    .map(drop)
            };
            match written {
                Ok(()) => return Ok(()),
                Err(error) if error.is_conflict() => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err(Error::from(StoreError::conflict(format!(
            "the merge state `{key}` kept changing while a delivery was recorded"
        ))))
    }

    /// The states recorded under `key` and the precondition to replace
    /// them.
    async fn read(&self, key: &str) -> Result<(Vec<Seen>, Expect)> {
        Ok(match self.store.kv().get(key).await? {
            Some(entry) => (decode(&entry.value), Expect::Version(entry.version)),
            None => (Vec::new(), Expect::Absent),
        })
    }
}

#[cfg(feature = "gateway")]
impl crate::client::ClientBuilder {
    /// Feeds `events` with the gateway's `ENTITLEMENT_CREATE`, `_UPDATE`
    /// and `_DELETE` events, gives it the client's REST client when the
    /// client runs, and makes it available to handlers as
    /// `State<EntitlementEvents>`. Share a clone with
    /// `WebhookEvents::entitlement_events` to merge webhook events into
    /// the same stream.
    ///
    /// The plain `EntitlementCreate`, `EntitlementUpdate` and
    /// `EntitlementDelete` gateway handlers still see every gateway event;
    /// use the stream's handlers to see each change once.
    pub fn entitlement_events(self, events: EntitlementEvents) -> Self {
        use crate::event::{EntitlementCreate, EntitlementDelete, EntitlementUpdate, EventCtx};
        let (create, update, delete) = (events.clone(), events.clone(), events.clone());
        self.state(events)
            .on(move |event: EntitlementCreate, ctx: EventCtx| {
                let events = create.clone();
                let entitlement = Entitlement::clone(&event);
                async move {
                    events
                        .gateway(ctx, EntitlementChange::Created, entitlement)
                        .await
                }
            })
            .on(move |event: EntitlementUpdate, ctx: EventCtx| {
                let events = update.clone();
                let entitlement = Entitlement::clone(&event);
                async move {
                    events
                        .gateway(ctx, EntitlementChange::Updated, entitlement)
                        .await
                }
            })
            .on(move |event: EntitlementDelete, ctx: EventCtx| {
                let events = delete.clone();
                let entitlement = Entitlement::clone(&event);
                async move {
                    events
                        .gateway(ctx, EntitlementChange::Deleted, entitlement)
                        .await
                }
            })
    }
}

#[cfg(feature = "gateway")]
impl EntitlementEvents {
    /// Delivers a gateway event with the handler context's REST client.
    async fn gateway(
        &self,
        ctx: crate::event::EventCtx,
        change: EntitlementChange,
        entitlement: Entitlement,
    ) -> Result {
        let http = ctx.http().clone();
        self.deliver_via(http, change, entitlement, EntitlementSource::Gateway)
            .await
            .map(drop)
    }
}

/// The error of a stream that has no REST client.
fn no_rest_client() -> Error {
    Error::internal(
        "the entitlement stream has no REST client; run it with a client or give it one with \
         `EntitlementEvents::http`",
    )
}

/// How far the changes of an entitlement got; see
/// [`EntitlementEvents::progress`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Progress {
    /// No change of it was seen.
    Unknown,
    /// A change was seen, but no delivery finished: the handlers are
    /// running, or their process stopped before they were done.
    Started,
    /// The handlers finished at least one change of it.
    Delivered,
}

/// One state of an entitlement that was delivered (`claimed_at` unset) or
/// is being delivered.
#[derive(Debug, PartialEq)]
struct Seen {
    state: String,
    claimed_at: Option<Wall>,
}

impl Seen {
    fn deleted(&self) -> bool {
        self.state.ends_with("/d-") || self.state.ends_with("/dc")
    }
}

/// A delivery's claim on a state: the state as recorded and when it was
/// claimed, which tells it from a later claim on the same state.
#[derive(Debug)]
struct Claim {
    state: String,
    at: Wall,
}

impl Claim {
    /// Whether `seen` is still this claim.
    fn holds(&self, seen: &Seen) -> bool {
        seen.state == self.state && seen.claimed_at == Some(self.at)
    }
}

/// Whether the payload lacks both `starts_at` and `ends_at`, as webhook
/// events (and test entitlements, which have neither) do.
// discord: developers/events/webhook-events.mdx, "Entitlement Create
// Example": the data has no starts_at or ends_at.
fn partial(entitlement: &Entitlement) -> bool {
    entitlement.starts_at.is_none() && entitlement.ends_at.is_none()
}

/// Whether the fingerprint `new` is the state `seen` (see [`fingerprint`]).
///
/// The flags (deleted, consumed) must be equal. A state without start and
/// end (a partial payload) says nothing about them, so it matches any
/// state with the same flags. A recorded partial state matches a full one
/// that has no end yet: the end date is the only time that changes over
/// an entitlement's life, so a full state with one is a later change.
fn same_state(new: &str, seen: &str) -> bool {
    if new == seen {
        return true;
    }
    let (Some((new_times, new_flags)), Some((seen_times, seen_flags))) =
        (new.rsplit_once('/'), seen.rsplit_once('/'))
    else {
        return false;
    };
    new_flags == seen_flags
        && (new_times == UNKNOWN_TIMES
            || (seen_times == UNKNOWN_TIMES && new_times.ends_with("/-")))
}

/// The times of a fingerprint without start and end.
const UNKNOWN_TIMES: &str = "-/-";

/// Whether a claim made at `at` is older than [`DELIVERY_CLAIM`] at `now`.
fn lapsed(at: Wall, now: Wall) -> bool {
    let claim = i64::try_from(DELIVERY_CLAIM.as_millis()).unwrap_or(i64::MAX);
    now.as_unix_millis().saturating_sub(at.as_unix_millis()) >= claim
}

/// The state of `entitlement` after `change`: start, end, deleted and
/// consumed, such as `1700000000000/-/--`. Compare two with
/// [`same_state`], which knows that a payload may lack the times.
// discord: developers/resources/entitlement.mdx, "Entitlement Object":
// the fields that change over an entitlement's life.
pub(crate) fn fingerprint(change: EntitlementChange, entitlement: &Entitlement) -> String {
    let time = |at: Option<rda_model::timestamp::Timestamp>| {
        at.map_or_else(|| "-".to_owned(), |at| at.as_unix_millis().to_string())
    };
    let deleted = entitlement.deleted || change == EntitlementChange::Deleted;
    format!(
        "{}/{}/{}{}",
        time(entitlement.starts_at),
        time(entitlement.ends_at),
        if deleted { 'd' } else { '-' },
        if entitlement.consumed == Some(true) {
            'c'
        } else {
            '-'
        },
    )
}

/// The store key of `entitlement`'s merge state.
fn key(entitlement: EntitlementId) -> String {
    format!("rda:entitlement:{}", entitlement.get())
}

/// One line per state: the state, then `done` or the claim time.
fn encode(states: &[Seen]) -> Vec<u8> {
    let mut text = String::new();
    for seen in states {
        text.push_str(&seen.state);
        match seen.claimed_at {
            Some(at) => text.push_str(&format!(" {}\n", at.as_unix_millis())),
            None => text.push_str(" done\n"),
        }
    }
    text.into_bytes()
}

/// Reads [`encode`]'s format; lines it does not understand are skipped.
fn decode(bytes: &[u8]) -> Vec<Seen> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let (state, mark) = line.split_once(' ')?;
            let claimed_at = match mark {
                "done" => None,
                millis => Some(Wall::from_unix_millis(millis.parse().ok()?)),
            };
            Some(Seen {
                state: state.to_owned(),
                claimed_at,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #[cfg(feature = "cache")]
    use rda_base::time::Clock as _;

    #[cfg(feature = "cache")]
    use crate::monetization::EntitlementExt as _;

    use super::*;

    #[test]
    fn states_round_trip_and_name_deletion() {
        let states = vec![
            Seen {
                state: "1/-/--".to_owned(),
                claimed_at: None,
            },
            Seen {
                state: "1/-/d-".to_owned(),
                claimed_at: Some(Wall::from_unix_millis(5)),
            },
        ];
        let decoded = decode(&encode(&states));
        assert_eq!(decoded, states);
        assert!(!decoded[0].deleted() && decoded[1].deleted());
        assert!(decode(b"garbage\n").is_empty());
        let now = Wall::from_unix_millis(1_000_000_000);
        assert!(!lapsed(now, now) && lapsed(Wall::from_unix_millis(0), now));
    }

    #[test]
    fn a_payload_without_times_matches_the_known_states() {
        let (created, ended, partial) = ("1/-/--", "1/5/--", "-/-/--");
        assert!(same_state(partial, created) && same_state(partial, ended));
        assert!(
            same_state(created, partial),
            "the webhook's copy came first"
        );
        assert!(!same_state(ended, partial), "an end date is a new state");
        assert!(!same_state("-/-/-c", created) && !same_state("-/-/d-", created));
        assert!(!same_state("2/-/--", created) && !same_state(ended, created));
    }

    #[cfg(feature = "cache")]
    #[tokio::test]
    async fn a_payload_without_times_keeps_the_cached_ones() {
        use rda_model::json::FromJson as _;

        let clock = rda_rt::test::TestClock::new(Wall::from_unix_millis(0));
        let events = EntitlementEvents::new(Store::in_memory_with_clock(Arc::new(clock)));
        let cache = Arc::new(rda_cache::Cache::new());
        events.attach_cache(Arc::clone(&cache));
        // discord: developers/resources/entitlement.mdx, "Example
        // Entitlement Object", and the webhook event of the same one.
        let entitlement = |times: &str| {
            let mut json = format!(
                r#"{{"id": "1019653849998299136", "sku_id": "9", "application_id": "7",
                "user_id": "2", "type": 8, "deleted": false{times}}}"#
            )
            .into_bytes();
            Entitlement::from_json(&mut json).unwrap()
        };
        let full = entitlement(
            r#","starts_at": "2022-09-14T17:00:18.704163+00:00",
            "ends_at": "2022-10-14T17:00:18.704163+00:00""#,
        );
        events.repair_cache(EntitlementChange::Updated, &full);
        events.repair_cache(EntitlementChange::Updated, &entitlement(""));
        let cached = cache.entitlement(full.id).unwrap();
        assert_eq!(
            (cached.starts_at, cached.ends_at),
            (full.starts_at, full.ends_at)
        );
    }

    /// A stream with a cache and a REST client, and the events its
    /// handler received.
    #[cfg(feature = "cache")]
    fn stream_with_cache() -> (
        EntitlementEvents,
        Arc<rda_cache::Cache>,
        Http,
        Arc<Mutex<Vec<EntitlementEvent>>>,
    ) {
        use rda_model::secret::Token;
        use rda_rt::tokio::{TaskTracker, TokioRuntime};

        let clock = rda_rt::test::TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
        let runtime = TokioRuntime::new(TaskTracker::new());
        let discord = rda_test::mock::MockDiscord::new();
        let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
            .transport(discord.transport())
            .build(&runtime, Arc::new(clock.clone()))
            .unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let events =
            EntitlementEvents::new(Store::in_memory_with_clock(Arc::new(clock))).on(move |event| {
                log.lock().unwrap().push(event);
                async { Ok(()) }
            });
        let cache = Arc::new(rda_cache::Cache::new());
        events.attach_cache(Arc::clone(&cache));
        (events, cache, http, seen)
    }

    /// An entitlement with `fields`; a webhook event's copy has no dates.
    // discord: developers/resources/entitlement.mdx, "Entitlement
    // Example"; developers/events/webhook-events.mdx, "Entitlement Update
    // Example".
    #[cfg(feature = "cache")]
    fn subscription(fields: &str) -> Entitlement {
        use rda_model::json::FromJson as _;

        let mut json = format!(
            r#"{{"id": "1019653849998299136", "sku_id": "9", "application_id": "7",
            "user_id": "2", "type": 8, "deleted": false{fields}}}"#
        )
        .into_bytes();
        Entitlement::from_json(&mut json).unwrap()
    }

    #[cfg(feature = "cache")]
    #[tokio::test]
    async fn a_webhook_update_takes_the_cached_end_and_is_inactive() {
        let (events, cache, http, seen) = stream_with_cache();
        let ended = subscription(
            r#","starts_at": "2026-01-01T00:00:00+00:00", "ends_at": "2026-12-01T00:00:00+00:00""#,
        );
        // The cache saw the end on the gateway; this process's stream did
        // not (another process delivered it).
        let _ = cache.apply(&rda_model::gateway::DispatchEvent::EntitlementUpdate(
            Box::new(ended.clone()),
        ));
        let delivered = events
            .deliver_via(
                http.clone(),
                EntitlementChange::Updated,
                subscription(""),
                EntitlementSource::Webhook,
            )
            .await
            .unwrap();
        assert!(delivered);
        let now = http.clock().wall();
        let event = seen.lock().unwrap()[0].clone();
        assert_eq!(event.entitlement.ends_at, ended.ends_at);
        assert_eq!(event.is_active(now), Some(false));
        assert!(
            !event.entitlement.is_active(now),
            "the filled-in end reaches the delivered entitlement"
        );
        assert!(
            subscription("").is_active(now),
            "the bare payload alone looks unlimited"
        );
        let cached = cache.entitlement(ended.id).unwrap();
        assert_eq!(cached.ends_at, ended.ends_at, "the cache keeps the end");
    }

    #[cfg(feature = "cache")]
    #[tokio::test]
    async fn a_webhook_update_the_cache_cannot_date_is_undecided() {
        let (events, cache, http, seen) = stream_with_cache();
        let running = subscription(r#","starts_at": "2026-01-01T00:00:00+00:00""#);
        let _ = cache.apply(&rda_model::gateway::DispatchEvent::EntitlementCreate(
            Box::new(running),
        ));
        events
            .deliver_via(
                http.clone(),
                EntitlementChange::Updated,
                subscription(""),
                EntitlementSource::Webhook,
            )
            .await
            .unwrap();
        let event = seen.lock().unwrap()[0].clone();
        assert_eq!(event.is_active(http.clock().wall()), None);
    }

    #[cfg(feature = "cache")]
    #[tokio::test]
    async fn a_deleted_entitlement_is_inactive_whatever_its_dates() {
        let (events, _cache, http, seen) = stream_with_cache();
        events
            .deliver_via(
                http.clone(),
                EntitlementChange::Deleted,
                subscription(""),
                EntitlementSource::Webhook,
            )
            .await
            .unwrap();
        let event = seen.lock().unwrap()[0].clone();
        assert_eq!(event.is_active(http.clock().wall()), Some(false));
    }

    /// The states RDA 0.1.1 stored for the entitlement in the test below:
    /// created and handled, then deleted and still being handled. When the
    /// test fails, purchases would be delivered again after an update.
    const RELEASED: &[u8] = b"\
        1767225600000/1796083200000/-- done\n\
        1767225600000/1796083200000/d- 1767225600000\n";

    #[test]
    fn states_of_the_released_version_are_read_and_written() {
        use rda_model::json::FromJson as _;

        let mut json = br#"{"id": "5", "sku_id": "9", "application_id": "7", "user_id": "2",
            "type": 8, "deleted": false, "starts_at": "2026-01-01T00:00:00+00:00",
            "ends_at": "2026-12-01T00:00:00+00:00"}"#
            .to_vec();
        let entitlement = Entitlement::from_json(&mut json).unwrap();
        let states = vec![
            Seen {
                state: fingerprint(EntitlementChange::Created, &entitlement),
                claimed_at: None,
            },
            Seen {
                state: fingerprint(EntitlementChange::Deleted, &entitlement),
                claimed_at: Some(Wall::from_unix_millis(1_767_225_600_000)),
            },
        ];
        assert_eq!(encode(&states), RELEASED);
        assert_eq!(decode(RELEASED), states);
    }
}
