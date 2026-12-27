//! Queue operations.
//!
//! A job lives in three tables: its record in [`Table::Jobs`] under
//! `(queue, id)`, one entry in the due index [`Table::Due`] under
//! `(queue, priority level, due time, id)`, and optionally its unique key in
//! [`Table::Unique`]. The due time is the run time of a waiting job and the
//! claim lapse of a claimed one, so lapsed claims show up in the same scan as
//! due jobs and recovery needs no sweep. A dead job lives only in
//! [`Table::Dead`] under `(queue, id)`: its death time and reason followed by
//! its job record.
//!
//! A job record holds, in order: the attempt count, the priority level,
//! the run time, the claim token, the worker, the claim lapse, the unique
//! key, the checkpoint, the newest errors, the enqueuer's trace context
//! (a `traceparent`, or none) and, taking the rest of the value, the
//! payload.

use std::time::Duration;

use rda_base::time::Wall;
use rda_base::trace::TraceContext;

use super::{Reader, Table, Txn, Writer, deadline, name_prefix, next_id, ordered, prefix_end};
use crate::StoreError;
use crate::queue::{
    AttemptError, ClaimedJob, DeadJob, Enqueued, JobId, JobInfo, JobPriority, JobState,
    MAX_ERROR_LEN, MAX_ERRORS, NewJob, QueueStats, Retry,
};

struct Record {
    attempt: u32,
    priority: JobPriority,
    run_at: Wall,
    /// The current claim token, 0 while the job is waiting.
    claim: u64,
    worker: Box<str>,
    locked_until: Wall,
    unique_key: Option<Box<str>>,
    checkpoint: Option<Vec<u8>>,
    /// The newest failed attempts, oldest first, at most [`MAX_ERRORS`].
    errors: Vec<AttemptError>,
    /// The trace context of the enqueuing work, if it had one.
    trace: Option<TraceContext>,
    payload: Vec<u8>,
}

impl Record {
    fn due(&self) -> Wall {
        if self.claim == 0 {
            self.run_at
        } else {
            self.locked_until
        }
    }

    /// Where the job stands in claim order: its due time, pushed back by
    /// the aging of its priority level.
    fn rank(&self) -> Wall {
        let levels = u32::from(self.priority.level());
        self.due()
            .saturating_add(JobPriority::AGING.saturating_mul(levels))
    }

    /// Records a failure of the current attempt, dropping the oldest
    /// errors beyond [`MAX_ERRORS`].
    fn push_error(&mut self, message: &str, now: Wall) {
        let mut end = message.len().min(MAX_ERROR_LEN);
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        self.errors.push(AttemptError {
            attempt: self.attempt,
            at: now,
            message: message[..end].into(),
        });
        let excess = self.errors.len().saturating_sub(MAX_ERRORS);
        self.errors.drain(..excess);
    }
}

fn job_key(queue: &str, id: JobId) -> Vec<u8> {
    let mut key = name_prefix(queue);
    key.extend_from_slice(&id.0.to_be_bytes());
    key
}

/// The start of the due index of `queue` at `priority`.
fn due_prefix(queue: &str, priority: JobPriority) -> Vec<u8> {
    let mut key = name_prefix(queue);
    key.push(priority.level());
    key
}

fn due_key(queue: &str, priority: JobPriority, due: Wall, id: JobId) -> Vec<u8> {
    let mut key = due_prefix(queue, priority);
    key.extend_from_slice(&ordered(due).to_be_bytes());
    key.extend_from_slice(&id.0.to_be_bytes());
    key
}

fn unique_key(queue: &str, unique: &str) -> Vec<u8> {
    let mut key = name_prefix(queue);
    key.extend_from_slice(unique.as_bytes());
    key
}

/// The trailing big-endian `u64` of a key.
fn trailing_u64(key: &[u8]) -> Result<u64, StoreError> {
    let start = key
        .len()
        .checked_sub(8)
        .ok_or_else(|| StoreError::corrupt("a queue index key is truncated"))?;
    Reader::new(&key[start..]).u64()
}

/// Replaces the whole due index with one entry per readable job record,
/// for a format migration that changed the index layout. An unreadable
/// record gets no entry, which keeps it quarantined.
pub(super) fn rebuild_due_index(txn: &mut dyn Txn) -> Result<(), StoreError> {
    for (key, _) in txn.scan(Table::Due, &[], None, usize::MAX)? {
        txn.remove(Table::Due, &key)?;
    }
    for (key, raw) in txn.scan(Table::Jobs, &[], None, usize::MAX)? {
        let mut reader = Reader::new(&key);
        let Ok(queue) = reader.text() else { continue };
        let (Ok(id), Ok(record)) = (reader.u64(), decode(&raw)) else {
            continue;
        };
        let due = due_key(&queue, record.priority, record.due(), JobId(id));
        txn.put(Table::Due, &due, &[])?;
    }
    Ok(())
}

fn decode(raw: &[u8]) -> Result<Record, StoreError> {
    decode_from(Reader::new(raw))
}

fn decode_from(mut reader: Reader<'_>) -> Result<Record, StoreError> {
    let attempt = reader.u32()?;
    let level = u8::try_from(reader.u32()?).ok();
    let priority = level
        .and_then(JobPriority::from_level)
        .ok_or_else(|| StoreError::corrupt("a stored job has an unknown priority"))?;
    let run_at = reader.wall()?;
    let claim = reader.u64()?;
    let worker = reader.text()?;
    let locked_until = reader.wall()?;
    let unique_key = reader.opt()?.map(super::to_text).transpose()?;
    let checkpoint = reader.opt()?.map(<[u8]>::to_vec);
    let count = reader.u32()?;
    let mut errors = Vec::with_capacity((count as usize).min(MAX_ERRORS));
    for _ in 0..count {
        errors.push(AttemptError {
            attempt: reader.u32()?,
            at: reader.wall()?,
            message: reader.text()?,
        });
    }
    // A trace context that does not parse is dropped rather than making
    // the whole job unreadable: it only links traces.
    let trace = reader
        .opt()?
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(TraceContext::from_traceparent);
    Ok(Record {
        attempt,
        priority,
        run_at,
        claim,
        worker,
        locked_until,
        unique_key,
        checkpoint,
        errors,
        trace,
        payload: reader.rest().to_vec(),
    })
}

fn encode(record: &Record) -> Vec<u8> {
    encode_into(Writer(Vec::with_capacity(encoded_len(record))), record)
}

/// Enough room for `record` in its encoded form.
fn encoded_len(record: &Record) -> usize {
    // The fields of a fixed size, the lengths of the others, and a trace
    // context.
    const FIXED: usize = 128;
    let errors: usize = record.errors.iter().map(|e| 16 + e.message.len()).sum();
    FIXED
        + record.worker.len()
        + record.unique_key.as_deref().map_or(0, str::len)
        + record.checkpoint.as_deref().map_or(0, <[u8]>::len)
        + errors
        + record.payload.len()
}

fn encode_into(writer: Writer, record: &Record) -> Vec<u8> {
    let count = u32::try_from(record.errors.len()).unwrap_or(u32::MAX);
    let mut writer = writer
        .u32(record.attempt)
        .u32(u32::from(record.priority.level()))
        .wall(record.run_at)
        .u64(record.claim)
        .bytes(record.worker.as_bytes())
        .wall(record.locked_until)
        .opt(record.unique_key.as_deref().map(str::as_bytes))
        .opt(record.checkpoint.as_deref())
        .u32(count);
    for error in &record.errors {
        writer = writer
            .u32(error.attempt)
            .wall(error.at)
            .bytes(error.message.as_bytes());
    }
    let trace = record.trace.map(|trace| trace.traceparent());
    writer
        .opt(trace.as_deref().map(str::as_bytes))
        .rest(&record.payload)
}

/// A dead job: when and why it died, then its record.
fn encode_dead(record: &Record, reason: &str, died_at: Wall) -> Vec<u8> {
    let writer = Writer::default().wall(died_at).bytes(reason.as_bytes());
    encode_into(writer, record)
}

fn decode_dead(raw: &[u8]) -> Result<(Wall, Box<str>, Record), StoreError> {
    let mut reader = Reader::new(raw);
    let died_at = reader.wall()?;
    let reason = reader.text()?;
    Ok((died_at, reason, decode_from(reader)?))
}

fn read(txn: &mut dyn Txn, queue: &str, id: JobId) -> Result<Option<Record>, StoreError> {
    txn.get(Table::Jobs, &job_key(queue, id))?
        .map(|raw| decode(&raw))
        .transpose()
}

/// Writes `record` and moves its due index entry from `old_due` (if any).
fn write(
    txn: &mut dyn Txn,
    queue: &str,
    id: JobId,
    record: &Record,
    old_due: Option<Wall>,
) -> Result<(), StoreError> {
    if let Some(old) = old_due {
        txn.remove(Table::Due, &due_key(queue, record.priority, old, id))?;
    }
    let key = due_key(queue, record.priority, record.due(), id);
    txn.put(Table::Due, &key, &[])?;
    txn.put(Table::Jobs, &job_key(queue, id), &encode(record))
}

fn delete(txn: &mut dyn Txn, queue: &str, id: JobId, record: &Record) -> Result<(), StoreError> {
    let key = due_key(queue, record.priority, record.due(), id);
    txn.remove(Table::Due, &key)?;
    txn.remove(Table::Jobs, &job_key(queue, id))?;
    if let Some(unique) = &record.unique_key {
        let key = unique_key(queue, unique);
        // Only free the key if it still points at this job.
        if let Some(raw) = txn.get(Table::Unique, &key)?
            && Reader::new(&raw).u64()? == id.0
        {
            txn.remove(Table::Unique, &key)?;
        }
    }
    Ok(())
}

/// The live job holding `unique` on `queue`, if any.
pub(crate) fn unique_holder(
    txn: &mut dyn Txn,
    queue: &str,
    unique: &str,
) -> Result<Option<JobId>, StoreError> {
    let Some(raw) = txn.get(Table::Unique, &unique_key(queue, unique))? else {
        return Ok(None);
    };
    let holder = JobId(Reader::new(&raw).u64()?);
    // A quarantined (undecodable) job never runs, so it does not hold its
    // key: a new job takes it over.
    let live = txn
        .get(Table::Jobs, &job_key(queue, holder))?
        .is_some_and(|raw| decode(&raw).is_ok());
    Ok(live.then_some(holder))
}

pub(crate) fn enqueue(
    txn: &mut dyn Txn,
    queue: &str,
    job: NewJob,
    now: Wall,
) -> Result<Enqueued, StoreError> {
    if let Some(unique) = &job.unique_key
        && let Some(holder) = unique_holder(txn, queue, unique)?
    {
        return Ok(Enqueued::Existing(holder));
    }
    let id = JobId(next_id(txn)?);
    let record = Record {
        attempt: 0,
        priority: job.priority,
        run_at: job.run_at.unwrap_or(now),
        claim: 0,
        worker: "".into(),
        locked_until: Wall::from_unix_millis(i64::MIN),
        unique_key: job.unique_key,
        checkpoint: None,
        errors: Vec::new(),
        trace: job.trace,
        payload: job.payload,
    };
    if let Some(unique) = &record.unique_key {
        txn.put(
            Table::Unique,
            &unique_key(queue, unique),
            &id.0.to_be_bytes(),
        )?;
    }
    write(txn, queue, id, &record, None)?;
    Ok(Enqueued::Created(id))
}

/// Adds `job` in place of the live job that holds its unique key.
pub(crate) fn replace(
    txn: &mut dyn Txn,
    queue: &str,
    job: NewJob,
    now: Wall,
) -> Result<Enqueued, StoreError> {
    let holder = match &job.unique_key {
        Some(unique) => unique_holder(txn, queue, unique)?,
        None => None,
    };
    if let Some(holder) = holder {
        remove(txn, queue, holder)?;
    }
    let added = enqueue(txn, queue, job, now)?;
    let id = added.id();
    Ok(holder.map_or(added, |old| Enqueued::Replaced { id, old }))
}

/// The result of [`claim`]: the claimed jobs, and the jobs whose records
/// did not decode and were quarantined on the way.
pub(crate) struct Claimed {
    pub(crate) jobs: Vec<ClaimedJob>,
    pub(crate) quarantined: Vec<JobId>,
}

impl Claimed {
    /// Logs the quarantined jobs of `queue` and returns the claimed ones.
    /// Called by the backends once the transaction is over, so no lock is
    /// held while the log subscriber runs.
    pub(crate) fn into_jobs(self, queue: &str) -> Vec<ClaimedJob> {
        for id in self.quarantined {
            tracing::warn!(
                queue,
                job = %id,
                "a stored job cannot be read (a damaged store, or data from an incompatible \
                 version); it was quarantined and never runs. Inspect it in the store or \
                 delete it with `QueueStore::remove`"
            );
        }
        self.jobs
    }
}

pub(crate) fn claim(
    txn: &mut dyn Txn,
    queue: &str,
    worker: &str,
    max: usize,
    visibility: Duration,
    now: Wall,
) -> Result<Claimed, StoreError> {
    let mut quarantined = Vec::new();
    if max == 0 {
        return Ok(Claimed {
            jobs: Vec::new(),
            quarantined,
        });
    }
    // Everything due at or before `now`: keys below
    // `(queue, level, now + 1 ms)`.
    let end = ordered(now.saturating_add(Duration::from_millis(1))).to_be_bytes();
    // Within a level the index is in claim order, so the first `max`
    // usable entries of each level hold the `max` best overall.
    let mut candidates = Vec::new();
    for &priority in JobPriority::ALL {
        let start = due_prefix(queue, priority);
        let stop = [&start[..], &end].concat();
        let found = due_records(txn, queue, start, &stop, max, &mut quarantined)?;
        candidates.extend(found);
    }
    candidates.sort_by_key(|(id, record)| (record.rank(), *id));
    candidates.truncate(max);

    let mut claimed = Vec::with_capacity(candidates.len());
    for (id, mut record) in candidates {
        let old_due = record.due();
        record.claim = next_id(txn)?;
        record.attempt = record.attempt.saturating_add(1);
        record.worker = worker.into();
        record.locked_until = deadline(now, visibility);
        write(txn, queue, id, &record, Some(old_due))?;
        claimed.push(ClaimedJob {
            id,
            queue: queue.into(),
            attempt: record.attempt,
            priority: record.priority,
            claim: record.claim,
            locked_until: record.locked_until,
            due_at: old_due,
            checkpoint: record.checkpoint,
            payload: record.payload,
            last_error: record.errors.pop(),
            trace: record.trace,
        });
    }
    Ok(Claimed {
        jobs: claimed,
        quarantined,
    })
}

/// Up to `max` usable records of the due index between `from` and
/// `stop`, in index order, dropping unusable entries on the way (see
/// [`due_record`]) and noting quarantined jobs in `quarantined`.
fn due_records(
    txn: &mut dyn Txn,
    queue: &str,
    mut from: Vec<u8>,
    stop: &[u8],
    max: usize,
    quarantined: &mut Vec<JobId>,
) -> Result<Vec<(JobId, Record)>, StoreError> {
    let mut found = Vec::new();
    while found.len() < max {
        let mut due = txn.scan(Table::Due, &from, Some(stop), max - found.len())?;
        let mut skipped = false;
        for (key, _) in &due {
            match due_record(txn, queue, key)? {
                Due::Record(id, record) => found.push((id, record)),
                Due::Quarantined(id) => {
                    quarantined.push(id);
                    skipped = true;
                }
                Due::Dangling => skipped = true,
            }
        }
        if !skipped {
            // A full batch without skips: either `max` is reached or the
            // scan returned everything there is.
            break;
        }
        // The next scan starts after this batch, so an entry is never
        // looked at twice.
        let Some((last, _)) = due.pop() else {
            break;
        };
        from = last;
        from.push(0);
    }
    Ok(found)
}

/// What a due index entry leads to; see [`due_record`].
enum Due {
    Record(JobId, Record),
    /// The job's record does not decode.
    Quarantined(JobId),
    /// The entry is malformed or its job is gone.
    Dangling,
}

/// The record behind the due index entry `key`, after dropping an entry
/// that cannot be used: one whose job is gone (a dangling entry) or whose
/// record does not decode. A record that does not decode is quarantined:
/// it stays in [`Table::Jobs`] for inspection, but without a due entry it
/// is never claimed again, so it cannot block the queue. [`remove`]
/// deletes it.
fn due_record(txn: &mut dyn Txn, queue: &str, key: &[u8]) -> Result<Due, StoreError> {
    let due = match trailing_u64(key).map(JobId) {
        Ok(id) => match txn.get(Table::Jobs, &job_key(queue, id))? {
            Some(raw) => match decode(&raw) {
                Ok(record) => Due::Record(id, record),
                Err(_) => Due::Quarantined(id),
            },
            None => Due::Dangling,
        },
        Err(_) => Due::Dangling,
    };
    if !matches!(due, Due::Record(..)) {
        txn.remove(Table::Due, key)?;
    }
    Ok(due)
}

/// The record of `job` if its claim is still the current one.
fn claimed(txn: &mut dyn Txn, job: &ClaimedJob) -> Result<Record, StoreError> {
    read(txn, &job.queue, job.id)?
        .filter(|record| record.claim == job.claim)
        .ok_or_else(|| {
            StoreError::conflict(format!(
                "the claim on job {} in queue `{}` was lost (claimed again, released, \
                 completed or removed); stop working on it",
                job.id, job.queue
            ))
        })
}

pub(crate) fn heartbeat(
    txn: &mut dyn Txn,
    job: &ClaimedJob,
    visibility: Duration,
    now: Wall,
) -> Result<Wall, StoreError> {
    let mut record = claimed(txn, job)?;
    let old_due = record.due();
    record.locked_until = deadline(now, visibility);
    write(txn, &job.queue, job.id, &record, Some(old_due))?;
    Ok(record.locked_until)
}

pub(crate) fn checkpoint(
    txn: &mut dyn Txn,
    job: &ClaimedJob,
    data: Vec<u8>,
) -> Result<(), StoreError> {
    let mut record = claimed(txn, job)?;
    record.checkpoint = Some(data);
    txn.put(Table::Jobs, &job_key(&job.queue, job.id), &encode(&record))
}

pub(crate) fn complete(txn: &mut dyn Txn, job: &ClaimedJob) -> Result<(), StoreError> {
    let record = claimed(txn, job)?;
    delete(txn, &job.queue, job.id, &record)
}

pub(crate) fn release(txn: &mut dyn Txn, job: &ClaimedJob, retry: Retry) -> Result<(), StoreError> {
    let record = claimed(txn, job)?;
    put_back(txn, job, record, retry)
}

pub(crate) fn fail(
    txn: &mut dyn Txn,
    job: &ClaimedJob,
    retry: Retry,
    error: &str,
    now: Wall,
) -> Result<(), StoreError> {
    let mut record = claimed(txn, job)?;
    record.push_error(error, now);
    put_back(txn, job, record, retry)
}

/// Makes the claimed `record` of `job` wait again until `retry.at`.
fn put_back(
    txn: &mut dyn Txn,
    job: &ClaimedJob,
    mut record: Record,
    retry: Retry,
) -> Result<(), StoreError> {
    let old_due = record.due();
    record.claim = 0;
    record.worker = "".into();
    record.locked_until = Wall::from_unix_millis(i64::MIN);
    record.run_at = retry.at;
    if retry.refund_attempt {
        record.attempt = record.attempt.saturating_sub(1);
    }
    write(txn, &job.queue, job.id, &record, Some(old_due))
}

pub(crate) fn remove(txn: &mut dyn Txn, queue: &str, id: JobId) -> Result<bool, StoreError> {
    let key = job_key(queue, id);
    let Some(raw) = txn.get(Table::Jobs, &key)? else {
        return Ok(false);
    };
    match decode(&raw) {
        Ok(record) => delete(txn, queue, id, &record)?,
        // A quarantined record: its due entry, if one is left, is dropped
        // by the next `claim` that reaches it; its unique key (unknown
        // now) is freed by the next `enqueue` that uses it.
        Err(_) => txn.remove(Table::Jobs, &key)?,
    }
    Ok(true)
}

/// How many entries [`scan_after`] holds in memory at a time: counting the
/// jobs of a queue must not copy all of them at once.
const SCAN_BATCH: usize = 512;

/// Visits the entries of `table` for `queue` with an ID after `after`, in
/// ID order, until `visit` accepted `limit` of them or there are no more.
/// `visit` returns whether it accepted an entry; a rejected (unreadable)
/// one does not count.
fn scan_after(
    txn: &mut dyn Txn,
    table: Table,
    queue: &str,
    after: Option<JobId>,
    limit: usize,
    mut visit: impl FnMut(&[u8], &[u8]) -> bool,
) -> Result<(), StoreError> {
    let prefix = name_prefix(queue);
    let end = prefix_end(&prefix);
    let mut from = match after.map(|id| id.0.checked_add(1)) {
        None => prefix,
        Some(Some(next)) => job_key(queue, JobId(next)),
        Some(None) => return Ok(()),
    };
    let mut accepted = 0;
    while accepted < limit {
        let want = (limit - accepted).min(SCAN_BATCH);
        let entries = txn.scan(table, &from, end.as_deref(), want)?;
        let Some((last, _)) = entries.last() else {
            break;
        };
        let full = entries.len() == want;
        from = last.clone();
        from.push(0);
        for (key, raw) in &entries {
            if visit(key, raw) {
                accepted += 1;
            }
        }
        if !full {
            break;
        }
    }
    Ok(())
}

fn state(record: &Record) -> JobState {
    if record.claim == 0 {
        JobState::Waiting {
            run_at: record.run_at,
        }
    } else {
        JobState::Claimed {
            worker: record.worker.clone(),
            locked_until: record.locked_until,
        }
    }
}

pub(crate) fn list(
    txn: &mut dyn Txn,
    queue: &str,
    after: Option<JobId>,
    limit: usize,
) -> Result<Vec<JobInfo>, StoreError> {
    let mut jobs = Vec::new();
    scan_after(txn, Table::Jobs, queue, after, limit, |key, raw| {
        // Records that do not decode are skipped, so one damaged job does
        // not hide the others.
        let (Ok(record), Ok(id)) = (decode(raw), trailing_u64(key)) else {
            return false;
        };
        jobs.push(JobInfo {
            id: JobId(id),
            attempt: record.attempt,
            state: state(&record),
            unique_key: record.unique_key,
            priority: record.priority,
            payload: record.payload,
            errors: record.errors,
            checkpoint: record.checkpoint,
        });
        true
    })?;
    Ok(jobs)
}

pub(crate) fn stats(txn: &mut dyn Txn, queue: &str, now: Wall) -> Result<QueueStats, StoreError> {
    let mut stats = QueueStats::default();
    scan_after(txn, Table::Jobs, queue, None, usize::MAX, |_, raw| {
        if let Ok(record) = decode(raw) {
            stats.add(&state(&record), now);
        }
        true
    })?;
    scan_after(txn, Table::Dead, queue, None, usize::MAX, |_, raw| {
        if decode_dead(raw).is_ok() {
            stats.dead += 1;
        }
        true
    })?;
    Ok(stats)
}

pub(crate) fn bury(
    txn: &mut dyn Txn,
    job: &ClaimedJob,
    reason: &str,
    error: Option<&str>,
    now: Wall,
) -> Result<(), StoreError> {
    let mut record = claimed(txn, job)?;
    if let Some(error) = error {
        record.push_error(error, now);
    }
    delete(txn, &job.queue, job.id, &record)?;
    record.claim = 0;
    record.worker = "".into();
    record.locked_until = Wall::from_unix_millis(i64::MIN);
    txn.put(
        Table::Dead,
        &job_key(&job.queue, job.id),
        &encode_dead(&record, reason, now),
    )
}

pub(crate) fn dead(
    txn: &mut dyn Txn,
    queue: &str,
    after: Option<JobId>,
    limit: usize,
) -> Result<Vec<DeadJob>, StoreError> {
    let mut jobs = Vec::new();
    scan_after(txn, Table::Dead, queue, after, limit, |key, raw| {
        let (Ok((died_at, reason, record)), Ok(id)) = (decode_dead(raw), trailing_u64(key)) else {
            return false;
        };
        jobs.push(DeadJob {
            id: JobId(id),
            payload: record.payload,
            checkpoint: record.checkpoint,
            attempt: record.attempt,
            unique_key: record.unique_key,
            priority: record.priority,
            reason,
            errors: record.errors,
            died_at,
        });
        true
    })?;
    Ok(jobs)
}

pub(crate) fn retry_dead(
    txn: &mut dyn Txn,
    queue: &str,
    id: JobId,
    at: Wall,
) -> Result<Option<Enqueued>, StoreError> {
    let key = job_key(queue, id);
    let Some(raw) = txn.get(Table::Dead, &key)? else {
        return Ok(None);
    };
    let (_, _, mut record) = decode_dead(&raw)?;
    if let Some(unique) = &record.unique_key
        && let Some(holder) = unique_holder(txn, queue, unique)?
    {
        return Ok(Some(Enqueued::Existing(holder)));
    }
    record.attempt = 0;
    record.run_at = at;
    if let Some(unique) = &record.unique_key {
        txn.put(
            Table::Unique,
            &unique_key(queue, unique),
            &id.0.to_be_bytes(),
        )?;
    }
    txn.remove(Table::Dead, &key)?;
    write(txn, queue, id, &record, None)?;
    Ok(Some(Enqueued::Created(id)))
}

pub(crate) fn forget_dead_checkpoint(
    txn: &mut dyn Txn,
    queue: &str,
    id: JobId,
) -> Result<bool, StoreError> {
    let key = job_key(queue, id);
    let Some(raw) = txn.get(Table::Dead, &key)? else {
        return Ok(false);
    };
    let (died_at, reason, mut record) = decode_dead(&raw)?;
    if record.checkpoint.take().is_some() {
        txn.put(Table::Dead, &key, &encode_dead(&record, &reason, died_at))?;
    }
    Ok(true)
}

pub(crate) fn delete_dead(txn: &mut dyn Txn, queue: &str, id: JobId) -> Result<bool, StoreError> {
    let key = job_key(queue, id);
    let found = txn.get(Table::Dead, &key)?.is_some();
    if found {
        txn.remove(Table::Dead, &key)?;
    }
    Ok(found)
}

pub(crate) fn purge_dead(txn: &mut dyn Txn, queue: &str, before: Wall) -> Result<u64, StoreError> {
    // In batches, so a large dead set (full payloads) is never held in
    // memory at once.
    const BATCH: usize = 256;
    let mut from = name_prefix(queue);
    let end = prefix_end(&from);
    let mut removed = 0;
    loop {
        let batch = txn.scan(Table::Dead, &from, end.as_deref(), BATCH)?;
        let Some((last, _)) = batch.last() else {
            break;
        };
        // The next batch starts right after the last key of this one.
        let mut next = last.clone();
        next.push(0);
        let full = batch.len() == BATCH;
        for (key, raw) in batch {
            // The death time leads the record; one that cannot be read goes
            // too.
            if Reader::new(&raw)
                .wall()
                .ok()
                .is_none_or(|died_at| died_at < before)
            {
                txn.remove(Table::Dead, &key)?;
                removed += 1;
            }
        }
        if !full {
            break;
        }
        from = next;
    }
    Ok(removed)
}

pub(crate) fn next_due(txn: &mut dyn Txn, queue: &str) -> Result<Option<Wall>, StoreError> {
    let mut next: Option<Wall> = None;
    for &priority in JobPriority::ALL {
        let start = due_prefix(queue, priority);
        let end = prefix_end(&start);
        let Some((key, _)) = txn
            .scan(Table::Due, &start, end.as_deref(), 1)?
            .into_iter()
            .next()
        else {
            continue;
        };
        // The key is `(queue, level, due, id)`: the due time follows the
        // level.
        let due = key
            .get(start.len()..start.len() + 8)
            .filter(|_| key.len() == start.len() + 16)
            .ok_or_else(|| StoreError::corrupt("a queue index key is truncated"))?;
        let due = super::from_ordered(Reader::new(due).u64()?);
        next = Some(next.map_or(due, |next| next.min(due)));
    }
    Ok(next)
}

/// Overwrites the record of job `id` with bytes that do not decode, as a
/// damaged file or a bug in an older version could leave it.
#[cfg(test)]
pub(crate) fn corrupt(txn: &mut dyn Txn, queue: &str, id: JobId) -> Result<(), StoreError> {
    txn.put(Table::Jobs, &job_key(queue, id), &[0xff, 0x01])
}
