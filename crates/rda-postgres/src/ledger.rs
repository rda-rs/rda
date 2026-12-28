//! The transactional consumable ledger: a credit and the record that it
//! was given commit together, in one Postgres transaction.
//!
//! The owner of a balance may be any ID: a user, a server, or a number of
//! your own.

use std::sync::PoisonError;
use std::time::Duration;

use rda_base::time::Wall;
use rda_model::id::{ApplicationId, EntitlementId, Id};
use rda_store::StoreError;
use tokio_postgres::Client;
use tokio_postgres::types::Type;

use crate::{Param, PostgresStore, column, error, millis};

/// How long a credit transaction may sit idle (waiting for the code that
/// gives the credit) before the server ends it, unless
/// [`PostgresLedger::idle_timeout`] says otherwise.
pub const DEFAULT_LEDGER_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How many exclusive connections a store keeps open between credits.
const IDLE_CONNECTIONS: usize = 2;

/// `$1` the advisory lock's key. Takes the entitlement's lock for the
/// transaction, or returns false when another transaction holds it.
const LOCK: &str = "SELECT pg_try_advisory_xact_lock(hashtextextended($1, 0))";

/// `$1` entitlement, `$2` application, `$3` now or NULL. Inserts the
/// entitlement's row unless it exists; returns the credit time.
const INSERT: &str = "
INSERT INTO {s}.consumable_ledger (entitlement_id, application_id, credited_at)
VALUES ($1, $2, coalesce($3, {s}.now_ms()))
ON CONFLICT (entitlement_id) DO NOTHING
RETURNING credited_at";

/// `$1` entitlement. The entitlement's row.
const ENTRY: &str = "
SELECT entitlement_id, application_id, credited_at, finished_at, outcome
FROM {s}.consumable_ledger WHERE entitlement_id = $1";

/// `$1` entitlement, `$2` outcome, `$3` now or NULL. Records how the
/// entitlement finished, unless that is recorded already.
const FINISH: &str = "
UPDATE {s}.consumable_ledger SET finished_at = coalesce($3, {s}.now_ms()), outcome = $2
WHERE entitlement_id = $1 AND finished_at IS NULL
RETURNING 1";

/// `$1` limit. The oldest credited entitlements still to be consumed.
const UNFINISHED: &str = "
SELECT entitlement_id, application_id, credited_at, finished_at, outcome
FROM {s}.consumable_ledger WHERE finished_at IS NULL
ORDER BY credited_at, entitlement_id LIMIT $1";

/// `$1` owner, `$2` currency, `$3` amount. Adds to a balance; returns it.
const ADD: &str = "
INSERT INTO {s}.balances AS b (owner, currency, balance) VALUES ($1, $2, $3)
ON CONFLICT (owner, currency) DO UPDATE SET balance = b.balance + excluded.balance
RETURNING b.balance";

/// `$1` owner, `$2` currency. A balance.
const BALANCE: &str = "SELECT balance FROM {s}.balances WHERE owner = $1 AND currency = $2";

/// `$1` owner, `$2` currency, `$3` amount. Takes from a balance that holds
/// enough; returns what is left.
const SPEND: &str = "
UPDATE {s}.balances SET balance = balance - $3
WHERE owner = $1 AND currency = $2 AND balance >= $3
RETURNING balance";

/// How a credited entitlement finished.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ConsumeOutcome {
    /// It was consumed on Discord (or Discord already reported it
    /// consumed).
    Consumed,
    /// Discord deleted it (a refund, for example) after the credit and
    /// before it was consumed, so there was nothing left to consume.
    Deleted,
}

impl ConsumeOutcome {
    fn encode(self) -> &'static str {
        match self {
            Self::Consumed => "consumed",
            Self::Deleted => "deleted",
        }
    }
}

/// The ledger's record of a credited entitlement, from
/// [`PostgresLedger::entry`] and friends.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LedgerEntry {
    /// The entitlement's ID.
    pub entitlement_id: EntitlementId,
    /// The ID of the application the entitlement belongs to, needed to
    /// consume it.
    pub application_id: ApplicationId,
    /// When the credit committed (store time).
    pub credited_at: Wall,
    /// When and how it finished on Discord; `None` while it still has to
    /// be consumed.
    pub finished: Option<(Wall, ConsumeOutcome)>,
}

/// What [`PostgresLedger::begin_credit`] found.
#[derive(Debug)]
#[non_exhaustive]
pub enum CreditStart {
    /// The entitlement was never credited, and this transaction may credit
    /// it now: give the credit on it, then
    /// [`commit`](LedgerCredit::commit).
    Open(LedgerCredit),
    /// The entitlement was credited before; the record says whether it
    /// still has to be consumed.
    Recorded(LedgerEntry),
    /// Another transaction is crediting the entitlement right now. Not
    /// final: if that transaction rolls back (its process stops, or its
    /// credit fails), the entitlement is still uncredited.
    Busy,
}

/// A consumable ledger on Postgres, from [`PostgresStore::ledger`]: each
/// entitlement is credited in a transaction that also writes its ledger
/// row, so the credit commits exactly when the record does. Cheap to
/// clone.
///
/// The `rda` crate's `ConsumableLedger` uses it by itself on a Postgres
/// store; use it directly only without the framework.
///
/// # How it works
///
/// [`begin_credit`](Self::begin_credit) opens a transaction on a
/// connection of its own, takes a transaction-scoped advisory lock on the
/// entitlement (without waiting: [`CreditStart::Busy`] when another
/// transaction holds it) and inserts the entitlement's row in
/// `<schema>.consumable_ledger`, whose primary key is the entitlement ID.
/// The credit is given in that transaction
/// ([`LedgerCredit::add_balance`], or your own statements with the
/// `tokio-postgres-07` feature), and [`commit`](LedgerCredit::commit)
/// commits both. Consequences:
///
/// - **Never twice**: a second transaction for the same entitlement sees
///   the committed row (or the lock) and credits nothing; the primary key
///   rejects a second row even if the lock were bypassed.
/// - **Never half**: a process that stops before the commit leaves
///   nothing behind; its connection closes, the server rolls the
///   transaction back (row and credit) and releases the lock at once, so
///   the next delivery credits.
/// - **Commit errors**: when the connection fails during the commit, it
///   may or may not have committed. Either way the database is
///   consistent, and the next [`begin_credit`](Self::begin_credit) tells:
///   [`Recorded`](CreditStart::Recorded) or [`Open`](CreditStart::Open).
///
/// Consuming on Discord happens after the commit and is recorded with
/// [`finish`](Self::finish); [`unfinished`](Self::unfinished) lists the
/// credited entitlements still to be consumed, for a process that stopped
/// in between.
///
/// Statements are limited by the store's
/// [statement timeout](crate::PostgresStoreBuilder::statement_timeout); a
/// credit transaction left idle for longer than the
/// [idle timeout](Self::idle_timeout) is ended by the server.
#[derive(Clone, Debug)]
pub struct PostgresLedger {
    store: PostgresStore,
    idle_timeout: Duration,
}

impl PostgresStore {
    /// The consumable ledger in this store's schema; see
    /// [`PostgresLedger`].
    pub fn ledger(&self) -> PostgresLedger {
        PostgresLedger {
            store: self.clone(),
            idle_timeout: DEFAULT_LEDGER_IDLE_TIMEOUT,
        }
    }

    /// A connection of its own for a transaction: an idle one kept from
    /// an earlier credit, or a new one.
    async fn exclusive(&self) -> Result<Client, StoreError> {
        loop {
            let idle = self
                .inner
                .exclusive
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop();
            match idle {
                Some(client) if client.is_closed() => {}
                Some(client) => return Ok(client),
                None => break,
            }
        }
        let pool = &self.inner.pool;
        crate::pool::connect(pool.config(), pool.tls()).await
    }

    /// Keeps `client`, outside any transaction, for the next credit.
    fn release(&self, client: Client) {
        let mut idle = self
            .inner
            .exclusive
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if idle.len() < IDLE_CONNECTIONS && !client.is_closed() {
            idle.push(client);
        }
    }
}

impl PostgresLedger {
    /// How long a credit transaction may sit idle, waiting for the code
    /// that gives the credit, before the server ends it and rolls it back
    /// (default [`DEFAULT_LEDGER_IDLE_TIMEOUT`], 10 minutes; at least one
    /// millisecond). It bounds how long a hung process can keep an
    /// entitlement [`Busy`](CreditStart::Busy); a credit that waits longer
    /// fails at [`commit`](LedgerCredit::commit), with nothing credited.
    ///
    /// Set with `SET LOCAL idle_in_transaction_session_timeout` in each
    /// credit transaction.
    #[must_use]
    pub fn idle_timeout(mut self, timeout: Duration) -> Self {
        self.idle_timeout = timeout.max(Duration::from_millis(1));
        self
    }

    /// Starts crediting `entitlement_id` (of the application
    /// `application_id`): opens a transaction that holds the entitlement
    /// and has written its ledger row, unless the entitlement was credited
    /// before or another transaction is crediting it; see [`CreditStart`].
    ///
    /// # Errors
    ///
    /// `Unavailable` when the server cannot be reached or a statement
    /// fails; `Invalid` for an ID above `i64::MAX` (no snowflake is), or
    /// when the store's tables are missing or the account may not use them;
    /// `Corrupt` for a row the store did not write.
    pub async fn begin_credit(
        &self,
        entitlement_id: EntitlementId,
        application_id: ApplicationId,
    ) -> Result<CreditStart, StoreError> {
        let (entitlement, application) = (id(entitlement_id.get())?, id(application_id.get())?);
        let store = &self.store;
        let client = store.exclusive().await?;
        client
            .batch_execute(&format!(
                "BEGIN; SET LOCAL idle_in_transaction_session_timeout = {}",
                millis(self.idle_timeout).max(1)
            ))
            .await
            .map_err(error)?;
        let lock_key = format!("rda-ledger:{}:{entitlement_id}", store.schema());
        let locked: bool = first(&client, store, LOCK, &[(&lock_key, Type::TEXT)])
            .await
            .and_then(|row| column(row.as_ref(), 0, "ledger lock"))?;
        if !locked {
            rollback(store, client).await?;
            return Ok(CreditStart::Busy);
        }
        let now = store.now_param();
        let inserted = first(
            &client,
            store,
            INSERT,
            &[
                (&entitlement, Type::INT8),
                (&application, Type::INT8),
                (&now, Type::INT8),
            ],
        )
        .await?;
        let Some(row) = inserted else {
            let row = first(&client, store, ENTRY, &[(&entitlement, Type::INT8)]).await?;
            let entry = entry(row.as_ref())?;
            rollback(store, client).await?;
            return Ok(CreditStart::Recorded(entry));
        };
        let credited_at: i64 = column(Some(&row), 0, "ledger insert")?;
        Ok(CreditStart::Open(LedgerCredit {
            client,
            store: store.clone(),
            entry: LedgerEntry {
                entitlement_id,
                application_id,
                credited_at: Wall::from_unix_millis(credited_at),
                finished: None,
            },
        }))
    }

    /// The record of `entitlement_id`, or `None` when it was never
    /// credited (a credit that has not committed yet does not count).
    ///
    /// # Errors
    ///
    /// The errors of [`begin_credit`](Self::begin_credit).
    pub async fn entry(
        &self,
        entitlement_id: EntitlementId,
    ) -> Result<Option<LedgerEntry>, StoreError> {
        let entitlement = id(entitlement_id.get())?;
        let row = self
            .store
            .query_opt(ENTRY, &[(&entitlement, Type::INT8)])
            .await?;
        row.as_ref().map(|row| entry(Some(row))).transpose()
    }

    /// Records that the credited `entitlement_id` finished on Discord with
    /// `outcome`. Returns `false` when it was finished already (the first
    /// outcome stays) or was never credited. Safe to repeat.
    ///
    /// # Errors
    ///
    /// The errors of [`begin_credit`](Self::begin_credit).
    pub async fn finish(
        &self,
        entitlement_id: EntitlementId,
        outcome: ConsumeOutcome,
    ) -> Result<bool, StoreError> {
        let entitlement = id(entitlement_id.get())?;
        let outcome = outcome.encode();
        let now = self.store.now_param();
        let row = self
            .store
            .query_opt(
                FINISH,
                &[
                    (&entitlement, Type::INT8),
                    (&outcome, Type::TEXT),
                    (&now, Type::INT8),
                ],
            )
            .await?;
        Ok(row.is_some())
    }

    /// Up to `limit` credited entitlements that still have to be consumed,
    /// oldest credit first: those whose process stopped, or whose consume
    /// failed, after the credit committed. Includes ones whose consume is
    /// running right now in another process; consuming again is harmless.
    ///
    /// # Errors
    ///
    /// The errors of [`begin_credit`](Self::begin_credit).
    pub async fn unfinished(&self, limit: usize) -> Result<Vec<LedgerEntry>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = self
            .store
            .query(UNFINISHED, &[(&limit, Type::INT8)])
            .await?;
        rows.iter().map(|row| entry(Some(row))).collect()
    }

    /// The balance of `owner` in `currency`; 0 when nothing was ever
    /// credited. `owner` is an ID, usually the user's.
    ///
    /// # Errors
    ///
    /// The errors of [`begin_credit`](Self::begin_credit).
    pub async fn balance(&self, owner: impl Into<u64>, currency: &str) -> Result<i64, StoreError> {
        let owner = id(owner.into())?;
        let row = self
            .store
            .query_opt(BALANCE, &[(&owner, Type::INT8), (&currency, Type::TEXT)])
            .await?;
        row.map_or(Ok(0), |row| column(Some(&row), 0, "ledger balance"))
    }

    /// Takes `amount` from the balance of `owner` in `currency` if it holds
    /// that much, in one statement: two concurrent spends can never take
    /// the balance below zero. Returns what is left, or `None` (and
    /// changes nothing) when the balance is too small.
    ///
    /// # Errors
    ///
    /// The errors of [`begin_credit`](Self::begin_credit); `Invalid` for
    /// an amount above `i64::MAX`.
    pub async fn spend(
        &self,
        owner: impl Into<u64>,
        currency: &str,
        amount: u64,
    ) -> Result<Option<i64>, StoreError> {
        let (owner, amount) = (id(owner.into())?, self::amount(amount)?);
        let row = self
            .store
            .query_opt(
                SPEND,
                &[
                    (&owner, Type::INT8),
                    (&currency, Type::TEXT),
                    (&amount, Type::INT8),
                ],
            )
            .await?;
        row.map(|row| column(Some(&row), 0, "ledger spend"))
            .transpose()
    }
}

/// An open credit transaction, from [`CreditStart::Open`]: it holds the
/// entitlement and has written its ledger row. Give the credit on it,
/// then [`commit`](Self::commit).
///
/// Dropping it without committing (also when the future running it is
/// cancelled or the process stops) closes its connection, and the server
/// rolls everything back: the entitlement stays uncredited, and the next
/// delivery credits it.
pub struct LedgerCredit {
    client: Client,
    store: PostgresStore,
    entry: LedgerEntry,
}

impl LedgerCredit {
    /// The record this transaction writes (not finished).
    pub fn entry(&self) -> &LedgerEntry {
        &self.entry
    }

    /// Adds `amount` to the balance of `owner` (usually the buyer's user
    /// ID) in `currency`, in this transaction; returns the new balance as
    /// this transaction sees it. Read it later with
    /// [`PostgresLedger::balance`], take from it with
    /// [`PostgresLedger::spend`].
    ///
    /// # Errors
    ///
    /// `Invalid` for an owner or amount above `i64::MAX`, a balance that
    /// would exceed it, or an account that may not use the table;
    /// `Unavailable` when the statement fails otherwise. After
    /// an error the transaction is aborted: [`commit`](Self::commit) then
    /// fails and nothing is credited.
    pub async fn add_balance(
        &mut self,
        owner: impl Into<u64>,
        currency: &str,
        amount: u64,
    ) -> Result<i64, StoreError> {
        let (owner, amount) = (id(owner.into())?, self::amount(amount)?);
        let row = first(
            &self.client,
            &self.store,
            ADD,
            &[
                (&owner, Type::INT8),
                (&currency, Type::TEXT),
                (&amount, Type::INT8),
            ],
        )
        .await?;
        column(row.as_ref(), 0, "ledger add")
    }

    /// The connection this transaction runs on, for your own statements
    /// (feature `tokio-postgres-07`): credit the purchase in your own
    /// tables, and it commits exactly when the ledger row does.
    ///
    /// Do not run `COMMIT`, `ROLLBACK` or `SAVEPOINT` statements on it;
    /// call [`commit`](Self::commit). A failed statement aborts the
    /// transaction, and [`commit`](Self::commit) then fails.
    #[cfg(feature = "tokio-postgres-07")]
    pub fn connection(&self) -> &Client {
        &self.client
    }

    /// Commits the credit and the ledger row together, and returns the
    /// record.
    ///
    /// # Errors
    ///
    /// `Unavailable` when a statement of the transaction failed (it was
    /// aborted and is rolled back: nothing is credited), the
    /// [idle timeout](PostgresLedger::idle_timeout) ended it, or the
    /// connection failed. In the last case the commit may have happened;
    /// [`PostgresLedger::entry`] or the next
    /// [`begin_credit`](PostgresLedger::begin_credit) tells, and the
    /// credit is never given twice either way.
    pub async fn commit(self) -> Result<LedgerEntry, StoreError> {
        let Self {
            client,
            store,
            entry,
        } = self;
        // `COMMIT` on an aborted transaction rolls back without an error:
        // a statement first tells whether the transaction is still good.
        client
            .batch_execute("SELECT 1; COMMIT")
            .await
            .map_err(error)?;
        store.release(client);
        Ok(entry)
    }

    /// Rolls the transaction back: nothing is credited, and the next
    /// delivery may credit the entitlement.
    ///
    /// # Errors
    ///
    /// `Unavailable` when the connection failed; the server then rolls
    /// back by itself.
    pub async fn rollback(self) -> Result<(), StoreError> {
        rollback(&self.store, self.client).await
    }
}

impl std::fmt::Debug for LedgerCredit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LedgerCredit")
            .field("entry", &self.entry)
            .finish_non_exhaustive()
    }
}

/// Rolls back the transaction on `client` and keeps the connection.
async fn rollback(store: &PostgresStore, client: Client) -> Result<(), StoreError> {
    client.batch_execute("ROLLBACK").await.map_err(error)?;
    store.release(client);
    Ok(())
}

/// Runs the statement `template` on `client` and returns its first row.
async fn first(
    client: &Client,
    store: &PostgresStore,
    template: &str,
    params: &[Param<'_>],
) -> Result<Option<tokio_postgres::Row>, StoreError> {
    Ok(client
        .query_typed(&store.sql(template), params)
        .await
        .map_err(error)?
        .into_iter()
        .next())
}

/// A ledger row (`entitlement_id, application_id, credited_at,
/// finished_at, outcome`) as an entry.
fn entry(row: Option<&tokio_postgres::Row>) -> Result<LedgerEntry, StoreError> {
    const WHAT: &str = "ledger entry";
    let finished_at: Option<i64> = column(row, 3, WHAT)?;
    let outcome: Option<String> = column(row, 4, WHAT)?;
    let finished = match (finished_at, outcome.as_deref()) {
        (None, _) => None,
        (Some(at), Some("consumed")) => {
            Some((Wall::from_unix_millis(at), ConsumeOutcome::Consumed))
        }
        (Some(at), Some("deleted")) => Some((Wall::from_unix_millis(at), ConsumeOutcome::Deleted)),
        (Some(_), _) => {
            return Err(StoreError::corrupt(
                "postgres: a consumable ledger row has an unknown outcome",
            ));
        }
    };
    Ok(LedgerEntry {
        entitlement_id: known(column(row, 0, WHAT)?)?,
        application_id: known(column(row, 1, WHAT)?)?,
        credited_at: Wall::from_unix_millis(column(row, 2, WHAT)?),
        finished,
    })
}

/// An ID that was stored as a `bigint`.
fn known<T>(value: i64) -> Result<Id<T>, StoreError> {
    u64::try_from(value).ok().and_then(Id::new).ok_or_else(|| {
        StoreError::corrupt("postgres: the consumable ledger holds a number that is no ID")
    })
}

/// An ID as a `bigint`.
fn id(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| {
        StoreError::invalid(format!(
            "postgres: the ID {value} does not fit the ledger's bigint columns"
        ))
    })
}

/// An amount as a `bigint`.
fn amount(value: u64) -> Result<i64, StoreError> {
    i64::try_from(value).map_err(|_| {
        StoreError::invalid(format!(
            "postgres: the amount {value} does not fit a balance (at most i64::MAX)"
        ))
    })
}
