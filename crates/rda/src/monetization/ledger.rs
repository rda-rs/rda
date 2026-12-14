//! [`ConsumableLedger`]: credit each consumable purchase exactly once,
//! then consume it on Discord.

use std::time::Duration;

use rda_model::id::EntitlementId;
use rda_model::monetization::Entitlement;
use rda_store::{Expect, StoreError};

use crate::error::{Error, Result};
use crate::ext::AsHttp;
use crate::store::Store;

/// How long a claim on an entitlement lasts while its credit runs, unless
/// [`ConsumableLedger::claim_ttl`] says otherwise.
pub const DEFAULT_CLAIM_TTL: Duration = Duration::from_secs(10 * 60);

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
    /// The credit was given and the entitlement consumed. Final.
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
    /// nothing was done. That delivery finishes the job, or, if its process
    /// stopped, the claim lapses and a later delivery does.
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
/// restart: use a durable backend for real purchases.
///
/// # How a purchase is redeemed, and what a crash leaves behind
///
/// 1. **Claim**: write `Crediting` if the entitlement has no record
///    (compare-and-set, so of two concurrent deliveries one wins and the
///    other returns [`Redemption::InProgress`]). The claim expires after
///    the [claim TTL](Self::claim_ttl).
/// 2. **Credit**: run your code. If it fails, the claim is removed and the
///    error returned, so the next delivery tries again.
/// 3. **Record** `Credited`, with no expiry.
/// 4. **Consume** on Discord, then record `Consumed`.
///
/// | The process stops | What is left | How it is recovered |
/// |---|---|---|
/// | after 1, before or during 2 | a `Crediting` claim | it lapses after the claim TTL; the next delivery credits |
/// | after 2, before 3 | a `Crediting` claim, credit given | as above: **the credit runs again** (see below) |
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
///   credit and step 3 (a few milliseconds), or if a credit took longer
///   than the claim TTL. Make the credit idempotent by entitlement ID, or
///   commit it in the same database transaction as a row keyed by the
///   entitlement ID, to close that window too. The entitlement is passed
///   to the credit for this purpose.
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
}

impl ConsumableLedger {
    /// A ledger keeping its records in `store`.
    pub fn new(store: Store) -> Self {
        Self {
            store,
            claim_ttl: DEFAULT_CLAIM_TTL,
        }
    }

    /// How long a claim lasts while a credit runs (default
    /// [`DEFAULT_CLAIM_TTL`], 10 minutes). Longer than your slowest credit:
    /// a credit still running when its claim lapses can be started a
    /// second time by another delivery. Shorter means a purchase
    /// interrupted by a crash is retried sooner.
    #[must_use]
    pub fn claim_ttl(mut self, ttl: Duration) -> Self {
        self.claim_ttl = ttl;
        self
    }

    /// What the ledger has recorded for `entitlement`; `None` when it was
    /// never credited (or a claim lapsed).
    ///
    /// # Errors
    ///
    /// The store's error, or an internal error for a record this version
    /// does not understand.
    pub async fn status(&self, entitlement: EntitlementId) -> Result<Option<LedgerStatus>> {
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
    /// - The store's error.
    pub async fn redeem(
        &self,
        via: &impl AsHttp,
        entitlement: &Entitlement,
        credit: impl AsyncFnOnce(&Entitlement) -> Result,
    ) -> Result<Redemption> {
        let http = via.as_http().clone();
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
            let version = self.record_credit(&key, claimed, entitlement).await?;
            self.consume(&http, entitlement, version).await?;
            return Ok(Redemption::Credited);
        }
        Ok(Redemption::InProgress)
    }

    /// Records `Credited` over the claim at version `claimed`; returns the
    /// record's version.
    async fn record_credit(
        &self,
        key: &str,
        claimed: u64,
        entitlement: &Entitlement,
    ) -> Result<u64> {
        let kv = self.store.kv();
        let value = || LedgerStatus::Credited.encode().to_vec();
        match kv.put(key, value(), None, Expect::Version(claimed)).await {
            Ok(version) => return Ok(version),
            Err(error) if !error.is_conflict() => return Err(error.into()),
            Err(_) => {}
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

    /// Consumes `entitlement` on Discord, unless its payload says so
    /// already, and records `Consumed` over the record at `version`.
    async fn consume(
        &self,
        http: &rda_http::client::Http,
        entitlement: &Entitlement,
        version: u64,
    ) -> Result {
        if entitlement.consumed != Some(true) {
            // discord: developers/resources/entitlement.mdx, "Consume an
            // Entitlement" (204 No Content; a repeat changes nothing).
            http.consume_entitlement(entitlement.application_id, entitlement.id.cast())
                .await
                .map_err(|error| {
                    Error::from(error).context(format!(
                        "consuming entitlement {} after crediting it (the credit is recorded \
                         and is not repeated; redeem it again to retry the consume)",
                        entitlement.id
                    ))
                })?;
        }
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
}

/// The store key of `entitlement`'s record.
fn key(entitlement: EntitlementId) -> String {
    format!("rda:ledger:{}", entitlement.get())
}
