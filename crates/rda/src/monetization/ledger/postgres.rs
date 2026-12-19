//! The consumable ledger on Postgres: the credit and its record commit in
//! one transaction ([`PostgresLedger`]).

use rda_http::client::Http;
use rda_http::error::codes::UNKNOWN_ENTITLEMENT;
use rda_model::monetization::Entitlement;
use rda_postgres::{ConsumeOutcome, CreditStart, LedgerCredit, PostgresLedger};

use super::{ConsumableLedger, Finish, FinishedPending, Redemption, consume_on_discord};
use crate::error::{Error, Result};
use crate::ext::AsHttp;

/// How many unfinished credits one [`finish_pending`] pass looks at.
const FINISH_BATCH: usize = 1000;

impl ConsumableLedger {
    /// Credits `entitlement` with `credit` **inside** the ledger's Postgres
    /// transaction, unless it was credited before, then consumes it on
    /// Discord (feature `postgres`). The record and everything `credit`
    /// wrote through the [`LedgerCredit`] commit together, so a purchase
    /// is credited exactly once whatever crashes, store failures or
    /// concurrent deliveries happen: there is no window in which the
    /// credit is given but not recorded.
    ///
    /// `credit` gets the entitlement and the open transaction: add to the
    /// buyer's balance with [`LedgerCredit::add_balance`] (read it with
    /// [`PostgresLedger::balance`], spend it with
    /// [`PostgresLedger::spend`], through [`postgres`](Self::postgres)),
    /// or, with the `tokio-postgres-07` feature, run your own statements
    /// on `LedgerCredit::connection`. Do not give the credit anywhere
    /// else: only writes in the transaction roll back with it.
    ///
    /// The outcomes are those of [`redeem`](Self::redeem).
    /// [`InProgress`](Redemption::InProgress) means another transaction
    /// holds the entitlement right now; in an
    /// [`EntitlementEvents`](super::super::EntitlementEvents) handler,
    /// return an error for it so the change is delivered again (as
    /// [`redeem_event`](Self::redeem_event) does).
    ///
    /// # Errors
    ///
    /// - An internal error when the ledger's store is not a Postgres
    ///   store made with `Store::postgres` or `Store::from_postgres`.
    /// - The error `credit` returns; the transaction is rolled back, so
    ///   nothing is credited and the next delivery credits.
    /// - The store's error when the commit fails. If the connection failed
    ///   during the commit, it may have committed; the next sighting finds
    ///   out, and never credits twice.
    /// - Discord's error when consuming fails after the commit: the credit
    ///   is not repeated, and the next sighting (or
    ///   [`finish_pending`](Self::finish_pending)) consumes only.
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
    ///     let outcome = ledger
    ///         .redeem_transactional(&ctx, &entitlement, async |entitlement, credit| {
    ///             if let Some(buyer) = entitlement.user_id {
    ///                 credit.add_balance(buyer.get(), "coins", 100).await?;
    ///             }
    ///             Ok(())
    ///         })
    ///         .await?;
    ///     if outcome == Redemption::Credited {
    ///         ctx.reply("100 coins added!").await?;
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn redeem_transactional(
        &self,
        via: &impl AsHttp,
        entitlement: &Entitlement,
        credit: impl AsyncFnOnce(&Entitlement, &mut LedgerCredit) -> Result,
    ) -> Result<Redemption> {
        let Some(ledger) = &self.postgres else {
            return Err(Error::internal(
                "`redeem_transactional` needs a ConsumableLedger on a Postgres store made with \
                 `Store::postgres` or `Store::from_postgres`; use `redeem` on other stores",
            ));
        };
        let http = via.as_http().clone();
        self.redeem_postgres(ledger, &http, entitlement, credit)
            .await
    }

    /// The transactional ledger (feature `postgres`), for reading and
    /// spending the balances credited with
    /// [`redeem_transactional`](Self::redeem_transactional); `None` when
    /// the ledger's store is not a Postgres store.
    pub fn postgres(&self) -> Option<&PostgresLedger> {
        self.postgres.as_ref()
    }

    /// [`redeem`](Self::redeem) on the transactional ledger.
    pub(super) async fn redeem_postgres(
        &self,
        ledger: &PostgresLedger,
        http: &Http,
        entitlement: &Entitlement,
        credit: impl AsyncFnOnce(&Entitlement, &mut LedgerCredit) -> Result,
    ) -> Result<Redemption> {
        let mut open = match ledger
            .begin_credit(entitlement.id.get(), entitlement.application_id.get())
            .await?
        {
            CreditStart::Open(open) => open,
            CreditStart::Recorded(entry) => {
                if entry.finished.is_none() {
                    finish(ledger, http, entitlement).await?;
                }
                return Ok(Redemption::AlreadyCredited);
            }
            CreditStart::Busy => return Ok(Redemption::InProgress),
            _ => {
                return Err(Error::internal(
                    "the Postgres ledger answered in a way this version of RDA does not know",
                ));
            }
        };
        // Checked while holding the entitlement, so a record written by a
        // delivery that just finished is seen first.
        if entitlement.deleted {
            open.rollback().await?;
            return Ok(Redemption::Deleted);
        }
        if entitlement.consumed == Some(true) {
            open.rollback().await?;
            tracing::warn!(
                entitlement = entitlement.id.get(),
                "an entitlement is consumed on Discord but was never credited by this ledger; \
                 it is not credited (was the ledger's table reset?)"
            );
            return Ok(Redemption::ConsumedElsewhere);
        }
        if let Err(error) = credit(entitlement, &mut open).await {
            // Best effort: if this fails, the connection is closed and the
            // server rolls back by itself.
            let _ = open.rollback().await;
            return Err(error);
        }
        open.commit().await.map_err(|error| {
            Error::from(error).context(format!(
                "committing the credit of entitlement {} (if the connection failed during the \
                 commit it may have committed; the next sighting finds out and never credits \
                 twice)",
                entitlement.id
            ))
        })?;
        finish(ledger, http, entitlement).await?;
        Ok(Redemption::Credited)
    }
}

/// Consumes the credited `entitlement` on Discord and records it.
async fn finish(ledger: &PostgresLedger, http: &Http, entitlement: &Entitlement) -> Result {
    let outcome = consume_on_discord(http, entitlement).await?;
    ledger
        .finish(entitlement.id.get(), outcome_of(outcome))
        .await?;
    Ok(())
}

fn outcome_of(finish: Finish) -> ConsumeOutcome {
    match finish {
        Finish::Consumed => ConsumeOutcome::Consumed,
        Finish::Deleted => ConsumeOutcome::Deleted,
    }
}

/// [`ConsumableLedger::finish_pending`] on the transactional ledger.
pub(super) async fn finish_pending(
    ledger: &PostgresLedger,
    http: &Http,
) -> Result<FinishedPending> {
    let mut report = FinishedPending::default();
    for entry in ledger.unfinished(FINISH_BATCH).await? {
        report.checked += 1;
        let (Some(id), Some(application)) = (
            rda_model::id::EntitlementId::new(entry.entitlement_id),
            rda_model::id::ApplicationId::new(entry.application_id),
        ) else {
            report.failed += 1;
            continue;
        };
        // discord: developers/resources/entitlement.mdx, "Get Entitlement".
        // Fetched first: one consumed meanwhile (by an earlier try whose
        // record failed) or deleted is only recorded.
        let outcome = match http.api().get_entitlement(application, id.cast()).await {
            Ok(entitlement) => consume_on_discord(http, &entitlement).await,
            Err(error) if error.code() == Some(UNKNOWN_ENTITLEMENT) => Ok(Finish::Deleted),
            Err(error) => Err(error.into()),
        };
        let recorded = match outcome {
            Ok(outcome) => ledger
                .finish(entry.entitlement_id, outcome_of(outcome))
                .await
                .map_err(Error::from),
            Err(error) => Err(error),
        };
        match recorded {
            Ok(_) => report.finished += 1,
            Err(error) => {
                report.failed += 1;
                tracing::warn!(
                    entitlement = entry.entitlement_id,
                    %error,
                    "finishing a credited entitlement failed; the next pass tries again"
                );
            }
        }
    }
    Ok(report)
}
