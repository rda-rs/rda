//! Reconciliation: list the application's entitlements from Discord and
//! deliver the changes no event reported.

use std::sync::atomic::Ordering;
use std::time::Duration;

use rda_http::client::Http;
use rda_model::id::ApplicationId;
use rda_store::Expect;

use super::events::{EntitlementChange, EntitlementEvents, EntitlementSource};
use crate::error::Result;

/// How often reconciliation runs unless
/// [`EntitlementEvents::reconcile_every`] says otherwise: hourly.
pub const DEFAULT_RECONCILE_INTERVAL: Duration = Duration::from_secs(60 * 60);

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
}

impl EntitlementEvents {
    /// Makes the client run [`run_reconciliation`](Self::run_reconciliation)
    /// every `interval` (usually [`DEFAULT_RECONCILE_INTERVAL`]) while it
    /// runs. Off by default.
    #[must_use]
    pub fn reconcile_every(mut self, interval: Duration) -> Self {
        self.reconcile_every = Some(interval);
        self
    }

    /// The interval set with [`reconcile_every`](Self::reconcile_every).
    pub fn reconcile_interval(&self) -> Option<Duration> {
        self.reconcile_every
    }

    /// How many changes reconciliation found and delivered, by every
    /// clone: the value of the
    /// [`ENTITLEMENT_RECONCILED_TOTAL`](crate::metrics::ENTITLEMENT_RECONCILED_TOTAL)
    /// metric.
    pub fn reconciled(&self) -> u64 {
        self.shared.reconciled.load(Ordering::Relaxed)
    }

    /// One reconciliation pass: lists the entitlements of `application`
    /// that have not ended, deleted ones included, and delivers each state
    /// the stream has not seen, as a [`Created`](EntitlementChange::Created)
    /// change for an entitlement it never saw,
    /// [`Deleted`](EntitlementChange::Deleted) for a deleted one, and
    /// [`Updated`](EntitlementChange::Updated) otherwise. This closes the
    /// gaps left by a gateway outage, a disabled webhook endpoint or a
    /// delivery whose handlers failed, including unconsumed purchases a
    /// [`ConsumableLedger`](super::ConsumableLedger) never credited.
    ///
    /// An entitlement first seen already deleted or consumed is recorded
    /// without running the handlers: nothing remains to grant. On a store
    /// that knows nothing yet (the first run, or [`Store::memory`] after a
    /// restart), every other listed entitlement is delivered once as
    /// created; handlers must be idempotent anyway.
    ///
    /// The client's cache, when the stream runs with a client, gets every
    /// listed entitlement, so it also learns those bought before the bot
    /// connected.
    ///
    /// [`Store::memory`]: crate::store::Store::memory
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
        while let Some(entitlement) = listing.next().await {
            let entitlement = entitlement?;
            report.listed += 1;
            self.repair_cache(EntitlementChange::Updated, &entitlement);
            let known = self.knows(entitlement.id).await?;
            let gone = entitlement.deleted || entitlement.consumed == Some(true);
            if !known && gone {
                self.remember(&entitlement).await?;
                continue;
            }
            let change = match (entitlement.deleted, known) {
                (true, _) => EntitlementChange::Deleted,
                (false, true) => EntitlementChange::Updated,
                (false, false) => EntitlementChange::Created,
            };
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
                }
                Ok(false) => {}
                Err(error) => {
                    report.failed += 1;
                    tracing::warn!(entitlement = id.get(), %error, "a reconciled entitlement change failed");
                }
            }
        }
        Ok(report)
    }

    /// Runs [`reconcile`](Self::reconcile) for `application` every
    /// `interval` until `stop` resolves. Started by the client when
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
            tokio::select! {
                () = &mut stop => return,
                () = sleep => {}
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
