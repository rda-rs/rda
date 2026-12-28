//! [`QueueStore`] on Postgres: jobs in `<schema>.jobs`, dead jobs in
//! `<schema>.dead_jobs` (see `migrations/0003_queues.sql`).
//!
//! Claims take due rows with `FOR UPDATE SKIP LOCKED`, so workers in
//! several processes never wait for each other or get the same job.
//! Every other operation matches the claim token, so a worker whose claim
//! was taken over changes nothing.

use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_base::trace::TraceContext;
use rda_store::StoreError;
use rda_store::queue::{
    AttemptError, ClaimedJob, DeadJob, Enqueued, JobId, JobInfo, JobPriority, JobState,
    MAX_ERROR_LEN, NewJob, QueueListener, QueueStats, QueueStore, Retry,
};
use tokio_postgres::Row;
use tokio_postgres::types::Type;

use crate::{PURGE_BATCH, PostgresStore, column, millis};

/// The well-formed entries of a job's `errors`, oldest first, as rows of
/// `x(e, n)`. An entry is well-formed when it has the form the store
/// writes, `{"attempt": u32, "at": i64 ms, "message": text}`; others (a
/// row edited by hand) are left out instead of failing the whole query,
/// and an `errors` value that is not an array counts as one malformed
/// entry. The `CASE` makes the type checks run before the casts.
macro_rules! error_entries {
    () => {
        "FROM jsonb_array_elements(CASE WHEN jsonb_typeof(errors) = 'array' THEN errors \
           ELSE '[]'::jsonb END) WITH ORDINALITY AS x(e, n) \
         WHERE CASE WHEN jsonb_typeof(e) = 'object' \
             AND jsonb_typeof(e->'attempt') = 'number' \
             AND jsonb_typeof(e->'at') = 'number' \
             AND jsonb_typeof(e->'message') = 'string' \
           THEN (e->'attempt')::numeric = trunc((e->'attempt')::numeric) \
             AND (e->'attempt')::numeric BETWEEN 0 AND 4294967295 \
             AND (e->'at')::numeric = trunc((e->'at')::numeric) \
             AND (e->'at')::numeric BETWEEN -9223372036854775808 AND 9223372036854775807 \
           ELSE false END \
         ORDER BY n"
    };
}

/// The columns of a job's errors, oldest first: attempts, times and
/// messages of the well-formed entries (`error_entries!`) as three arrays,
/// then how many entries `errors` holds in all, so the malformed ones can
/// be reported.
macro_rules! errors {
    () => {
        concat!(
            "ARRAY(SELECT (e->'attempt')::numeric::bigint ",
            error_entries!(),
            "), ARRAY(SELECT (e->'at')::numeric::bigint ",
            error_entries!(),
            "), ARRAY(SELECT e->>'message' ",
            error_entries!(),
            "), CASE WHEN jsonb_typeof(errors) = 'array' THEN jsonb_array_length(errors) \
               ELSE 1 END"
        )
    };
}

/// `$1` queue, `$2` payload, `$3` run time or NULL, `$4` unique key or
/// NULL, `$5` priority level, `$6` now or NULL, `$7` traceparent or NULL.
const ENQUEUE: &str = "SELECT created, id FROM {s}.enqueue($1, $2, $3, $4, $5, $6, $7)";

/// `$1` queue, `$2` worker, `$3` max, `$4` visibility in ms, `$5` now or
/// NULL. Claims due jobs in rank order (the expression of the
/// `jobs_claim_order` index), skipping rows other claims lock. The lapse
/// saturates at the largest bigint. The attempt counts on from 0 when a
/// hand-edited row holds a negative one, and stops at the largest integer.
const CLAIM: &str = concat!(
    "
WITH t AS (
    SELECT coalesce($5, {s}.now_ms()) AS now,
        least(coalesce($5, {s}.now_ms())::numeric + $4, 9223372036854775807)::bigint AS lapse
),
picked AS (
    SELECT j.id, j.due_at
    FROM {s}.jobs AS j, t
    WHERE j.queue = $1 AND j.due_at <= t.now
    ORDER BY least(j.due_at, 9223372036852975807) + j.priority * 600000::bigint, j.id
    LIMIT $3
    FOR UPDATE OF j SKIP LOCKED
)
UPDATE {s}.jobs AS j
SET attempt = least(greatest(j.attempt, 0), 2147483646) + 1, claim = nextval('{s}.claims'), worker = $2,
    locked_until = t.lapse, due_at = t.lapse
FROM picked, t
WHERE j.id = picked.id
RETURNING j.id, j.attempt, j.priority, j.claim, j.locked_until, picked.due_at, j.payload,
    j.checkpoint, ",
    errors!(),
    ", j.trace"
);

/// `$1` id, `$2` queue, `$3` claim, `$4` visibility in ms, `$5` now or
/// NULL. Returns the new lapse, saturated at the largest bigint.
const HEARTBEAT: &str = "
WITH t AS (
    SELECT least(coalesce($5, {s}.now_ms())::numeric + $4, 9223372036854775807)::bigint AS lapse
)
UPDATE {s}.jobs
SET locked_until = t.lapse, due_at = t.lapse
FROM t
WHERE id = $1 AND queue = $2 AND claim = $3
RETURNING locked_until";

/// `$1` id, `$2` queue, `$3` claim, `$4` checkpoint.
const CHECKPOINT: &str = "
UPDATE {s}.jobs SET checkpoint = $4 WHERE id = $1 AND queue = $2 AND claim = $3 RETURNING 1";

/// `$1` id, `$2` queue, `$3` claim.
const COMPLETE: &str = "
DELETE FROM {s}.jobs WHERE id = $1 AND queue = $2 AND claim = $3 RETURNING 1";

/// `$1` id, `$2` queue, `$3` claim, `$4` retry time, `$5` whether to
/// refund the attempt, `$6` error or NULL, `$7` now or NULL.
const RELEASE: &str = "
UPDATE {s}.jobs
SET attempt = CASE WHEN $5 AND attempt > 0 THEN attempt - 1 ELSE attempt END,
    run_at = $4, due_at = $4, claim = NULL, worker = NULL, locked_until = NULL,
    errors = CASE
        WHEN $6::text IS NULL THEN errors
        ELSE {s}.push_error(errors, attempt, coalesce($7, {s}.now_ms()), $6)
    END
WHERE id = $1 AND queue = $2 AND claim = $3
RETURNING 1";

/// `$1` id, `$2` queue, `$3` claim, `$4` reason, `$5` error or NULL, `$6`
/// now or NULL.
const BURY: &str = "
WITH gone AS (
    DELETE FROM {s}.jobs WHERE id = $1 AND queue = $2 AND claim = $3
    RETURNING id, queue, priority, payload, checkpoint, unique_key, attempt, errors, trace
)
INSERT INTO {s}.dead_jobs
    (id, queue, priority, payload, checkpoint, unique_key, attempt, errors, reason, died_at,
     trace)
SELECT id, queue, priority, payload, checkpoint, unique_key, attempt,
    CASE
        WHEN $5::text IS NULL THEN errors
        ELSE {s}.push_error(errors, attempt, coalesce($6, {s}.now_ms()), $5)
    END,
    $4, coalesce($6, {s}.now_ms()), trace
FROM gone
RETURNING 1";

/// `$1` queue, `$2` unique key.
const FIND_UNIQUE: &str = "SELECT id FROM {s}.jobs WHERE queue = $1 AND unique_key = $2";

/// The parameters of [`ENQUEUE`]. Turns the job that holds the unique key
/// into the new one, with a new ID and nothing left of the old one, so
/// there is always one job with the key. No row when none holds it.
const REPLACE: &str = "
WITH held AS (
    SELECT id AS old FROM {s}.jobs WHERE queue = $1 AND unique_key = $4 FOR UPDATE
)
UPDATE {s}.jobs
SET id = nextval('{s}.job_ids'), payload = $2, run_at = coalesce($3, $6, {s}.now_ms()),
    due_at = coalesce($3, $6, {s}.now_ms()), priority = $5, trace = $7, attempt = 0,
    claim = NULL, worker = NULL, locked_until = NULL, checkpoint = NULL, errors = '[]'
FROM held
WHERE queue = $1 AND unique_key = $4
RETURNING true, id, held.old";

/// `$1` queue, `$2` id.
const REMOVE: &str = "DELETE FROM {s}.jobs WHERE queue = $1 AND id = $2 RETURNING 1";

/// `$1` queue, `$2` first ID minus one, `$3` limit.
const LIST: &str = concat!(
    "SELECT id, attempt, unique_key, priority, run_at, claim, worker, locked_until, payload, ",
    errors!(),
    ", checkpoint FROM {s}.jobs WHERE queue = $1 AND id > $2 ORDER BY id LIMIT $3"
);

/// `$1` queue.
const NEXT_DUE: &str = "SELECT min(due_at) FROM {s}.jobs WHERE queue = $1";

/// `$1` queue, `$2` the time to count at.
const STATS: &str = "
SELECT
    count(*) FILTER (WHERE claim IS NULL AND due_at > $2),
    count(*) FILTER (WHERE due_at <= $2),
    count(*) FILTER (WHERE claim IS NOT NULL AND due_at > $2),
    (SELECT count(*) FROM {s}.dead_jobs WHERE queue = $1),
    min(due_at) FILTER (WHERE due_at <= $2)
FROM {s}.jobs WHERE queue = $1";

/// `$1` queue, `$2` first ID minus one, `$3` limit.
const DEAD: &str = concat!(
    "SELECT id, attempt, unique_key, priority, checkpoint, payload, reason, died_at, ",
    errors!(),
    " FROM {s}.dead_jobs WHERE queue = $1 AND id > $2 ORDER BY id LIMIT $3"
);

/// `$1` queue, `$2` id, `$3` run time.
const RETRY_DEAD: &str = "SELECT created, id FROM {s}.retry_dead($1, $2, $3)";

/// `$1` queue, `$2` id.
const FORGET_DEAD_CHECKPOINT: &str =
    "UPDATE {s}.dead_jobs SET checkpoint = NULL WHERE queue = $1 AND id = $2 RETURNING 1";

/// `$1` queue, `$2` id.
const DELETE_DEAD: &str = "DELETE FROM {s}.dead_jobs WHERE queue = $1 AND id = $2 RETURNING 1";

/// `$1` queue, `$2` the cutoff, `$3` limit. Deletes up to that many dead
/// jobs, leaving out those another purge is at.
const PURGE_DEAD: &str = "
WITH purged AS (
    DELETE FROM {s}.dead_jobs WHERE id IN (
        SELECT id FROM {s}.dead_jobs WHERE queue = $1 AND died_at < $2
        ORDER BY died_at LIMIT $3 FOR UPDATE SKIP LOCKED
    ) RETURNING 1
)
SELECT count(*) FROM purged";

/// An error message or reason as stored: at most [`MAX_ERROR_LEN`] bytes,
/// cut at a character boundary, with NUL characters (which Postgres text
/// cannot hold) replaced.
fn cut(message: &str) -> String {
    let mut message = message.replace('\0', "\u{FFFD}");
    let mut end = message.len().min(MAX_ERROR_LEN);
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    message.truncate(end);
    message
}

fn lost(job: &ClaimedJob) -> StoreError {
    StoreError::conflict(format!(
        "the claim on job {} in queue `{}` was lost (claimed again, released, completed or \
         removed); stop working on it",
        job.id, job.queue
    ))
}

fn corrupt(what: &str) -> StoreError {
    StoreError::corrupt(format!("postgres: unexpected value in {what}"))
}

/// A job ID or claim token as a `bigint`, or `None` for one the store
/// never hands out.
fn id_param(id: u64) -> Option<i64> {
    i64::try_from(id).ok()
}

/// A page's lower bound: IDs above `after`.
fn after_param(after: Option<JobId>) -> i64 {
    after.map_or(0, |id| id_param(id.0).unwrap_or(i64::MAX))
}

fn limit_param(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

fn unsigned<T: TryFrom<i64>>(value: i64, what: &str) -> Result<T, StoreError> {
    T::try_from(value).map_err(|_| corrupt(what))
}

fn get<'a, T: tokio_postgres::types::FromSql<'a>>(
    row: &'a Row,
    index: usize,
    what: &str,
) -> Result<T, StoreError> {
    column(Some(row), index, what)
}

fn priority(row: &Row, index: usize, what: &str) -> Result<JobPriority, StoreError> {
    let level: i16 = get(row, index, what)?;
    u8::try_from(level)
        .ok()
        .and_then(JobPriority::from_level)
        .ok_or_else(|| corrupt(what))
}

/// The errors in the three array columns from `index` on, followed by
/// the count of all entries (see `errors!`). Malformed entries, which
/// the query left out, are logged and skipped, as a damaged record does
/// not keep the rest of a queue from being listed.
fn attempt_errors(
    row: &Row,
    index: usize,
    job: i64,
    what: &str,
) -> Result<Vec<AttemptError>, StoreError> {
    let attempts: Vec<Option<i64>> = get(row, index, what)?;
    let times: Vec<Option<i64>> = get(row, index + 1, what)?;
    let messages: Vec<Option<String>> = get(row, index + 2, what)?;
    let total: i32 = get(row, index + 3, what)?;
    let errors: Vec<AttemptError> = attempts
        .into_iter()
        .zip(times)
        .zip(messages)
        .filter_map(|((attempt, at), message)| {
            Some(AttemptError::new(
                u32::try_from(attempt?).ok()?,
                Wall::from_unix_millis(at?),
                message?,
            ))
        })
        .collect();
    let skipped = usize::try_from(total)
        .unwrap_or(0)
        .saturating_sub(errors.len());
    if skipped > 0 {
        tracing::warn!(
            job,
            skipped,
            "postgres: skipped malformed entries of a job's `errors` column (edited by hand?); \
             each entry must be {{\"attempt\": int, \"at\": ms, \"message\": text}}"
        );
    }
    Ok(errors)
}

/// A job's `attempt` column as the store reports it. A negative value (a
/// row edited by hand) reads as 0, with a warning, instead of failing the
/// listing of the whole queue.
fn attempt(row: &Row, index: usize, job: i64, what: &str) -> Result<u32, StoreError> {
    let attempt: i32 = get(row, index, what)?;
    u32::try_from(attempt).or_else(|_| {
        tracing::warn!(
            job,
            attempt,
            "postgres: a job's `attempt` column is negative (edited by hand?); it reads as 0"
        );
        Ok(0)
    })
}

/// A `(created, id)` row as an [`Enqueued`].
fn enqueued(row: &Row, what: &str) -> Result<Enqueued, StoreError> {
    let created: bool = get(row, 0, what)?;
    let id = JobId(unsigned(get(row, 1, what)?, what)?);
    Ok(if !created {
        Enqueued::Existing(id)
    } else if row.len() > 2 {
        // Only [`REPLACE`] names the job that is gone.
        let old = JobId(unsigned(get(row, 2, what)?, what)?);
        Enqueued::replaced(id, old)
    } else {
        Enqueued::Created(id)
    })
}

impl PostgresStore {
    /// Runs `statement`, [`ENQUEUE`] or [`REPLACE`], for `job`.
    async fn add(
        &self,
        statement: &'static str,
        queue: &str,
        job: &NewJob,
    ) -> Result<Option<Enqueued>, StoreError> {
        let run_at = job.run_at.map(Wall::as_unix_millis);
        let unique = job.unique_key.as_deref();
        let level = i16::from(job.priority.level());
        let now = self.now_param();
        let trace = job.trace.map(|trace| trace.traceparent());
        let row = self
            .query_opt(
                statement,
                &[
                    (&queue, Type::TEXT),
                    (&job.payload, Type::BYTEA),
                    (&run_at, Type::INT8),
                    (&unique, Type::TEXT),
                    (&level, Type::INT2),
                    (&now, Type::INT8),
                    (&trace, Type::TEXT),
                ],
            )
            .await?;
        row.map(|row| enqueued(&row, "enqueue")).transpose()
    }

    /// Runs a statement that matches `job`'s claim and returns a row when
    /// it still held; a missing row means the claim was lost.
    async fn settle(
        &self,
        job: &ClaimedJob,
        template: &str,
        extra: &[crate::Param<'_>],
    ) -> Result<(), StoreError> {
        let (Some(id), Some(claim)) = (id_param(job.id.0), id_param(job.claim)) else {
            return Err(lost(job));
        };
        let queue = &*job.queue;
        let mut params: Vec<crate::Param<'_>> = vec![
            (&id, Type::INT8),
            (&queue, Type::TEXT),
            (&claim, Type::INT8),
        ];
        params.extend_from_slice(extra);
        match self.query_opt(template, &params).await? {
            Some(_) => Ok(()),
            None => Err(lost(job)),
        }
    }

    /// [`release`](QueueStore::release) and [`fail`](QueueStore::fail).
    async fn release_with(
        &self,
        job: &ClaimedJob,
        retry: Retry,
        error: Option<&str>,
    ) -> Result<(), StoreError> {
        let at = retry.at.as_unix_millis();
        let error = error.map(cut);
        let now = self.now_param();
        self.settle(
            job,
            RELEASE,
            &[
                (&at, Type::INT8),
                (&retry.refund_attempt, Type::BOOL),
                (&error, Type::TEXT),
                (&now, Type::INT8),
            ],
        )
        .await
    }
}

impl QueueStore for PostgresStore {
    fn listen(&self, queue: &str) -> Option<QueueListener> {
        self.queue_listener(queue)
    }

    fn enqueue<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, Result<Enqueued, StoreError>> {
        Box::pin(async move {
            let added = self.add(ENQUEUE, queue, &job).await?;
            added.ok_or_else(|| corrupt("enqueue"))
        })
    }

    fn find_unique<'a>(
        &'a self,
        queue: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<JobId>, StoreError>> {
        Box::pin(async move {
            let what = "find_unique";
            self.query_opt(FIND_UNIQUE, &[(&queue, Type::TEXT), (&key, Type::TEXT)])
                .await?
                .map(|row| Ok(JobId(unsigned(get(&row, 0, what)?, what)?)))
                .transpose()
        })
    }

    fn replace<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, Result<Enqueued, StoreError>> {
        Box::pin(async move {
            loop {
                if job.unique_key.is_some()
                    && let Some(replaced) = self.add(REPLACE, queue, &job).await?
                {
                    return Ok(replaced);
                }
                // No job holds the key: this is the first one, unless
                // another process adds one at the same time.
                match self.add(ENQUEUE, queue, &job).await? {
                    Some(Enqueued::Existing(_)) => {}
                    Some(added) => return Ok(added),
                    None => return Err(corrupt("enqueue")),
                }
            }
        })
    }

    fn claim<'a>(
        &'a self,
        queue: &'a str,
        worker: &'a str,
        max: usize,
        visibility: Duration,
    ) -> BoxFuture<'a, Result<Vec<ClaimedJob>, StoreError>> {
        Box::pin(async move {
            if max == 0 {
                return Ok(Vec::new());
            }
            let max = limit_param(max);
            let visibility = millis(visibility);
            let now = self.now_param();
            let rows = self
                .query(
                    CLAIM,
                    &[
                        (&queue, Type::TEXT),
                        (&worker, Type::TEXT),
                        (&max, Type::INT8),
                        (&visibility, Type::INT8),
                        (&now, Type::INT8),
                    ],
                )
                .await?;
            let what = "claim";
            let mut jobs = rows
                .iter()
                .map(|row| {
                    Ok(ClaimedJob::new(
                        JobId(unsigned(get(row, 0, what)?, what)?),
                        queue,
                        get(row, 6, what)?,
                        unsigned(get(row, 3, what)?, what)?,
                        Wall::from_unix_millis(get(row, 4, what)?),
                        Wall::from_unix_millis(get(row, 5, what)?),
                    )
                    .attempt(attempt(row, 1, get(row, 0, what)?, what)?)
                    .priority(priority(row, 2, what)?)
                    .checkpoint(get(row, 7, what)?)
                    .last_error(attempt_errors(row, 8, get(row, 0, what)?, what)?.pop())
                    // A trace context that does not parse only loses the
                    // link; it never makes the job unreadable.
                    .trace(
                        get::<Option<&str>>(row, 12, what)?
                            .and_then(TraceContext::from_traceparent),
                    ))
                })
                .collect::<Result<Vec<_>, StoreError>>()?;
            // `RETURNING` keeps no order: hand the jobs out in claim order.
            let aging = millis(JobPriority::AGING);
            jobs.sort_by_key(|job| {
                let rank = job
                    .due_at
                    .as_unix_millis()
                    .saturating_add(i64::from(job.priority.level()).saturating_mul(aging));
                (rank, job.id)
            });
            Ok(jobs)
        })
    }

    fn heartbeat<'a>(
        &'a self,
        job: &'a ClaimedJob,
        visibility: Duration,
    ) -> BoxFuture<'a, Result<Wall, StoreError>> {
        Box::pin(async move {
            let (Some(id), Some(claim)) = (id_param(job.id.0), id_param(job.claim)) else {
                return Err(lost(job));
            };
            let queue = &*job.queue;
            let visibility = millis(visibility);
            let now = self.now_param();
            let row = self
                .query_opt(
                    HEARTBEAT,
                    &[
                        (&id, Type::INT8),
                        (&queue, Type::TEXT),
                        (&claim, Type::INT8),
                        (&visibility, Type::INT8),
                        (&now, Type::INT8),
                    ],
                )
                .await?
                .ok_or_else(|| lost(job))?;
            Ok(Wall::from_unix_millis(get(&row, 0, "heartbeat")?))
        })
    }

    fn checkpoint<'a>(
        &'a self,
        job: &'a ClaimedJob,
        data: Vec<u8>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move { self.settle(job, CHECKPOINT, &[(&data, Type::BYTEA)]).await })
    }

    fn complete<'a>(&'a self, job: &'a ClaimedJob) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(self.settle(job, COMPLETE, &[]))
    }

    fn release<'a>(
        &'a self,
        job: &'a ClaimedJob,
        retry: Retry,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(self.release_with(job, retry, None))
    }

    fn fail<'a>(
        &'a self,
        job: &'a ClaimedJob,
        retry: Retry,
        error: &'a str,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(self.release_with(job, retry, Some(error)))
    }

    fn bury<'a>(
        &'a self,
        job: &'a ClaimedJob,
        reason: &'a str,
        error: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let reason = reason.replace('\0', "\u{FFFD}");
            let error = error.map(cut);
            let now = self.now_param();
            self.settle(
                job,
                BURY,
                &[
                    (&reason, Type::TEXT),
                    (&error, Type::TEXT),
                    (&now, Type::INT8),
                ],
            )
            .await
        })
    }

    fn remove<'a>(&'a self, queue: &'a str, id: JobId) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let Some(id) = id_param(id.0) else {
                return Ok(false);
            };
            let row = self
                .query_opt(REMOVE, &[(&queue, Type::TEXT), (&id, Type::INT8)])
                .await?;
            Ok(row.is_some())
        })
    }

    fn list<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<JobInfo>, StoreError>> {
        self.list_after(queue, None, limit)
    }

    fn list_after<'a>(
        &'a self,
        queue: &'a str,
        after: Option<JobId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<JobInfo>, StoreError>> {
        Box::pin(async move {
            let after = after_param(after);
            let limit = limit_param(limit);
            let rows = self
                .query(
                    LIST,
                    &[
                        (&queue, Type::TEXT),
                        (&after, Type::INT8),
                        (&limit, Type::INT8),
                    ],
                )
                .await?;
            let what = "list";
            rows.iter()
                .map(|row| {
                    let claim: Option<i64> = get(row, 5, what)?;
                    let state = match claim {
                        None => JobState::waiting(Wall::from_unix_millis(get(row, 4, what)?)),
                        Some(_) => {
                            let worker: Option<&str> = get(row, 6, what)?;
                            let locked_until: Option<i64> = get(row, 7, what)?;
                            let locked_until = locked_until.ok_or_else(|| corrupt(what))?;
                            JobState::claimed(
                                worker.unwrap_or_default(),
                                Wall::from_unix_millis(locked_until),
                            )
                        }
                    };
                    let unique: Option<&str> = get(row, 2, what)?;
                    let id: i64 = get(row, 0, what)?;
                    Ok(
                        JobInfo::new(JobId(unsigned(id, what)?), state, get(row, 8, what)?)
                            .attempt(attempt(row, 1, id, what)?)
                            .unique_key(unique.map(Into::into))
                            .priority(priority(row, 3, what)?)
                            .errors(attempt_errors(row, 9, id, what)?)
                            .checkpoint(get(row, 13, what)?),
                    )
                })
                .collect()
        })
    }

    fn next_due<'a>(&'a self, queue: &'a str) -> BoxFuture<'a, Result<Option<Wall>, StoreError>> {
        Box::pin(async move {
            let row = self.query_opt(NEXT_DUE, &[(&queue, Type::TEXT)]).await?;
            let due: Option<i64> = column(row.as_ref(), 0, "next_due")?;
            Ok(due.map(Wall::from_unix_millis))
        })
    }

    fn dead<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DeadJob>, StoreError>> {
        self.dead_after(queue, None, limit)
    }

    fn dead_after<'a>(
        &'a self,
        queue: &'a str,
        after: Option<JobId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DeadJob>, StoreError>> {
        Box::pin(async move {
            let after = after_param(after);
            let limit = limit_param(limit);
            let rows = self
                .query(
                    DEAD,
                    &[
                        (&queue, Type::TEXT),
                        (&after, Type::INT8),
                        (&limit, Type::INT8),
                    ],
                )
                .await?;
            let what = "dead";
            rows.iter()
                .map(|row| {
                    let unique: Option<&str> = get(row, 2, what)?;
                    let reason: &str = get(row, 6, what)?;
                    let id: i64 = get(row, 0, what)?;
                    Ok(DeadJob::new(
                        JobId(unsigned(id, what)?),
                        get(row, 5, what)?,
                        reason,
                        Wall::from_unix_millis(get(row, 7, what)?),
                    )
                    .attempt(attempt(row, 1, id, what)?)
                    .unique_key(unique.map(Into::into))
                    .priority(priority(row, 3, what)?)
                    .checkpoint(get(row, 4, what)?)
                    .errors(attempt_errors(row, 8, id, what)?))
                })
                .collect()
        })
    }

    fn retry_dead<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
        at: Wall,
    ) -> BoxFuture<'a, Result<Option<Enqueued>, StoreError>> {
        Box::pin(async move {
            let Some(id) = id_param(id.0) else {
                return Ok(None);
            };
            let at = at.as_unix_millis();
            let row = self
                .query_opt(
                    RETRY_DEAD,
                    &[(&queue, Type::TEXT), (&id, Type::INT8), (&at, Type::INT8)],
                )
                .await?;
            row.map(|row| enqueued(&row, "retry_dead")).transpose()
        })
    }

    fn forget_dead_checkpoint<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let Some(id) = id_param(id.0) else {
                return Ok(false);
            };
            let row = self
                .query_opt(
                    FORGET_DEAD_CHECKPOINT,
                    &[(&queue, Type::TEXT), (&id, Type::INT8)],
                )
                .await?;
            Ok(row.is_some())
        })
    }

    fn delete_dead<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let Some(id) = id_param(id.0) else {
                return Ok(false);
            };
            let row = self
                .query_opt(DELETE_DEAD, &[(&queue, Type::TEXT), (&id, Type::INT8)])
                .await?;
            Ok(row.is_some())
        })
    }

    fn purge_dead<'a>(
        &'a self,
        queue: &'a str,
        before: Wall,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let before = before.as_unix_millis();
            let mut total = 0;
            loop {
                let row = self
                    .query_opt(
                        PURGE_DEAD,
                        &[
                            (&queue, Type::TEXT),
                            (&before, Type::INT8),
                            (&PURGE_BATCH, Type::INT8),
                        ],
                    )
                    .await?;
                let purged: i64 = column(row.as_ref(), 0, "purge_dead")?;
                total += unsigned::<u64>(purged, "purge_dead")?;
                if purged < PURGE_BATCH {
                    return Ok(total);
                }
            }
        })
    }

    fn stats<'a>(
        &'a self,
        queue: &'a str,
        now: Wall,
    ) -> BoxFuture<'a, Result<QueueStats, StoreError>> {
        Box::pin(async move {
            let at = now.as_unix_millis();
            let row = self
                .query_opt(STATS, &[(&queue, Type::TEXT), (&at, Type::INT8)])
                .await?;
            let what = "stats";
            let row = row.ok_or_else(|| corrupt(what))?;
            let mut stats = QueueStats::default();
            stats.scheduled = unsigned(get(&row, 0, what)?, what)?;
            stats.due = unsigned(get(&row, 1, what)?, what)?;
            stats.running = unsigned(get(&row, 2, what)?, what)?;
            stats.dead = unsigned(get(&row, 3, what)?, what)?;
            let oldest: Option<i64> = get(&row, 4, what)?;
            stats.oldest_due = oldest.map(Wall::from_unix_millis);
            Ok(stats)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_cut_at_a_character_boundary_without_nul() {
        let long = "é".repeat(MAX_ERROR_LEN);
        let cut = cut(&long);
        assert!(cut.len() <= MAX_ERROR_LEN && cut.chars().all(|c| c == 'é'));
        assert_eq!(super::cut("a\0b"), "a\u{FFFD}b");
    }

    #[test]
    fn the_claim_order_uses_the_aging_of_the_trait() {
        let aging = millis(JobPriority::AGING).to_string();
        assert!(CLAIM.contains(&format!("* {aging}::bigint")));
        for migration in [
            include_str!("../migrations/0003_queues.sql"),
            include_str!("../migrations/0006_claim_order_range.sql"),
        ] {
            assert!(migration.contains(&format!("priority * {aging}::bigint")));
        }
        let cap = i64::MAX - 3 * millis(JobPriority::AGING);
        assert!(CLAIM.contains(&format!("least(j.due_at, {cap})")));
        let index = include_str!("../migrations/0006_claim_order_range.sql");
        assert!(index.contains(&format!("least(due_at, {cap})")));
    }
}
