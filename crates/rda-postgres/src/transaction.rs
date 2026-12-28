//! Jobs added inside a transaction of the caller's own.

use rda_base::time::Wall;
use rda_store::StoreError;
use rda_store::queue::{Enqueued, JobId, NewJob};

use crate::PostgresStore;

/// A job to add inside a transaction of your own, from
/// [`PostgresStore::transactional`]: the job exists exactly when your
/// transaction's other writes do. It becomes visible to workers (and
/// wakes them) when the transaction commits, and is never added when it
/// rolls back.
///
/// It is the [`statement`](Self::statement) and its five parameters, so
/// it works with any Postgres client on the same database: bind
/// [`queue`](Self::queue), [`payload`](Self::payload),
/// [`run_at_millis`](Self::run_at_millis),
/// [`unique_key`](Self::unique_key) and
/// [`priority_level`](Self::priority_level) in that order, run it in the
/// transaction, and turn the row it returns into an [`Enqueued`] with
/// [`outcome`](Self::outcome). With the `tokio-postgres-07` feature,
/// `execute` does all of that on a `tokio_postgres` client or
/// transaction.
///
/// # Examples
///
/// With any client (here `tokio-postgres`, by hand):
///
/// ```no_run
/// # async fn demo(
/// #     store: &rda_postgres::PostgresStore,
/// #     client: &mut tokio_postgres::Client,
/// # ) -> Result<(), Box<dyn std::error::Error>> {
/// use rda_store::queue::NewJob;
///
/// let job = store.transactional("receipts", NewJob::new(b"order 42".to_vec()).unique("order:42"));
/// let transaction = client.transaction().await?;
/// transaction.execute("INSERT INTO orders (id) VALUES (42)", &[]).await?;
/// let row = transaction
///     .query_one(
///         job.statement(),
///         &[&job.queue(), &job.payload(), &job.run_at_millis(), &job.unique_key(), &job.priority_level()],
///     )
///     .await?;
/// let enqueued = job.outcome(row.get(0), row.get(1))?;
/// transaction.commit().await?;
/// # let _ = enqueued;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransactionalJob {
    statement: String,
    queue: String,
    payload: Vec<u8>,
    run_at: Option<i64>,
    unique_key: Option<String>,
    priority: i16,
}

impl PostgresStore {
    /// Prepares `job` for the queue `queue`, to be added inside a
    /// transaction of your own; see [`TransactionalJob`]. The rda
    /// framework's typed jobs prepare theirs with
    /// `Schedule::transactional`, which saves them in the form its
    /// workers read.
    ///
    /// A job without a [run time](NewJob::run_at) is due at the start of
    /// the transaction (server time). The job's [trace
    /// context](NewJob::trace), if any, is written into the statement
    /// itself, so the parameters stay the same five.
    pub fn transactional(&self, queue: &str, job: NewJob) -> TransactionalJob {
        let statement = match job.trace {
            None => self.enqueue_statement(),
            // A `traceparent` is lowercase hex and dashes only: safe as
            // a literal.
            Some(trace) => self.enqueue_statement().replace(
                "$5)",
                &format!("$5, job_trace => '{}')", trace.traceparent()),
            ),
        };
        TransactionalJob {
            statement,
            queue: queue.to_owned(),
            payload: job.payload,
            run_at: job.run_at.map(Wall::as_unix_millis),
            unique_key: job.unique_key.map(String::from),
            priority: i16::from(job.priority.level()),
        }
    }
}

impl TransactionalJob {
    /// The SQL statement: `SELECT created, id FROM <schema>.enqueue($1, $2,
    /// $3, $4, $5)`, see [`PostgresStore::enqueue_statement`]; for a job
    /// with a trace context, the statement also names it as a literal
    /// (`job_trace => '00-…'`).
    pub fn statement(&self) -> &str {
        &self.statement
    }

    /// `$1` (`text`): the queue.
    pub fn queue(&self) -> &str {
        &self.queue
    }

    /// `$2` (`bytea`): the payload.
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// `$3` (`bigint`): the run time in Unix milliseconds, or `None`
    /// (`NULL`) for the start of the transaction.
    pub fn run_at_millis(&self) -> Option<i64> {
        self.run_at
    }

    /// `$4` (`text`): the unique key, or `None` (`NULL`).
    pub fn unique_key(&self) -> Option<&str> {
        self.unique_key.as_deref()
    }

    /// `$5` (`smallint`): the
    /// [priority level](rda_store::queue::JobPriority::level).
    pub fn priority_level(&self) -> i16 {
        self.priority
    }

    /// The result of the statement's row `(created, id)`:
    /// [`Enqueued::Created`] with the new job's ID, or
    /// [`Enqueued::Existing`] with the job that holds the unique key.
    ///
    /// # Errors
    ///
    /// A `Corrupt` [`StoreError`] when `id` is negative, which the
    /// statement never returns.
    pub fn outcome(&self, created: bool, id: i64) -> Result<Enqueued, StoreError> {
        let id = JobId(u64::try_from(id).map_err(|_| {
            StoreError::corrupt("postgres: the enqueue statement returned a negative job ID")
        })?);
        Ok(if created {
            Enqueued::Created(id)
        } else {
            Enqueued::Existing(id)
        })
    }

    /// Runs the statement on `client`, usually a
    /// `tokio_postgres::Transaction`, and returns its result. While
    /// another open transaction has added a job with the same unique key,
    /// this waits for that transaction to end.
    ///
    /// # Errors
    ///
    /// An `Unavailable` [`StoreError`] when the statement fails, for
    /// example because the connection is lost; `Invalid` when the server
    /// refuses it: for data it rejects (a NUL character in the queue or
    /// key), when the client is connected to a database without the
    /// store's schema, or when its account may not use the store's tables;
    /// `Corrupt` for a row of the wrong shape. The transaction is aborted
    /// after a failed statement, as always, and must be rolled back.
    #[cfg(feature = "tokio-postgres-07")]
    pub async fn execute<C>(&self, client: &C) -> Result<Enqueued, StoreError>
    where
        C: tokio_postgres::GenericClient + Sync,
    {
        let row = client
            .query_one(
                self.statement(),
                &[
                    &self.queue(),
                    &self.payload(),
                    &self.run_at_millis(),
                    &self.unique_key(),
                    &self.priority_level(),
                ],
            )
            .await
            .map_err(crate::error)?;
        let (created, id) = row
            .try_get::<_, bool>(0)
            .and_then(|created| Ok((created, row.try_get::<_, i64>(1)?)))
            .map_err(|_| {
                StoreError::corrupt("postgres: the enqueue statement returned an unexpected row")
            })?;
        self.outcome(created, id)
    }
}
