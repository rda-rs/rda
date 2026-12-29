//! Postgres backends for RDA: the store traits of `rda-store` on a
//! PostgreSQL server, so several processes of a bot share key-value state,
//! leases and job queues, and a bot that keeps its own data in Postgres
//! needs no second database.
//!
//! [`PostgresStore`] implements [`Kv`](rda_store::Kv),
//! [`LeaseStore`](rda_store::LeaseStore) and
//! [`QueueStore`](rda_store::queue::QueueStore) with a dead set. Give it
//! to the bot as its store; every process that connects to the same
//! database (and [schema](PostgresStoreBuilder::schema)) shares guild
//! settings, singleton leases, durable jobs and cluster task occurrences.
//! [`transactional`](PostgresStore::transactional) adds a job in a
//! transaction of your own, together with your other writes, so the job
//! exists exactly when they do (with the `tokio-postgres-07` feature in
//! one call on a `tokio_postgres` transaction; with any other client
//! through its statement and parameters).
//! [`ledger`](PostgresStore::ledger) credits consumable purchases in one
//! transaction with the record that they were credited, so a purchase is
//! never credited twice, not even across a crash or by two processes at
//! once ([`PostgresLedger`]).
//! [`PostgresIdentifyQueue`] paces IDENTIFY for shards spread over several
//! processes.
//!
//! ```no_run
//! # async fn demo() -> Result<(), rda_store::StoreError> {
//! use rda_postgres::PostgresStore;
//!
//! let store = PostgresStore::connect("postgres://bot:secret@db.internal/bot").await?;
//! # let _ = store;
//! # Ok(()) }
//! ```
//!
//! # How it works
//!
//! - Every operation is one SQL statement (or one function call), so it
//!   is atomic and needs no transaction held between calls.
//! - Time is the server's (`now()` at the start of the statement), so
//!   processes with skewed clocks agree on expiry. Times are stored as Unix
//!   milliseconds in `bigint` columns.
//! - The tables live in one schema (`rda` by default), created and
//!   upgraded at connect by embedded, numbered migrations; the schema
//!   records its version in `<schema>.migrations`.
//! - A lease is a row that stays after release or expiry, so its fence
//!   never goes back. Taking a lease is one `INSERT .. ON CONFLICT DO
//!   UPDATE`, which the server serializes per key: of several processes
//!   that race for a free key, exactly one wins.
//! - Workers claim due jobs with `FOR UPDATE SKIP LOCKED`, so they never
//!   wait for each other or get the same job; a partial unique index on
//!   the queue and unique key deduplicates jobs. Every later call matches
//!   the claim token, so a worker whose claim was taken over changes
//!   nothing. Payloads and checkpoints are `bytea`, errors `jsonb`.
//!   Every job field has its own typed column (the priority with a range
//!   check), so the unreadable records that the other backends quarantine
//!   (see [`claim`](rda_store::queue::QueueStore::claim)) cannot come from
//!   a damaged file or an older encoding here, and the store does not run
//!   [`conformance::corrupt_records`](rda_store::conformance::corrupt_records).
//!   Rows edited by hand should keep the forms the store writes. Where
//!   they do not, the job stays listed and runnable, and a warning is
//!   logged: a negative `attempt` reads as 0 (and a claim counts on from
//!   there), and an `errors` entry that is not
//!   `{"attempt": u32, "at": i64 ms, "message": text}`, or an `errors`
//!   value that is no array, is left out of the reported errors. Unlike
//!   the quarantine of the other backends, which cannot read such a job at
//!   all, the fields a run needs are intact here.
//! - Workers find out when to look for jobs by
//!   [`next_due`](rda_store::queue::QueueStore::next_due), and are woken
//!   early through `LISTEN`/`NOTIFY`
//!   ([`listen`](rda_store::queue::QueueStore::listen)): triggers notify
//!   the channel `rda_queues` when a job is added (also by
//!   [`enqueue_statement`](PostgresStore::enqueue_statement) in your own
//!   transaction, on commit) or released to run earlier, and one
//!   connection per store listens. That connection needs a session: a
//!   pooler in transaction mode (PgBouncer's default) drops `LISTEN`, so
//!   point the store at the server or a session-mode pool. While the
//!   listening connection is down, it reconnects with backoff and the
//!   workers poll.
//! - Ledger credits are the one exception: a credit runs as a transaction
//!   on a connection of its own (kept for the next credit), so the credit
//!   and its ledger row commit together.
//! - A store keeps a few connections (4 by default) and replaces one that
//!   failed on its next use. Calls made while the server is unreachable
//!   fail with `Unavailable`. Calls the server refuses because the account
//!   lacks a right or a table is missing fail with `Invalid`, and so does
//!   connecting when it refuses the login or has no such database: they
//!   fail until somebody changes that, so trying again does not help.
//! - The server checks the password when a connection opens. When it is
//!   changed while a bot runs, the open connections go on working, and
//!   calls fail with `Invalid` as soon as one has to be replaced (after a
//!   restart of the server, for example). The store keeps the URL it was
//!   given, so restart the bot with the new password. Until then job
//!   workers log an error and try again, and an event source that keeps
//!   its leases in this store stops with the error.
//!
//! # Requirements
//!
//! PostgreSQL 13 or later. The account needs `CREATE` on the database the
//! first time (to create the schema) or on the schema (for upgrades); with
//! [`without_migration`](PostgresStoreBuilder::without_migration) the tables must exist
//! already and plain read and write rights on them are enough.
//!
//! A lease is as safe as the server: after a failover to a replica that
//! missed the last commits (asynchronous replication), two processes may
//! briefly both believe they hold a lease. The fence protects the writes
//! RDA makes; make your own effects safe to repeat.
//!
//! Keys, owners, queue names and workers are `text`: they cannot contain
//! NUL characters, and an operation with one fails with `Invalid`.
//!
//! # Throughput
//!
//! Enqueueing, claiming and completing a job are one statement each, so
//! the time they take is mostly the server committing: with the default
//! `synchronous_commit = on` every commit waits until its write-ahead log
//! is flushed to disk. On a disk with slow flushes (network storage,
//! virtual machines) that flush dominates, and a queue manages a few
//! hundred to a thousand jobs a second; on the same machine with
//! `synchronous_commit = off` the same benchmark ran about five times
//! faster (enqueue median 5.8 ms → 0.4 ms).
//!
//! Turning it off for the bot's account only
//! (`ALTER ROLE bot SET synchronous_commit = off`) keeps the database
//! consistent, but a server crash can lose the commits of its last moments
//! (up to three times `wal_writer_delay`, 600 ms by default): a job enqueued
//! just before is gone, and a job completed just before runs again. Jobs
//! are already delivered at least once, so the second case needs nothing
//! new; leave the setting on if a lost enqueue is not acceptable, or add
//! such jobs with [`transactional`](PostgresStore::transactional) in a
//! transaction of your own that starts with
//! `SET LOCAL synchronous_commit = on`.
//!
//! # TLS
//!
//! With the feature `tls-aws-lc` (on by default) or `tls-ring`, a URL
//! with `sslmode=require` connects with TLS (rustls with that backend's
//! provider, named explicitly, see `rda_rt::tls`) and checks the server's
//! certificate with the operating system's verifier, like `verify-full`
//! in libpq. Without `sslmode=require` the connection is not encrypted;
//! a URL that names `sslmode=prefer`, which in libpq means "TLS when the
//! server offers it", fails to connect instead of silently using none.
//! Without a backend such a URL fails to connect with an error that says
//! so.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod identify;
mod kv;
mod lease;
mod ledger;
mod listen;
mod pool;
mod queue;
mod schema;
mod transaction;

pub use identify::PostgresIdentifyQueue;
pub use ledger::{
    ConsumeOutcome, CreditStart, DEFAULT_LEDGER_IDLE_TIMEOUT, LedgerCredit, LedgerEntry,
    PostgresLedger,
};
pub use transaction::TransactionalJob;

/// What to connect with TLS with; the same types as in `rda_rt::tls`.
#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
pub use rda_rt::tls::{Identity, TrustRoots};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda_base::time::{Clock, Wall};
use rda_store::{StoreError, StoreErrorKind};
use tokio_postgres::Row;
use tokio_postgres::config::SslMode;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{ToSql, Type};

use crate::pool::{Pool, Tls};

/// How long a statement of the store may run by default; see
/// [`PostgresStoreBuilder::statement_timeout`].
pub const DEFAULT_STATEMENT_TIMEOUT: Duration = Duration::from_secs(30);

/// How long sent data may stay unacknowledged before the connection counts
/// as broken, where the system supports it (Linux).
const TCP_USER_TIMEOUT: Duration = Duration::from_secs(30);

/// How many rows a purge deletes with one statement. A purge of everything
/// at once could run into the statement timeout, and then never succeed; it
/// would also hold up the other statements on its connection.
const PURGE_BATCH: i64 = 1000;

/// The idle time after which a connection's first TCP keepalive probe is
/// sent, the time between probes and how many may go unanswered: a dead
/// server or a dropped route is noticed within about a minute, instead of
/// the system default of two hours.
const KEEPALIVE: (Duration, Duration, u32) = (Duration::from_secs(30), Duration::from_secs(10), 3);

/// tokio-postgres' default keepalive idle time, which a URL that sets
/// none leaves in place.
const DEFAULT_KEEPALIVES_IDLE: Duration = Duration::from_secs(2 * 60 * 60);

/// A parameter of a statement with its Postgres type.
type Param<'a> = (&'a (dyn ToSql + Sync), Type);

/// A connection to a Postgres database that serves as the bot's store;
/// see the [crate docs](crate). Cheap to clone: clones share the
/// connections.
#[derive(Clone)]
pub struct PostgresStore {
    inner: Arc<Inner>,
}

struct Inner {
    pool: Pool,
    /// The schema's name.
    schema: Box<str>,
    /// The schema's name, quoted for SQL.
    quoted: Box<str>,
    clock: Option<Arc<dyn Clock>>,
    /// The wake-up signals of the queues and the task that listens.
    signals: listen::Signals,
    /// Idle connections for transactions of the [ledger](PostgresLedger),
    /// which need a connection of their own.
    exclusive: Mutex<Vec<tokio_postgres::Client>>,
}

impl PostgresStore {
    /// Connects to the database at `url` with the default settings and
    /// creates or upgrades the store's tables in the schema `rda`.
    ///
    /// `url` is a libpq-style URL (`postgres://user:password@host:port/db`
    /// with options such as `?sslmode=require`) or a key-value string
    /// (`host=.. user=.. dbname=..`).
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Invalid`) when the URL is invalid or asks for TLS
    /// without a TLS feature, the server refuses the login or has no such
    /// database, or the account may not create the tables; (`Unavailable`)
    /// when the server cannot be reached; (`Corrupt`) when the schema was
    /// written by a newer version of this crate. The message never contains
    /// the password.
    pub async fn connect(url: &str) -> Result<Self, StoreError> {
        Self::builder(url).connect().await
    }

    /// A builder for a connection to `url`, to change the schema and other
    /// settings.
    pub fn builder(url: &str) -> PostgresStoreBuilder {
        PostgresStoreBuilder {
            url: url.into(),
            schema: "rda".into(),
            connections: 4,
            migrate: true,
            statement_timeout: Some(DEFAULT_STATEMENT_TIMEOUT),
            clock: None,
            #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
            roots: None,
            #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
            identity: None,
        }
    }

    /// The name of the schema the store's tables are in.
    pub fn schema(&self) -> &str {
        &self.inner.schema
    }

    /// The statement that adds a job to a queue inside a transaction of
    /// your own, for a job that must exist exactly when your other writes
    /// do: the job becomes visible to workers when your transaction
    /// commits, and is never added if it rolls back.
    ///
    /// Run it on your own connection to the same database with these
    /// parameters, like [`QueueStore::enqueue`](rda_store::queue::QueueStore::enqueue)
    /// does with a [`NewJob`](rda_store::queue::NewJob):
    ///
    /// | | Type | Value |
    /// |---|---|---|
    /// | `$1` | `text` | the queue |
    /// | `$2` | `bytea` | the payload |
    /// | `$3` | `bigint` | the run time in Unix milliseconds ([`Wall::as_unix_millis`]), or `NULL` for the start of the transaction |
    /// | `$4` | `text` | the unique key, or `NULL` |
    /// | `$5` | `smallint` | the [priority level](rda_store::queue::JobPriority::level) |
    ///
    /// It returns one row `(created boolean, id bigint)`:
    /// [`Enqueued::Created`](rda_store::queue::Enqueued::Created) with the
    /// new job's ID when `created`, else
    /// [`Existing`](rda_store::queue::Enqueued::Existing) with the job that
    /// holds the unique key. While another open transaction has added a
    /// job with the same unique key, the statement waits for it to end.
    ///
    /// The statement calls a function in the store's schema; it works with
    /// any Postgres client.
    ///
    /// # Examples
    ///
    /// With `tokio-postgres` (any client works the same way):
    ///
    /// ```no_run
    /// # async fn demo(
    /// #     store: &rda_postgres::PostgresStore,
    /// #     client: &mut tokio_postgres::Client,
    /// # ) -> Result<(), tokio_postgres::Error> {
    /// let transaction = client.transaction().await?;
    /// transaction
    ///     .execute("INSERT INTO orders (id) VALUES (42)", &[])
    ///     .await?;
    /// let payload = b"send receipt 42".to_vec();
    /// let row = transaction
    ///     .query_one(
    ///         &store.enqueue_statement(),
    ///         &[&"receipts", &payload, &None::<i64>, &Some("order:42"), &1i16],
    ///     )
    ///     .await?;
    /// let (created, id): (bool, i64) = (row.get(0), row.get(1));
    /// transaction.commit().await?;
    /// # let _ = (created, id);
    /// # Ok(()) }
    /// ```
    pub fn enqueue_statement(&self) -> String {
        self.sql("SELECT created, id FROM {s}.enqueue($1, $2, $3, $4, $5)")
    }

    /// The clock of this process, for waits and caches around the store: the
    /// one given to the builder, or else the system clock. Expiry and lease
    /// ownership go by the server's time unless a clock was given.
    pub fn clock(&self) -> Arc<dyn Clock> {
        self.inner
            .clock
            .clone()
            .unwrap_or_else(|| Arc::new(rda_rt::tokio::RealClock::new()))
    }

    /// A wake-up listener for `queue`; see [`listen`](crate::listen).
    fn queue_listener(&self, queue: &str) -> Option<rda_store::queue::QueueListener> {
        let clock = self.clock();
        let pool = &self.inner.pool;
        self.inner
            .signals
            .listen(queue, pool.config(), pool.tls(), &self.inner.schema, clock)
    }

    /// The test clock's time in milliseconds, or `None` for the server's.
    fn now_param(&self) -> Option<i64> {
        self.inner
            .clock
            .as_ref()
            .map(|clock| clock.wall().as_unix_millis())
    }

    /// `template` with `{s}` replaced by the quoted schema.
    fn sql(&self, template: &str) -> String {
        template.replace("{s}", &self.inner.quoted)
    }

    /// Runs the statement `template` (see [`sql`](Self::sql)) with
    /// `params` and returns its rows.
    async fn query(&self, template: &str, params: &[Param<'_>]) -> Result<Vec<Row>, StoreError> {
        let client = self.inner.pool.get().await?;
        client
            .query_typed(&self.sql(template), params)
            .await
            .map_err(error)
    }

    /// Like [`query`](Self::query), for a statement that returns at most
    /// one row.
    async fn query_opt(
        &self,
        template: &str,
        params: &[Param<'_>],
    ) -> Result<Option<Row>, StoreError> {
        Ok(self.query(template, params).await?.into_iter().next())
    }

    /// The store's current time.
    async fn now(&self) -> Result<Wall, StoreError> {
        if let Some(clock) = &self.inner.clock {
            return Ok(clock.wall());
        }
        let row = self.query_opt("SELECT {s}.now_ms()", &[]).await?;
        let millis: i64 = column(row.as_ref(), 0, "now")?;
        Ok(Wall::from_unix_millis(millis))
    }
}

impl fmt::Debug for PostgresStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresStore")
            .field("schema", &self.inner.schema)
            .field("server_time", &self.inner.clock.is_none())
            .finish_non_exhaustive()
    }
}

/// Settings of a [`PostgresStore`], from [`PostgresStore::builder`].
#[must_use = "a builder does nothing until `connect` is awaited"]
pub struct PostgresStoreBuilder {
    url: String,
    schema: Box<str>,
    connections: usize,
    migrate: bool,
    statement_timeout: Option<Duration>,
    clock: Option<Arc<dyn Clock>>,
    #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
    roots: Option<TrustRoots>,
    #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
    identity: Option<Identity>,
}

impl PostgresStoreBuilder {
    /// The schema the store's tables are in (default `rda`). Bots or
    /// environments that share a database use different schemas; the
    /// processes of one bot use the same.
    ///
    /// # Panics
    ///
    /// Panics when `schema` is not a plain lowercase identifier: a letter
    /// `a`–`z` or `_`, then letters, digits or `_`, at most 63 bytes.
    pub fn schema(mut self, schema: &str) -> Self {
        assert!(
            schema::valid_name(schema),
            "a Postgres schema name for the store must be a lowercase identifier \
             (`a`-`z`, `0`-`9`, `_`, not starting with a digit, at most 63 bytes); got `{schema}`"
        );
        self.schema = schema.into();
        self
    }

    /// How many connections the store opens (default 4, at least 1).
    /// Statements are pipelined on each connection; more connections let
    /// the server work on more of them at once.
    pub fn connections(mut self, connections: usize) -> Self {
        self.connections = connections.max(1);
        self
    }

    /// Leaves the tables alone: `connect` then only checks that the schema has
    /// the version this crate needs and fails otherwise. For accounts that may
    /// not create tables, when the schema is managed separately. By default
    /// `connect` creates and upgrades them.
    pub fn without_migration(self) -> Self {
        self.without_migration_if(true)
    }

    /// Leaves the tables alone like [`without_migration`](Self::without_migration)
    /// if `condition` is true and creates and upgrades them (the default) if it
    /// is false.
    pub fn without_migration_if(mut self, condition: bool) -> Self {
        self.migrate = !condition;
        self
    }

    /// How long one statement of the store may run before the server
    /// cancels it (default [`DEFAULT_STATEMENT_TIMEOUT`], 30 seconds);
    /// `None` leaves the server's setting (the role's or database's
    /// `statement_timeout`, else no limit).
    ///
    /// Every statement of the store touches a few rows by index and
    /// normally takes milliseconds; one that runs for half a minute waits
    /// for a lock or a server that is overloaded. Statements share their
    /// connection (they are pipelined), so a stuck one would also hold up
    /// the calls queued behind it; with the limit the call fails with
    /// `Unavailable` instead, and the caller retries as with any other
    /// outage. The longest statements are purges of many expired entries
    /// or dead jobs and an enqueue that waits for another open
    /// transaction holding the same unique key; raise the limit if yours
    /// legitimately take longer. Migrations at connect are exempt: they
    /// may wait for another process that migrates, and run without a
    /// limit.
    ///
    /// The limit is sent as `-c statement_timeout=<ms>` in the connection's
    /// `options` startup parameter, so it applies to every connection of
    /// the store from its start and never leaks to other sessions. It
    /// replaces a `statement_timeout` set for the role or database, but
    /// one set in the URL's own `options` wins. A connection pooler that
    /// does not accept the `options` startup parameter refuses the
    /// connection; with such a pooler use `None` and set the limit on the
    /// role (`ALTER ROLE bot SET statement_timeout = '30s'`). A zero
    /// duration turns the limit off. [`transactional`](PostgresStore::transactional)
    /// runs on your own connection and is not affected.
    pub fn statement_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.statement_timeout = timeout;
        self
    }

    /// Accepts only server certificates issued by `roots`, instead of those
    /// the operating system trusts: for a server whose certificate comes from
    /// a private authority, as with many managed databases. The connection
    /// uses TLS then, as with `sslmode=require`.
    #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
    pub fn tls_roots(mut self, roots: TrustRoots) -> Self {
        self.roots = Some(roots);
        self
    }

    /// Shows a server that asks for one the client certificate `identity`
    /// (mutual TLS). The connection
    /// uses TLS then, as with `sslmode=require`.
    #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
    pub fn tls_identity(mut self, identity: Identity) -> Self {
        self.identity = Some(identity);
        self
    }

    /// Takes the store's time from `clock` instead of the server's
    /// `now()`.
    ///
    /// For tests, which move a test clock to make entries expire and jobs
    /// come due. Never use it in processes that share the store: their
    /// clocks disagree, and expiry and lease ownership would too.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Connects, and creates or upgrades the tables (unless
    /// [`without_migration`](Self::without_migration) is set). A connection attempt gives up after
    /// 5 seconds unless the URL sets `connect_timeout`.
    ///
    /// Every connection of the store (the pool and the one that listens
    /// for new jobs) has TCP keepalives on, with a first probe after
    /// 30 seconds without traffic, then every 10 seconds, and gives up
    /// after 3 unanswered ones, so a server that went away without
    /// closing the connection is noticed within about a minute rather than
    /// the system default of two hours, and the connection is replaced.
    /// The URL's own `keepalives_idle` (and `keepalives=0`) takes
    /// precedence. Keepalives do not cover a query that is on its way when
    /// the network drops, so on Linux a connection also ends when sent data
    /// stays unacknowledged for 30 seconds, unless the URL sets
    /// `tcp_user_timeout`. Statements are limited by
    /// [`statement_timeout`](Self::statement_timeout).
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Invalid`) when the URL is invalid or asks for TLS
    /// without a TLS feature, the server refuses the login or has no such
    /// database, the account may not create the tables, or they are missing
    /// or of an older version and [`without_migration`](Self::without_migration) is set;
    /// (`Unavailable`) when the server cannot be reached; (`Corrupt`) when
    /// the schema was written by a newer version of this crate. The message
    /// never contains the password.
    pub async fn connect(self) -> Result<PostgresStore, StoreError> {
        let mut config: tokio_postgres::Config = self.url.parse().map_err(|source| {
            StoreError::invalid(format!(
                "postgres: the URL is invalid{}; it has the form \
                 `postgres://user:password@host:port/database`, with characters such as `@`, `/` \
                 and `%` in the password percent-encoded",
                invalid_option(&source)
            ))
        })?;
        if config.get_connect_timeout().is_none() {
            config.connect_timeout(Duration::from_secs(5));
        }
        if config.get_application_name().is_none() {
            config.application_name("rda");
        }
        keepalive(&mut config);
        if config.get_tcp_user_timeout().is_none() {
            config.tcp_user_timeout(TCP_USER_TIMEOUT);
        }
        if let Some(timeout) = self.statement_timeout {
            statement_timeout(&mut config, timeout);
        }
        if names_prefer(&self.url) {
            return Err(StoreError::invalid(
                "postgres: `sslmode=prefer` is not supported, as it would fall back to an \
                 unencrypted connection without saying so; use `sslmode=require` (feature `tls-aws-lc` \
                 or `tls-ring`) \
                 for TLS or `sslmode=disable` for a plain connection",
            ));
        }
        #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
        if self.roots.is_some() || self.identity.is_some() {
            if config.get_ssl_mode() == SslMode::Disable {
                return Err(StoreError::invalid(
                    "postgres: the URL turns TLS off (`sslmode=disable`), but `tls_roots` or \
                     `tls_identity` is set; remove one of the two",
                ));
            }
            config.ssl_mode(SslMode::Require);
        }
        #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
        let own = (self.roots.as_ref(), self.identity.as_ref());
        #[cfg(not(any(feature = "tls-aws-lc", feature = "tls-ring")))]
        let own = ();
        let tls = tls(&mut config, own)?;
        let mut first = pool::connect(&config, &tls).await?;
        let quoted = format!("\"{}\"", self.schema);
        schema::migrate(&mut first, &self.schema, &quoted, self.migrate).await?;
        Ok(PostgresStore {
            inner: Arc::new(Inner {
                pool: Pool::new(config, tls, self.connections, first),
                schema: self.schema,
                quoted: quoted.into(),
                clock: self.clock,
                signals: listen::Signals::new(),
                exclusive: Mutex::default(),
            }),
        })
    }
}

impl fmt::Debug for PostgresStoreBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The URL may hold a password.
        f.debug_struct("PostgresStoreBuilder")
            .field("schema", &self.schema)
            .field("connections", &self.connections)
            .field("migrate", &self.migrate)
            .field("statement_timeout", &self.statement_timeout)
            .finish_non_exhaustive()
    }
}

/// Turns on TCP keepalives with [`KEEPALIVE`], unless the URL set its
/// own idle time or turned them off.
fn keepalive(config: &mut tokio_postgres::Config) {
    if !config.get_keepalives() || config.get_keepalives_idle() != DEFAULT_KEEPALIVES_IDLE {
        return;
    }
    let (idle, interval, retries) = KEEPALIVE;
    config.keepalives_idle(idle);
    if config.get_keepalives_interval().is_none() {
        config.keepalives_interval(interval);
    }
    if config.get_keepalives_retries().is_none() {
        config.keepalives_retries(retries);
    }
}

/// Adds `statement_timeout` to the startup options of `config`, unless
/// the URL's options already set it.
fn statement_timeout(config: &mut tokio_postgres::Config, timeout: Duration) {
    let options = config.get_options().unwrap_or_default();
    if options.contains("statement_timeout") {
        return;
    }
    // Postgres reads a bare number as milliseconds; a nonzero duration
    // below one millisecond is rounded up so it does not turn the limit off.
    let mut millis = millis(timeout);
    if millis == 0 && !timeout.is_zero() {
        millis = 1;
    }
    let setting = format!("-c statement_timeout={millis}");
    let options = if options.trim().is_empty() {
        setting
    } else {
        format!("{options} {setting}")
    };
    config.options(options);
}

/// Whether `url` names `sslmode=prefer` itself (tokio-postgres reports
/// `prefer` for a URL without any `sslmode` too, which stays allowed).
/// Both the URL form (`?sslmode=prefer`) and the key-value form
/// (`sslmode = 'prefer'`) count.
fn names_prefer(url: &str) -> bool {
    let compact: String = url
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '\'')
        .collect::<String>()
        .to_ascii_lowercase();
    compact.contains("sslmode=prefer")
}

/// The authorities and the client certificate the builder was given.
#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
type Own<'a> = (Option<&'a TrustRoots>, Option<&'a Identity>);
#[cfg(not(any(feature = "tls-aws-lc", feature = "tls-ring")))]
type Own<'a> = ();

/// How to secure connections with `config`: TLS for `sslmode=require`
/// (with a TLS backend), else plain connections.
fn tls(config: &mut tokio_postgres::Config, own: Own<'_>) -> Result<Tls, StoreError> {
    if config.get_ssl_mode() != SslMode::Require {
        // `prefer` would try TLS and fail on a certificate that cannot be
        // verified; only an explicit `require` asks for TLS.
        config.ssl_mode(SslMode::Disable);
        return Ok(Tls::None);
    }
    #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
    {
        let client = rda_rt::tls::client_config_with(&[], own.0, own.1).map_err(|source| {
            StoreError::invalid(format!("postgres: cannot set up TLS: {source}"))
                .with_source(source)
        })?;
        Ok(Tls::Rustls(tokio_postgres_rustls::MakeRustlsConnect::new(
            client,
        )))
    }
    #[cfg(not(any(feature = "tls-aws-lc", feature = "tls-ring")))]
    let () = own;
    #[cfg(not(any(feature = "tls-aws-lc", feature = "tls-ring")))]
    Err(StoreError::invalid(
        "postgres: the URL asks for TLS (`sslmode=require`), which needs the feature \
         `tls-aws-lc` or `tls-ring` of rda-postgres",
    ))
}

/// What went wrong in `error`: the server's message when it sent one, else
/// the client's with its causes, which it leaves out of its own text ("error
/// connecting to server" alone does not say that nothing listens there).
fn describe(error: &tokio_postgres::Error) -> String {
    if let Some(db) = error.as_db_error() {
        return format!("{} ({})", db.message(), db.code().code());
    }
    let mut text = error.to_string();
    let mut cause = std::error::Error::source(error);
    while let Some(error) = cause {
        text = format!("{text}: {error}");
        cause = error.source();
    }
    text
}

/// Which option of a URL that was refused with `error` has an invalid value,
/// as ` (reason)`; empty when it was refused for another reason. The client's
/// other reasons quote parts of the URL, which may be of the password.
fn invalid_option(error: &tokio_postgres::Error) -> String {
    std::error::Error::source(error)
        .map(ToString::to_string)
        .filter(|cause| cause.starts_with("invalid value for option"))
        .map(|cause| format!(" ({cause})"))
        .unwrap_or_default()
}

/// A Postgres error as a store error of the [`kind`] its code says.
fn error(source: tokio_postgres::Error) -> StoreError {
    let message = format!("postgres: {}", describe(&source));
    StoreError::new(kind(source.code()), message).with_source(source)
}

/// What kind of failure the SQLSTATE `code` is; without one, the connection
/// failed.
///
/// `Invalid` for what the server refuses however often it is asked:
///
/// - class 22, a value it does not take, such as a NUL character in a key;
/// - class 42, a right the account lacks (`42501`) or a table, column or
///   function that does not exist;
/// - class 28, a login it refuses: a wrong password, an unknown account or
///   one that may not connect from here;
/// - class 3D, a database that does not exist;
/// - class 3F, a schema that does not exist.
///
/// `Unavailable` for the rest: a server that starts, stops, is overloaded or
/// is a replica at the moment, a statement that took too long.
fn kind(code: Option<&SqlState>) -> StoreErrorKind {
    let class = code.and_then(|code| code.code().get(..2));
    match class {
        Some("22" | "28" | "3D" | "3F" | "42") => StoreErrorKind::Invalid,
        _ => StoreErrorKind::Unavailable,
    }
}

/// Column `index` of `row`, which a statement that always returns a row
/// returned.
fn column<'a, T: tokio_postgres::types::FromSql<'a>>(
    row: Option<&'a Row>,
    index: usize,
    what: &str,
) -> Result<T, StoreError> {
    row.ok_or_else(|| StoreError::corrupt(format!("postgres: no reply to {what}")))?
        .try_get(index)
        .map_err(error)
}

/// The milliseconds of a duration, for statement parameters.
fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// A TTL in whole milliseconds for a key-value or lease statement: at least
/// 1, at most about a hundred years, since the statements add it to the
/// time, and the sum must fit a `bigint` also for `Duration::MAX`.
fn ttl_millis(duration: Duration) -> i64 {
    const LONGEST: i64 = 100 * 365 * 24 * 60 * 60 * 1000;
    millis(duration).clamp(1, LONGEST)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "lowercase identifier")]
    fn rejects_schema_names_that_need_quoting() {
        let _ = PostgresStore::builder("postgres://localhost/db").schema("my-bot");
    }

    #[test]
    fn refusals_that_last_are_no_outage() {
        for code in [
            SqlState::INSUFFICIENT_PRIVILEGE,
            SqlState::UNDEFINED_TABLE,
            SqlState::UNDEFINED_COLUMN,
            SqlState::UNDEFINED_FUNCTION,
            SqlState::INVALID_SCHEMA_NAME,
            SqlState::INVALID_PASSWORD,
            SqlState::INVALID_AUTHORIZATION_SPECIFICATION,
            SqlState::INVALID_CATALOG_NAME,
            SqlState::CHARACTER_NOT_IN_REPERTOIRE,
        ] {
            assert_eq!(kind(Some(&code)), StoreErrorKind::Invalid, "{code:?}");
        }
        for code in [
            SqlState::QUERY_CANCELED,
            SqlState::TOO_MANY_CONNECTIONS,
            SqlState::ADMIN_SHUTDOWN,
            SqlState::READ_ONLY_SQL_TRANSACTION,
            SqlState::T_R_DEADLOCK_DETECTED,
            SqlState::DISK_FULL,
        ] {
            assert_eq!(kind(Some(&code)), StoreErrorKind::Unavailable, "{code:?}");
        }
        assert_eq!(kind(None), StoreErrorKind::Unavailable);
    }

    #[test]
    fn the_builder_hides_the_url() {
        let builder = PostgresStore::builder("postgres://user:hunter2@localhost/db");
        assert!(!format!("{builder:?}").contains("hunter2"));
    }

    #[tokio::test]
    async fn invalid_urls_fail_without_the_password() {
        let error = PostgresStore::connect("postgres://user:hunter2@localhost:notaport/db")
            .await
            .unwrap_err();
        assert_eq!(error.kind(), StoreErrorKind::Invalid);
        assert!(!error.to_string().contains("hunter2"), "{error}");
        assert!(error.to_string().contains("`port`"), "{error}");

        // The client names the unknown option: here a part of the password.
        let error = PostgresStore::connect("host=localhost password=hunter1 hunter2=x")
            .await
            .unwrap_err();
        assert_eq!(error.kind(), StoreErrorKind::Invalid);
        assert!(!error.to_string().contains("hunter"), "{error}");
        assert!(error.to_string().contains("percent-encoded"), "{error}");
    }

    #[tokio::test]
    async fn a_failed_connection_says_why() {
        // Bound and dropped again: nothing listens on the port.
        let port = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let error = PostgresStore::connect(&format!("postgres://bot@127.0.0.1:{port}/db"))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), StoreErrorKind::Unavailable);
        let source = std::error::Error::source(&error).unwrap();
        let cause = source.source().unwrap().to_string();
        assert!(error.to_string().contains(&cause), "{error}");
    }

    #[test]
    fn the_statement_timeout_joins_the_url_options() {
        let mut config: tokio_postgres::Config = "postgres://localhost/db".parse().unwrap();
        statement_timeout(&mut config, Duration::from_secs(30));
        assert_eq!(config.get_options(), Some("-c statement_timeout=30000"));

        let mut config: tokio_postgres::Config =
            "postgres://localhost/db?options=-c%20search_path%3Dx"
                .parse()
                .unwrap();
        statement_timeout(&mut config, Duration::from_micros(10));
        assert_eq!(
            config.get_options(),
            Some("-c search_path=x -c statement_timeout=1")
        );

        // The URL's own setting wins.
        let mut config: tokio_postgres::Config =
            "postgres://localhost/db?options=-c%20statement_timeout%3D5s"
                .parse()
                .unwrap();
        statement_timeout(&mut config, Duration::from_secs(30));
        assert_eq!(config.get_options(), Some("-c statement_timeout=5s"));
    }

    #[test]
    fn keepalives_are_shortened_unless_the_url_sets_them() {
        let mut config: tokio_postgres::Config = "postgres://localhost/db".parse().unwrap();
        keepalive(&mut config);
        assert!(config.get_keepalives());
        assert_eq!(config.get_keepalives_idle(), Duration::from_secs(30));
        assert_eq!(
            config.get_keepalives_interval(),
            Some(Duration::from_secs(10))
        );
        assert_eq!(config.get_keepalives_retries(), Some(3));

        let mut config: tokio_postgres::Config = "postgres://localhost/db?keepalives_idle=600"
            .parse()
            .unwrap();
        keepalive(&mut config);
        assert_eq!(config.get_keepalives_idle(), Duration::from_secs(600));

        let mut config: tokio_postgres::Config =
            "postgres://localhost/db?keepalives=0".parse().unwrap();
        keepalive(&mut config);
        assert!(!config.get_keepalives());
        assert_eq!(config.get_keepalives_interval(), None);
    }

    /// A store on the test server in a schema of its own, or `None` when
    /// `RDA_TEST_POSTGRES_URL` is not set.
    async fn test_store(
        name: &str,
        timeout: Option<Option<Duration>>,
    ) -> Option<(PostgresStore, String)> {
        let url = std::env::var("RDA_TEST_POSTGRES_URL").ok()?;
        #[expect(clippy::disallowed_methods, reason = "a unique schema name per run")]
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let schema = format!("rda_test_{name}_{nanos}");
        let mut builder = PostgresStore::builder(&url).schema(&schema);
        if let Some(timeout) = timeout {
            builder = builder.statement_timeout(timeout);
        }
        Some((builder.connect().await.unwrap(), schema))
    }

    /// The `statement_timeout` of every pool connection, and drops the
    /// test's schema.
    async fn settings(store: &PostgresStore, schema: &str) -> Vec<String> {
        let mut settings = Vec::new();
        for _ in 0..store.inner.pool.slots() {
            let client = store.inner.pool.get().await.unwrap();
            let row = client
                .query_one("SHOW statement_timeout", &[])
                .await
                .unwrap();
            settings.push(row.get(0));
        }
        let client = store.inner.pool.get().await.unwrap();
        client
            .batch_execute(&format!("DROP SCHEMA \"{schema}\" CASCADE"))
            .await
            .unwrap();
        settings
    }

    #[tokio::test]
    async fn pool_connections_have_the_default_statement_timeout() {
        let Some((store, schema)) = test_store("timeout_default", None).await else {
            return;
        };
        assert_eq!(settings(&store, &schema).await, ["30s"; 4]);
    }

    #[tokio::test]
    async fn the_statement_timeout_can_be_changed_or_left_to_the_server() {
        let Some((store, schema)) =
            test_store("timeout_set", Some(Some(Duration::from_millis(1500)))).await
        else {
            return;
        };
        let client = store.inner.pool.get().await.unwrap();
        let error = client
            .query_one("SELECT pg_sleep(3)", &[])
            .await
            .unwrap_err();
        assert_eq!(error.code(), Some(&SqlState::QUERY_CANCELED));
        assert_eq!(settings(&store, &schema).await, ["1500ms"; 4]);

        // Without a limit of the store's, connections have the server's.
        let Some((store, schema)) = test_store("timeout_none", Some(None)).await else {
            return;
        };
        let url = std::env::var("RDA_TEST_POSTGRES_URL").unwrap();
        let (plain, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        let server: String = plain
            .query_one("SHOW statement_timeout", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(settings(&store, &schema).await, [server.as_str(); 4]);
    }

    #[tokio::test]
    async fn an_explicit_prefer_is_refused() {
        for url in [
            "postgres://localhost/db?sslmode=prefer",
            "host=localhost dbname=db sslmode = 'prefer'",
        ] {
            let error = PostgresStore::connect(url).await.unwrap_err();
            assert!(error.to_string().contains("sslmode=prefer"), "{error}");
        }
        assert!(!names_prefer("postgres://localhost/db"));
        assert!(!names_prefer("postgres://localhost/db?sslmode=disable"));
    }

    #[cfg(not(any(feature = "tls-aws-lc", feature = "tls-ring")))]
    #[tokio::test]
    async fn tls_needs_the_feature() {
        let error = PostgresStore::connect("postgres://localhost/db?sslmode=require")
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("`tls-aws-lc` or `tls-ring`"),
            "{error}"
        );
    }
}

#[cfg(all(test, any(feature = "tls-aws-lc", feature = "tls-ring")))]
mod tls_tests {
    use rda_base::rt::BoxFuture;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    /// Connects to `localhost` with what `settings` adds.
    fn connect(
        settings: impl FnOnce(PostgresStoreBuilder) -> PostgresStoreBuilder,
    ) -> impl FnOnce(u16) -> BoxFuture<'static, Result<PostgresStore, StoreError>> {
        move |port| {
            let url = format!("postgres://bot@localhost:{port}/db");
            Box::pin(settings(PostgresStore::builder(&url)).connect())
        }
    }

    fn pem(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/../rda-rt/tests/fixtures/tls/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// A server that asks for a client certificate and gets one byte after
    /// the handshake from `client`; `None` when the handshake fails.
    async fn first_byte<T>(client: impl FnOnce(u16) -> BoxFuture<'static, T>) -> Option<u8> {
        let server = Identity::from_pem(&pem("server.pem"), &pem("server-key.pem")).unwrap();
        let clients = TrustRoots::from_pem(&pem("ca.pem")).unwrap();
        let clients = rda_rt::tls::ClientCertificates::Required(&clients);
        let acceptor = rda_rt::tls::acceptor(&server, clients, &[]).unwrap();
        let listener = tokio::net::TcpListener::bind("localhost:0").await.unwrap();
        let client = client(listener.local_addr().unwrap().port());
        let server = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            // The client asks for TLS in plain text first.
            stream.read_exact(&mut [0; 8]).await.unwrap();
            stream.write_all(b"S").await.unwrap();
            let mut stream = acceptor.accept(stream).await.ok()?;
            stream.read_u8().await.ok()
        };
        let (mut client, mut server) = (std::pin::pin!(client), std::pin::pin!(server));
        tokio::select! {
            first = &mut server => first,
            _ = &mut client => server.await,
        }
    }

    #[tokio::test]
    async fn own_certificates_are_shown_and_checked() {
        let ca = || TrustRoots::from_pem(&pem("ca.pem")).unwrap();
        let identity = || Identity::from_pem(&pem("client.pem"), &pem("client-key.pem")).unwrap();
        let other = TrustRoots::from_pem(&pem("other-ca.pem")).unwrap();

        let both = connect(move |store| store.tls_roots(ca()).tls_identity(identity()));
        assert_eq!(first_byte(both).await, Some(0));
        let another = connect(move |store| store.tls_roots(other).tls_identity(identity()));
        assert_eq!(first_byte(another).await, None, "another authority");
        let anonymous = connect(move |store| store.tls_roots(ca()));
        assert_eq!(first_byte(anonymous).await, None, "no client certificate");
    }

    #[tokio::test]
    async fn own_certificates_and_a_url_without_tls_contradict_each_other() {
        let roots = TrustRoots::from_pem(&pem("ca.pem")).unwrap();
        let url = "postgres://localhost:1/db?sslmode=disable";
        let store = PostgresStore::builder(url).tls_roots(roots);
        let error = store.connect().await.unwrap_err();
        assert!(error.to_string().contains("sslmode=disable"), "{error}");
    }
}
