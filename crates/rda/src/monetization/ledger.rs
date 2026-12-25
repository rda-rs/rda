//! [`ConsumableLedger`]: credit each consumable purchase exactly once,
//! then consume it on Discord.

use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_model::id::EntitlementId;
use rda_model::monetization::Entitlement;
use rda_store::{Expect, StoreError};

use crate::error::{Error, Result};
use crate::ext::AsHttp;
use crate::store::Store;

/// How long a claim on an entitlement lasts while its credit runs, unless
/// [`ConsumableLedger::claim_ttl`] says otherwise.
pub const DEFAULT_CLAIM_TTL: Duration = Duration::from_secs(10 * 60);

/// The first pause before recording a credit is tried again after a
/// store error; it doubles up to [`RECORD_RETRY_MAX`].
const RECORD_RETRY_FIRST: Duration = Duration::from_millis(100);

/// The longest pause between two tries to record a credit.
const RECORD_RETRY_MAX: Duration = Duration::from_secs(5);

use rda_http::error::codes::UNKNOWN_ENTITLEMENT;

#[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
mod postgres;

/// How a credited entitlement finished on Discord.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Finish {
    /// Consumed now, or already consumed.
    Consumed,
    /// Deleted by Discord (a refund) before it was consumed.
    Deleted,
}

/// What one [`ConsumableLedger::finish_pending`] pass did.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct FinishedPending {
    /// Credited entitlements whose consume was not recorded, looked at.
    pub checked: usize,
    /// Of those, the ones consumed now (or found consumed or deleted on
    /// Discord) and recorded as finished.
    pub finished: usize,
    /// Of those, the ones Discord or the store failed for; the next pass
    /// tries them again.
    pub failed: usize,
}

/// What the ledger has recorded for an entitlement.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LedgerStatus {
    /// A [`redeem`](ConsumableLedger::redeem) claimed the entitlement and
    /// its credit is running (or the process running it stopped; the claim
    /// then lapses after the [claim TTL](ConsumableLedger::claim_ttl)).
    Crediting,
    /// The credit was given; consuming it on Discord has not been
    /// confirmed yet.
    Credited,
    /// The credit was given and the entitlement consumed, or Discord
    /// deleted it (a refund) after the credit, so nothing is left to
    /// consume. Final.
    Consumed,
}

impl LedgerStatus {
    fn encode(self) -> &'static [u8] {
        match self {
            Self::Crediting => b"crediting",
            Self::Credited => b"credited",
            Self::Consumed => b"consumed",
        }
    }

    fn decode(bytes: &[u8], key: &str) -> Result<Self> {
        match bytes {
            b"crediting" => Ok(Self::Crediting),
            b"credited" => Ok(Self::Credited),
            b"consumed" => Ok(Self::Consumed),
            _ => Err(Error::internal(format!(
                "the ledger entry `{key}` holds an unknown value; it was not written by this \
                 version of RDA"
            ))),
        }
    }
}

/// What [`ConsumableLedger::redeem`] did.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Redemption {
    /// The credit ran now, and the entitlement was consumed on Discord.
    Credited,
    /// The entitlement was credited before (by an earlier delivery, another
    /// process or before a restart): the credit did not run again. If
    /// consuming it had not been confirmed, it was consumed now.
    AlreadyCredited,
    /// Another delivery of the same purchase is crediting it right now;
    /// nothing was done. **Not final**: if that delivery's credit fails,
    /// the purchase is still uncredited, so a later sighting must redeem
    /// it again. An interaction can tell the user the purchase is being
    /// processed; an [`EntitlementEvents`](super::EntitlementEvents)
    /// handler should use [`redeem_event`](ConsumableLedger::redeem_event),
    /// which turns this outcome into an error so the change is delivered
    /// again.
    InProgress,
    /// Discord deleted the entitlement (a refund, for example) before it
    /// was credited: nothing to credit.
    Deleted,
    /// Discord says the entitlement is consumed, but this ledger never
    /// credited it: it was consumed by other code, or the ledger lost its
    /// data (an in-memory store after a restart). It is **not** credited,
    /// since a ledger that lost its data would otherwise credit every past
    /// purchase again; a warning is logged.
    ConsumedElsewhere,
}

/// Credits each consumable purchase exactly once per entitlement ID, then
/// consumes it on Discord. Cheap to clone.
///
/// A purchase of a consumable SKU (a pack of coins) can reach the bot more
/// than once: as an `ENTITLEMENT_CREATE` gateway event, as the same event
/// over webhook events, in an interaction's entitlements, in a REST
/// listing, and again when a failed handler is retried. Consuming twice is
/// harmless, crediting twice is not. Pass every sighting to
/// [`redeem`](Self::redeem) with the code that gives the credit; the ledger
/// runs that code for the first one only.
///
/// The records live in the [`Store`]'s key-value role, under
/// `rda:ledger:{entitlement_id}`, so every process sharing the store and
/// every restart sees them. With [`Store::memory`] they are lost on
/// restart: use a durable backend for real purchases (a `LocalStore`
/// for one process; `Store::redis` or `Store::postgres` for several,
/// where the compare-and-set of step 1 is atomic across processes).
///
/// # On Postgres: one transaction
///
/// On a store made with `Store::postgres` or `Store::from_postgres`
/// (feature `postgres`), the ledger is transactional instead
/// (`rda_postgres::PostgresLedger`; records in the table
/// `consumable_ledger`, not the key-value role): a redeem opens a
/// transaction that holds the entitlement and writes its record, the
/// credit runs, and both commit together. With
/// `redeem_transactional`, whose credit runs **in** that transaction
/// (adding to a balance in the `balances` table, or your own
/// statements with the `tokio-postgres-07` feature), a purchase is
/// credited exactly when its record exists: no crash, store failure or
/// second process can credit it twice, and the window described below
/// does not exist. A plain [`redeem`](Self::redeem) on Postgres still
/// runs your credit outside the transaction, so a crash between your
/// credit and the commit credits again, as below; there is no claim TTL
/// (a stopped process releases the entitlement at once), and a credit
/// transaction idle for longer than the [claim TTL](Self::claim_ttl) is
/// ended by the server. A credit committed but not consumed (the
/// process stopped in between) is consumed by the next sighting or by
/// [`finish_pending`](Self::finish_pending).
///
/// # How a purchase is redeemed, and what a crash leaves behind
///
/// 1. **Claim**: write `Crediting` if the entitlement has no record
///    (compare-and-set, so of two concurrent deliveries one wins and the
///    other returns [`Redemption::InProgress`]). The claim expires after
///    the [claim TTL](Self::claim_ttl).
/// 2. **Credit**: run your code. If it fails, the claim is removed and the
///    error returned, so the next delivery tries again.
/// 3. **Record** `Credited`, with no expiry. A store error is retried,
///    with growing pauses, for up to half the claim TTL.
/// 4. **Consume** on Discord, then record `Consumed`. An entitlement
///    Discord deleted in the meantime (a refund) is not consumed; it is
///    recorded `Consumed` as nothing is left to do.
///
/// | The process stops | What is left | How it is recovered |
/// |---|---|---|
/// | after 1, before or during 2 | a `Crediting` claim | it lapses after the claim TTL; the next delivery credits |
/// | after 2, before 3 | a `Crediting` claim, credit given | as above: **the credit runs again** (see below) |
/// | the store fails at 3 for half the claim TTL | as above | as above: **the credit runs again**; `redeem` returns the store's error |
/// | after 3, before 4 | `Credited`, not consumed | the next delivery consumes only |
/// | during 4 | `Credited`, maybe consumed | the next delivery consumes again (Discord ignores a repeat) or, if its payload says consumed, records it |
///
/// Discord keeps an entitlement unconsumed until the app consumes it, so
/// an interrupted purchase is delivered again: by the user's next
/// interaction, by a REST listing
/// ([`ApplicationIdExt::entitlements`](super::ApplicationIdExt::entitlements)),
/// or by the hourly
/// [reconciliation](super::EntitlementEvents::reconcile_every) of an
/// [`EntitlementEvents`](super::EntitlementEvents) stream whose handler
/// redeems it.
///
/// # Guarantees
///
/// - The credit **never runs twice once step 3 succeeded**, whatever the
///   number of deliveries, processes or restarts sharing the store.
/// - It runs again only if the process stopped between the end of your
///   credit and step 3 (a few milliseconds), if the store kept failing
///   at step 3 for half the claim TTL, or if a credit took longer than
///   the claim TTL. Make the credit idempotent by entitlement ID, or
///   commit it in the same database transaction as a row keyed by the
///   entitlement ID, to close that window too. The entitlement is passed
///   to the credit for this purpose. On Postgres, `redeem_transactional`
///   does exactly that (see above).
/// - [`Redemption::InProgress`] is the only outcome that is not final:
///   another delivery holds the claim, and its credit may still fail.
/// - The records never expire: a ledger that forgot a consumed purchase
///   would report it [`ConsumedElsewhere`](Redemption::ConsumedElsewhere),
///   and one that forgot an unconsumed one (a payload seen before the
///   consume) would credit it again. A record is a few bytes per
///   purchase.
/// - A purchase is never consumed before its credit succeeded, so a
///   consumed entitlement without a record was not credited by this
///   ledger ([`Redemption::ConsumedElsewhere`]); it is skipped rather than
///   credited.
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx, ledger: rda::monetization::ConsumableLedger,
/// #     coins: rda::model::id::SkuId) -> rda::Result {
/// use rda::monetization::Redemption;
///
/// for entitlement in ctx.entitlements() {
///     if entitlement.sku_id != coins {
///         continue;
///     }
///     let user = entitlement.user_id;
///     let outcome = ledger
///         .redeem(&ctx, &entitlement, async |entitlement| {
///             // Add 100 coins to `user` in your database, keyed by
///             // `entitlement.id` if you can.
///             let _ = (user, entitlement.id);
///             Ok(())
///         })
///         .await?;
///     if outcome == Redemption::Credited {
///         ctx.reply("100 coins added!").await?;
///     }
/// }
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub struct ConsumableLedger {
    store: Store,
    claim_ttl: Duration,
    /// The transactional ledger, on a Postgres store.
    #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
    postgres: Option<rda_postgres::PostgresLedger>,
}

impl ConsumableLedger {
    /// A ledger keeping its records in `store`: transactional on a store
    /// made with `Store::postgres` or `Store::from_postgres` (see the
    /// [type docs](Self#on-postgres-one-transaction)), in the key-value
    /// role otherwise.
    pub fn new(store: Store) -> Self {
        Self {
            #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
            postgres: store
                .as_postgres()
                .map(|postgres| postgres.ledger().idle_timeout(DEFAULT_CLAIM_TTL)),
            store,
            claim_ttl: DEFAULT_CLAIM_TTL,
        }
    }

    /// How long a claim lasts while a credit runs (default
    /// [`DEFAULT_CLAIM_TTL`], 10 minutes). Longer than your slowest credit:
    /// a credit still running when its claim lapses can be started a
    /// second time by another delivery. Shorter means a purchase
    /// interrupted by a crash is retried sooner.
    ///
    /// On Postgres it is the longest a credit transaction may sit idle,
    /// waiting for your credit, before the server ends it (see
    /// `PostgresLedger::idle_timeout`); a stopped process releases the
    /// entitlement at once there.
    #[must_use]
    pub fn claim_ttl(mut self, ttl: Duration) -> Self {
        self.claim_ttl = ttl;
        #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
        {
            self.postgres = self.postgres.map(|ledger| ledger.idle_timeout(ttl));
        }
        self
    }

    /// What the ledger has recorded for `entitlement`; `None` when it was
    /// never credited (or a claim lapsed). On Postgres a credit running
    /// now is not visible (`None`), and a finished one reads `Consumed`.
    ///
    /// # Errors
    ///
    /// The store's error, or an internal error for a record this version
    /// does not understand.
    pub async fn status(&self, entitlement: EntitlementId) -> Result<Option<LedgerStatus>> {
        #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
        if let Some(ledger) = &self.postgres {
            return Ok(ledger.entry(entitlement.get()).await?.map(|entry| {
                if entry.finished.is_some() {
                    LedgerStatus::Consumed
                } else {
                    LedgerStatus::Credited
                }
            }));
        }
        let key = key(entitlement);
        match self.store.kv().get(&key).await? {
            Some(entry) => Ok(Some(LedgerStatus::decode(&entry.value, &key)?)),
            None => Ok(None),
        }
    }

    /// Credits `entitlement` with `credit` unless it was credited before,
    /// then consumes it on Discord; see the [type docs](Self) for the steps
    /// and guarantees. Safe to call for every sighting of a purchase, and
    /// again after an error.
    ///
    /// In an [`EntitlementEvents`](super::EntitlementEvents) handler, use
    /// [`redeem_event`](Self::redeem_event) instead: this method's
    /// [`InProgress`](Redemption::InProgress) is not final.
    ///
    /// Only pass entitlements of consumable SKUs: the ledger does not know
    /// SKU kinds, and Discord refuses to consume other ones (the credit
    /// would then be recorded, and the error returned).
    ///
    /// # Errors
    ///
    /// - The error `credit` returns; the claim is removed, so the next
    ///   delivery credits again.
    /// - Discord's error when consuming fails after the credit was
    ///   recorded: the credit is **not** repeated, and the next call
    ///   consumes only.
    /// - The store's error. When it comes from recording the credit
    ///   (step 3), after retrying for half the claim TTL, the credit was
    ///   given but is not recorded: the next sighting after the claim TTL
    ///   credits again unless the credit is idempotent.
    pub async fn redeem(
        &self,
        via: &impl AsHttp,
        entitlement: &Entitlement,
        credit: impl AsyncFnOnce(&Entitlement) -> Result,
    ) -> Result<Redemption> {
        let http = via.as_http().clone();
        #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
        if let Some(ledger) = &self.postgres {
            return self
                .redeem_postgres(ledger, &http, entitlement, async move |entitlement, _| {
                    credit(entitlement).await
                })
                .await;
        }
        let kv = self.store.kv();
        let key = key(entitlement.id);
        // Two rounds are enough: a lost compare-and-set means another
        // delivery wrote a record, which the second round reads.
        for _ in 0..2 {
            if let Some(entry) = kv.get(&key).await? {
                return match LedgerStatus::decode(&entry.value, &key)? {
                    LedgerStatus::Consumed => Ok(Redemption::AlreadyCredited),
                    LedgerStatus::Crediting => Ok(Redemption::InProgress),
                    LedgerStatus::Credited => {
                        // A deleted entitlement (refunded after the
                        // credit) is not consumed: Discord refuses it.
                        self.consume(&http, entitlement, entry.version).await?;
                        Ok(Redemption::AlreadyCredited)
                    }
                };
            }
            if entitlement.deleted {
                return Ok(Redemption::Deleted);
            }
            if entitlement.consumed == Some(true) {
                tracing::warn!(
                    entitlement = entitlement.id.get(),
                    "an entitlement is consumed on Discord but was never credited by this \
                     ledger; it is not credited (was the ledger's store reset?)"
                );
                return Ok(Redemption::ConsumedElsewhere);
            }
            let claim = LedgerStatus::Crediting.encode().to_vec();
            let claimed_at = self.store.clock().mono();
            let claimed = match kv
                .put(&key, claim, Some(self.claim_ttl), Expect::Absent)
                .await
            {
                Ok(version) => version,
                Err(error) if error.is_conflict() => continue,
                Err(error) => return Err(error.into()),
            };
            if let Err(error) = credit(entitlement).await {
                // Best effort: if this fails, the claim lapses by itself.
                let _ = kv.delete(&key, Expect::Version(claimed)).await;
                return Err(error);
            }
            let version = self
                .record_credit(&key, claimed, claimed_at, entitlement)
                .await?;
            self.consume(&http, entitlement, version).await?;
            return Ok(Redemption::Credited);
        }
        Ok(Redemption::InProgress)
    }

    /// [`redeem`](Self::redeem) for a change delivered by an
    /// [`EntitlementEvents`](super::EntitlementEvents) stream: redeems
    /// `event.entitlement` with the event's REST client, and returns an
    /// error instead of [`Redemption::InProgress`].
    ///
    /// The stream marks a change delivered once its handlers return `Ok`.
    /// `InProgress` means another delivery (an interaction carrying the
    /// same purchase, another process) holds the claim, and its credit may
    /// still fail; a change marked delivered at that point would never
    /// come back, and the purchase would stay uncredited. With the error,
    /// the change stays undelivered and the stream's next
    /// [reconciliation](super::EntitlementEvents::reconcile) delivers it
    /// again: by then the other delivery credited it (the outcome is
    /// [`AlreadyCredited`](Redemption::AlreadyCredited)) or failed (the
    /// credit runs now).
    ///
    /// # Errors
    ///
    /// The errors of [`redeem`](Self::redeem), and an internal error when
    /// another delivery is crediting the purchase right now.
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
    pub async fn redeem_event(
        &self,
        event: &super::EntitlementEvent,
        credit: impl AsyncFnOnce(&Entitlement) -> Result,
    ) -> Result<Redemption> {
        match self.redeem(event, &event.entitlement, credit).await? {
            Redemption::InProgress => Err(Error::internal(format!(
                "entitlement {} is being credited by another delivery; the change stays \
                 undelivered and is delivered again by the next reconciliation",
                event.entitlement.id
            ))),
            outcome => Ok(outcome),
        }
    }

    /// Records `Credited` over the claim at version `claimed`, made at
    /// `claimed_at`; returns the record's version.
    async fn record_credit(
        &self,
        key: &str,
        claimed: u64,
        claimed_at: Mono,
        entitlement: &Entitlement,
    ) -> Result<u64> {
        let kv = self.store.kv();
        let clock = self.store.clock();
        let value = || LedgerStatus::Credited.encode().to_vec();
        // Giving up leaves the claim, and once it lapses the next sighting
        // credits again: retry store errors while the claim holds, with
        // half its TTL as a margin for clocks differing between processes.
        let (written, retried) =
            retry_store(clock.as_ref(), claimed_at, self.claim_ttl / 2, || {
                kv.put(key, value(), None, Expect::Version(claimed))
            })
            .await;
        match written {
            Ok(version) => return Ok(version),
            Err(error) if error.is_conflict() => {}
            Err(error) => {
                tracing::error!(
                    entitlement = entitlement.id.get(),
                    %error,
                    "a consumable credit was given but could not be recorded; a sighting \
                     after the claim TTL credits it again"
                );
                return Err(Error::from(error).context(format!(
                    "recording the credit of entitlement {} (the credit was given; unless it is \
                     idempotent, it runs again for the next sighting after the claim TTL)",
                    entitlement.id
                )));
            }
        }
        // The record changed. A try that reported an error may have
        // written it nevertheless.
        if retried && let Some(entry) = kv.get(key).await? {
            match LedgerStatus::decode(&entry.value, key)? {
                LedgerStatus::Credited | LedgerStatus::Consumed => return Ok(entry.version),
                LedgerStatus::Crediting => {}
            }
        }
        // The claim lapsed while the credit ran. Record the credit anyway
        // unless another delivery claimed it meanwhile; that one credits a
        // second time, which only a longer claim TTL prevents.
        tracing::error!(
            entitlement = entitlement.id.get(),
            "a consumable credit took longer than the ledger's claim TTL; another delivery \
             may credit it again; raise `claim_ttl`"
        );
        match kv.put(key, value(), None, Expect::Absent).await {
            Ok(version) => Ok(version),
            Err(error) if error.is_conflict() => Err(Error::from(StoreError::conflict(format!(
                "entitlement {} was claimed again while its credit ran longer than the claim \
                 TTL",
                entitlement.id
            )))),
            Err(error) => Err(error.into()),
        }
    }

    /// Consumes `entitlement` on Discord (see [`consume_on_discord`]) and
    /// records `Consumed` over the record at `version`.
    async fn consume(
        &self,
        http: &rda_http::client::Http,
        entitlement: &Entitlement,
        version: u64,
    ) -> Result {
        consume_on_discord(http, entitlement).await?;
        let consumed = LedgerStatus::Consumed.encode().to_vec();
        match self
            .store
            .kv()
            .put(
                &key(entitlement.id),
                consumed,
                None,
                Expect::Version(version),
            )
            .await
        {
            // A conflict: another delivery recorded it first.
            Err(error) if !error.is_conflict() => Err(error.into()),
            _ => Ok(()),
        }
    }

    /// Consumes the credited entitlements whose consume was not recorded:
    /// their process stopped after the credit, or consuming failed and no
    /// sighting came since. Discord keeps such a purchase unconsumed, and
    /// the user cannot buy the item again until it is consumed. For each,
    /// the entitlement is fetched: one Discord reports consumed or
    /// deleted (or no longer knows) is recorded as finished, any other is
    /// consumed now. Never credits.
    ///
    /// Only the transactional ledger on Postgres can list its unfinished
    /// credits (up to 1000 per pass, oldest first); on other stores this
    /// does nothing, and the next sighting of the purchase (an
    /// interaction, or an [`EntitlementEvents`](super::EntitlementEvents)
    /// reconciliation delivering it again to a handler that redeems it)
    /// consumes it. [`EntitlementEvents::finish_ledger`](super::EntitlementEvents::finish_ledger)
    /// runs it with every reconciliation pass.
    ///
    /// # Errors
    ///
    /// The store's error when listing fails. Errors for single
    /// entitlements are counted in [`FinishedPending::failed`] and
    /// logged.
    pub async fn finish_pending(&self, via: &impl AsHttp) -> Result<FinishedPending> {
        #[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
        if let Some(ledger) = &self.postgres {
            return postgres::finish_pending(ledger, via.as_http()).await;
        }
        let _ = via;
        Ok(FinishedPending::default())
    }
}

/// Consumes `entitlement` on Discord, unless its payload says it is
/// consumed or deleted; returns how it finished. An entitlement Discord no
/// longer knows (deleted since the payload was sent) counts as deleted.
async fn consume_on_discord(
    http: &rda_http::client::Http,
    entitlement: &Entitlement,
) -> Result<Finish> {
    if entitlement.deleted {
        return Ok(Finish::Deleted);
    }
    if entitlement.consumed == Some(true) {
        return Ok(Finish::Consumed);
    }
    // discord: developers/resources/entitlement.mdx, "Consume an
    // Entitlement" (204 No Content).
    match http
        .api()
        .consume_entitlement(entitlement.application_id, entitlement.id.cast())
        .await
    {
        Ok(()) => Ok(Finish::Consumed),
        Err(error) if error.code() == Some(UNKNOWN_ENTITLEMENT) => {
            tracing::info!(
                entitlement = entitlement.id.get(),
                "a credited entitlement was deleted before it was consumed"
            );
            Ok(Finish::Deleted)
        }
        Err(error) => Err(Error::from(error).context(format!(
            "consuming entitlement {} after crediting it (the credit is recorded and is not \
             repeated; redeem it again to retry the consume)",
            entitlement.id
        ))),
    }
}

/// Runs `write` until it succeeds or fails with a conflict, pausing
/// between tries ([`RECORD_RETRY_FIRST`], doubling up to
/// [`RECORD_RETRY_MAX`]), as long as the next try still starts within
/// `budget` after `start`. Returns the last result, and whether a try
/// failed (a failed write may have been applied nevertheless).
async fn retry_store<Write, Written>(
    clock: &dyn Clock,
    start: Mono,
    budget: Duration,
    mut write: Write,
) -> (std::result::Result<u64, StoreError>, bool)
where
    Write: FnMut() -> Written,
    Written: Future<Output = std::result::Result<u64, StoreError>>,
{
    let mut pause = RECORD_RETRY_FIRST;
    let mut failed = false;
    loop {
        let error = match write().await {
            Err(error) if !error.is_conflict() => error,
            result => return (result, failed),
        };
        failed = true;
        let elapsed = clock.mono().saturating_duration_since(start);
        if elapsed.saturating_add(pause) > budget {
            return (Err(error), failed);
        }
        tracing::warn!(%error, "recording a consumable credit failed; trying again");
        clock.sleep(pause).await;
        pause = pause.saturating_mul(2).min(RECORD_RETRY_MAX);
    }
}

/// The store key of `entitlement`'s record.
fn key(entitlement: EntitlementId) -> String {
    format!("rda:ledger:{}", entitlement.get())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rda_rt::test::TestClock;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn store_errors_are_retried_within_the_budget() {
        let clock = TestClock::new(rda_base::time::Wall::from_unix_millis(0));
        let start = clock.mono();
        let budget = Duration::from_secs(30);
        // Two failures, then the write goes through.
        let mut failures = 2;
        let (result, failed) = retry_store(&clock, start, budget, || {
            let result = if failures > 0 {
                failures -= 1;
                Err(StoreError::unavailable("down"))
            } else {
                Ok(7)
            };
            std::future::ready(result)
        })
        .await;
        assert_eq!((result.unwrap(), failed), (7, true));
        // A conflict ends the retries at once.
        let (result, failed) = retry_store(&clock, start, budget, || {
            std::future::ready(Err(StoreError::conflict("moved")))
        })
        .await;
        assert!(result.unwrap_err().is_conflict() && !failed);
        // A store that stays down is given up within the budget.
        let tries = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let start = clock.mono();
        let (result, failed) = retry_store(&clock, start, budget, || {
            tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            std::future::ready(Err(StoreError::unavailable("down")))
        })
        .await;
        assert!(result.is_err() && failed);
        assert!(clock.mono().saturating_duration_since(start) <= budget);
        assert!(tries.load(std::sync::atomic::Ordering::SeqCst) > 5);
    }

    #[test]
    fn records_of_the_released_version_are_read_and_written() {
        // What RDA 0.1.1 stored. A record that is not read any more means
        // that a purchase is credited twice, so these stay for good.
        let id = EntitlementId::new(5).unwrap();
        assert_eq!(key(id), "rda:ledger:5");
        for (status, released) in [
            (LedgerStatus::Crediting, &b"crediting"[..]),
            (LedgerStatus::Credited, &b"credited"[..]),
            (LedgerStatus::Consumed, &b"consumed"[..]),
        ] {
            assert_eq!(status.encode(), released);
            assert_eq!(LedgerStatus::decode(released, "key").unwrap(), status);
        }
    }
}
