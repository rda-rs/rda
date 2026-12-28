//! Reconciliation: list the application's entitlements from Discord and
//! deliver the changes no event reported.

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rda_http::client::Http;
use rda_model::id::{ApplicationId, EntitlementId};
use rda_store::Expect;

use super::events::{EntitlementChange, EntitlementEvents, EntitlementSource, Progress};
use crate::error::Result;
use crate::sync::{Either, first};

/// How often reconciliation runs unless
/// [`EntitlementEvents::reconcile_every`] says otherwise: hourly.
pub const DEFAULT_RECONCILE_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The shortest time between two passes: a pass lists every entitlement.
const SHORTEST_INTERVAL: Duration = Duration::from_secs(1);

use rda_http::error::codes::UNKNOWN_ENTITLEMENT;

/// What one reconciliation pass did.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Reconciled {
    /// Entitlements Discord listed.
    pub listed: usize,
    /// Changes no event had reported, delivered now with
    /// [`EntitlementSource::Reconciliation`].
    pub delivered: usize,
    /// Changes whose handlers failed; the next pass tries them again.
    pub failed: usize,
    /// Entitlements the previous pass listed that this one did not (they
    /// ended in between), fetched one by one to deliver their end.
    pub vanished: usize,
    /// What the [`finish_ledger`](EntitlementEvents::finish_ledger)
    /// ledger's [`finish_pending`](super::ConsumableLedger::finish_pending)
    /// did in this pass; all zero without one.
    pub ledger: super::FinishedPending,
}

impl EntitlementEvents {
    /// Makes the client run [`run_reconciliation`](Self::run_reconciliation)
    /// every `interval` while it runs. The default is
    /// [`DEFAULT_RECONCILE_INTERVAL`] (hourly); an interval below one second
    /// counts as one second.
    ///
    /// Reconciliation is on by default because it is the only source
    /// that delivers a change again after its handlers failed: the
    /// gateway never repeats an event, and the webhook receiver answers
    /// Discord before the handlers run. A pass costs one paginated
    /// listing of the application's entitlements, made by one of the
    /// processes sharing the store. Turn it off with
    /// [`no_reconciliation`](Self::no_reconciliation). A stream without
    /// a client does not reconcile by itself; call
    /// [`run_reconciliation`](Self::run_reconciliation).
    #[must_use]
    pub fn reconcile_every(mut self, interval: Duration) -> Self {
        self.reconcile_every = Some(interval.max(SHORTEST_INTERVAL));
        self
    }

    /// Makes the client not run reconciliation. A change whose handlers
    /// failed, or that was missed while the bot was offline, is then
    /// delivered again only if another copy happens to arrive.
    #[must_use]
    pub fn no_reconciliation(mut self) -> Self {
        self.reconcile_every = None;
        self
    }

    /// Makes every reconciliation pass also run
    /// [`ledger.finish_pending`](super::ConsumableLedger::finish_pending),
    /// after the listing: credited purchases whose consume was never
    /// recorded (the process stopped after the credit, outside any
    /// handler of this stream, such as in a command) are consumed, so the
    /// user can buy the item again. Its report is in
    /// [`Reconciled::ledger`]; its errors are logged and do not fail the
    /// pass. Only the transactional ledger on a Postgres store can list
    /// such credits; with another store it does nothing.
    #[must_use]
    pub fn finish_ledger(mut self, ledger: super::ConsumableLedger) -> Self {
        self.ledger = Some(ledger);
        self
    }

    /// The interval set with [`reconcile_every`](Self::reconcile_every);
    /// `None` after [`no_reconciliation`](Self::no_reconciliation).
    pub fn reconcile_interval(&self) -> Option<Duration> {
        self.reconcile_every
    }

    /// How many changes reconciliation found and delivered, by every
    /// clone. The
    /// [`ENTITLEMENT_RECONCILED_TOTAL`](crate::metrics::ENTITLEMENT_RECONCILED_TOTAL)
    /// metric counts the same in the sink of the stream's REST client.
    pub fn reconciled(&self) -> u64 {
        self.shared.reconciled.load(Ordering::Relaxed)
    }

    /// One reconciliation pass: lists the entitlements of `application`
    /// that have not ended, deleted ones included, and delivers each state
    /// the stream has not delivered, as a
    /// [`Created`](EntitlementChange::Created) change for an entitlement
    /// whose creation no handler finished yet (also because the process
    /// stopped while they ran),
    /// [`Deleted`](EntitlementChange::Deleted) for a deleted one, and
    /// [`Updated`](EntitlementChange::Updated) otherwise. This closes the
    /// gaps left by a gateway outage, a disabled webhook endpoint or a
    /// delivery whose handlers failed, including unconsumed purchases a
    /// [`ConsumableLedger`](super::ConsumableLedger) never credited.
    ///
    /// Ended entitlements are not listed (there would be ever more of
    /// them), so a subscription that ended is noticed by its absence: the
    /// IDs a pass listed are kept in the store (key
    /// `rda:entitlements:listed:{app}`), and each one the next pass does
    /// not list is fetched and delivered as `Updated` with its end date
    /// (or `Deleted`). An entitlement that started and ended between two
    /// passes, and whose events were all missed, is not recovered.
    ///
    /// An entitlement first seen already deleted or consumed is recorded
    /// without running the handlers: nothing remains to grant. On a store
    /// that knows nothing yet (the first run, or [`Store::in_memory`] after a
    /// restart), every other listed entitlement is delivered once as
    /// created; handlers must be idempotent anyway.
    ///
    /// The client's cache, when the stream runs with a client, gets every
    /// listed entitlement, so it also learns those bought before the bot
    /// connected.
    ///
    /// [`Store::in_memory`]: crate::store::Store::in_memory
    ///
    /// # Errors
    ///
    /// An error when the stream has no REST client, Discord's error while
    /// listing, or the store's error. Handler errors are counted in
    /// [`Reconciled::failed`] and logged instead.
    pub async fn reconcile(&self, application: ApplicationId) -> Result<Reconciled> {
        let http = self.attached_http()?;
        self.reconcile_via(&http, application).await
    }

    async fn reconcile_via(&self, http: &Http, application: ApplicationId) -> Result<Reconciled> {
        let mut report = Reconciled::default();
        // discord: developers/resources/entitlement.mdx, "List
        // Entitlements": ended ones are listed unless `exclude_ended`,
        // deleted ones only with `exclude_deleted=false`.
        let mut listing = http
            .entitlements(application)
            .exclude_ended(true)
            .exclude_deleted(false);
        let listed_key = format!("rda:entitlements:listed:{}", application.get());
        let previous = self.listed_before(&listed_key).await?;
        let mut current = Vec::new();
        while let Some(entitlement) = listing.next().await {
            let entitlement = entitlement?;
            report.listed += 1;
            if !entitlement.deleted {
                current.push(entitlement.id);
            }
            self.repair_cache(EntitlementChange::Updated, &entitlement);
            let progress = self.progress(entitlement.id).await?;
            let gone = entitlement.deleted || entitlement.consumed == Some(true);
            if progress == Progress::Unknown && gone {
                self.remember(&entitlement).await?;
                continue;
            }
            let change = if entitlement.deleted {
                EntitlementChange::Deleted
            } else if gone || progress == Progress::Delivered {
                EntitlementChange::Updated
            } else {
                // Also when a delivery stopped half-way: for the handlers it
                // is still a new entitlement.
                EntitlementChange::Created
            };
            self.deliver_reconciled(http, change, entitlement, &mut report)
                .await;
        }
        let still_listed: HashSet<EntitlementId> = current.iter().copied().collect();
        for id in previous {
            if still_listed.contains(&id) {
                continue;
            }
            report.vanished += 1;
            // discord: developers/resources/entitlement.mdx, "Get
            // Entitlement".
            let entitlement = match http.api().get_entitlement(application, id).await {
                Ok(entitlement) => entitlement,
                // Gone for good: nothing to deliver.
                Err(error) if error.code() == Some(UNKNOWN_ENTITLEMENT) => continue,
                Err(error) => {
                    // Kept, so the next pass tries again.
                    current.push(id);
                    report.failed += 1;
                    tracing::warn!(entitlement = id.get(), %error, "fetching an entitlement that is no longer listed failed");
                    continue;
                }
            };
            self.repair_cache(EntitlementChange::Updated, &entitlement);
            let change = if entitlement.deleted {
                EntitlementChange::Deleted
            } else {
                EntitlementChange::Updated
            };
            let delivered = self
                .deliver_reconciled(http, change, entitlement, &mut report)
                .await;
            if !delivered || self.is_claimed(id).await? {
                // Kept, so the next pass delivers it again: it failed, or
                // another delivery has the change and may still fail. No
                // listing would bring it back.
                current.push(id);
            }
        }
        let ids: String = current.iter().map(|id| format!("{}\n", id.get())).collect();
        self.store()
            .kv()
            .put(&listed_key, ids.into_bytes(), None, Expect::Any)
            .await?;
        if let Some(ledger) = &self.ledger {
            match ledger.finish_pending(http).await {
                Ok(finished) => report.ledger = finished,
                Err(error) => {
                    tracing::warn!(%error, "finishing the ledger's credited entitlements failed");
                }
            }
        }
        Ok(report)
    }

    /// The entitlement IDs the previous pass listed.
    async fn listed_before(&self, key: &str) -> Result<Vec<EntitlementId>> {
        Ok(match self.store().kv().get(key).await? {
            Some(entry) => String::from_utf8_lossy(&entry.value)
                .lines()
                .filter_map(|line| line.parse().ok().and_then(EntitlementId::new))
                .collect(),
            None => Vec::new(),
        })
    }

    /// Delivers one change found by reconciliation, counting it in
    /// `report`; a handler's error is counted and logged. Returns `false`
    /// when the delivery failed.
    async fn deliver_reconciled(
        &self,
        http: &Http,
        change: EntitlementChange,
        entitlement: rda_model::monetization::Entitlement,
        report: &mut Reconciled,
    ) -> bool {
        let id = entitlement.id;
        match self
            .deliver_via(
                http.clone(),
                change,
                entitlement,
                EntitlementSource::Reconciliation,
            )
            .await
        {
            Ok(true) => {
                report.delivered += 1;
                self.shared.reconciled.fetch_add(1, Ordering::Relaxed);
                crate::observe::count(http, rda_base::metrics::ENTITLEMENT_RECONCILED_TOTAL);
                true
            }
            Ok(false) => true,
            Err(error) => {
                report.failed += 1;
                tracing::warn!(entitlement = id.get(), %error, "a reconciled entitlement change failed");
                false
            }
        }
    }

    /// Runs [`reconcile`](Self::reconcile) for `application` every
    /// `interval` (at least one second) until `stop` resolves. Started by the client when
    /// [`reconcile_every`](Self::reconcile_every) is set; call it yourself
    /// for a stream without a client.
    ///
    /// Processes sharing the store take turns: the time of the last pass
    /// is kept in the store (key `rda:entitlements:reconciled:{app}`), and
    /// a pass starts only once `interval` has passed since then, in one
    /// process (compare-and-set). A process that starts after a long
    /// pause therefore reconciles at once. Errors of a pass are logged;
    /// the next one runs on schedule.
    pub async fn run_reconciliation(
        &self,
        application: ApplicationId,
        interval: Duration,
        stop: impl Future<Output = ()>,
    ) {
        let interval = interval.max(SHORTEST_INTERVAL);
        let mut stop = std::pin::pin!(stop);
        loop {
            let wait = match self.take_turn(application, interval).await {
                Ok(Some(wait)) => wait,
                Ok(None) => {
                    match self.reconcile(application).await {
                        Ok(report) => tracing::debug!(?report, "reconciled the entitlements"),
                        Err(error) => {
                            tracing::warn!(%error, "reconciling the entitlements failed")
                        }
                    }
                    interval
                }
                Err(error) => {
                    tracing::warn!(%error, "could not read when the entitlements were reconciled");
                    interval
                }
            };
            let sleep = self.store().clock().sleep(wait);
            if let Either::Left(()) = first(&mut stop, sleep).await {
                return;
            }
        }
    }

    /// Takes the next pass if it is due (`None`), or returns how long
    /// until it is.
    async fn take_turn(
        &self,
        application: ApplicationId,
        interval: Duration,
    ) -> Result<Option<Duration>> {
        let kv = self.store().kv();
        let key = format!("rda:entitlements:reconciled:{}", application.get());
        let now = kv.now().await?;
        let (last, expect) = match kv.get(&key).await? {
            Some(entry) => {
                let last = std::str::from_utf8(&entry.value)
                    .ok()
                    .and_then(|text| text.parse::<i64>().ok());
                (last, Expect::Version(entry.version))
            }
            None => (None, Expect::Absent),
        };
        let interval_ms = i64::try_from(interval.as_millis()).unwrap_or(i64::MAX);
        let since = last.map(|last| now.as_unix_millis().saturating_sub(last));
        if let Some(since) = since.filter(|since| (0..interval_ms).contains(since)) {
            let left = u64::try_from(interval_ms - since).unwrap_or(0);
            return Ok(Some(Duration::from_millis(left)));
        }
        let stamp = now.as_unix_millis().to_string().into_bytes();
        match kv.put(&key, stamp, None, expect).await {
            Ok(_) => Ok(None),
            // Another process took this turn.
            Err(error) if error.is_conflict() => Ok(Some(interval)),
            Err(error) => Err(error.into()),
        }
    }
}
