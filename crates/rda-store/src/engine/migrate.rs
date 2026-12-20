//! Format migrations: bring a persistent store written by an older version
//! of RDA up to the current format, one version step at a time.
//!
//! Every table of a store holds durable data (key-value entries, leases
//! whose fences must never go back, jobs and dead jobs), so a step
//! rewrites records into the new layout and never drops them. Data that
//! can be rebuilt, such as session records and cache snapshots kept under
//! `Kv` keys, carries a format version of its own and is discarded by its
//! reader when that version is old; the store does not look inside it.
//!
//! A record that cannot be read in the old layout is left as it is: it was
//! already unreadable, and the queue keeps such a job quarantined.

use super::{Reader, Table, Txn, queue};
use crate::StoreError;
use crate::queue::JobPriority;

/// The oldest format version [`migrate`] can bring up to date.
pub(super) const OLDEST: u64 = 1;

/// Rewrites a store from format `from` to format `to` (`from <= to`),
/// running each version step in order inside the caller's transaction, so
/// a failure leaves the store as it was on a backend that rolls back.
///
/// # Errors
///
/// [`StoreError`] from the backend, or
/// [`Corrupt`](crate::StoreErrorKind::Corrupt) when there is no step for a
/// version in the range.
pub(super) fn migrate(txn: &mut dyn Txn, from: u64, to: u64) -> Result<(), StoreError> {
    for version in from..to {
        match version {
            1 => v1_to_v2(txn)?,
            2 => v2_to_v3(txn)?,
            3 => v3_to_v4(txn)?,
            _ => {
                return Err(StoreError::corrupt(format!(
                    "there is no migration from store format version {version}"
                )));
            }
        }
    }
    if from < 3 && to >= 3 {
        // Rebuilt once the records are in the current layout, which is
        // the only one the queue code reads.
        queue::rebuild_due_index(txn)?;
    }
    Ok(())
}

/// Version 2 added the failed attempts of a job (an empty list in a
/// migrated record, written just before the payload) and the dead table
/// (empty in a migrated store).
fn v1_to_v2(txn: &mut dyn Txn) -> Result<(), StoreError> {
    rewrite(txn, Table::Jobs, |raw| {
        let mut reader = Reader::new(raw);
        skip_v1_fields(&mut reader).ok()?;
        let at = raw.len() - reader.0.len();
        Some(insert(raw, at, &0u32.to_be_bytes()))
    })
}

/// Version 3 added the priority of a job (`Normal` in a migrated record,
/// written right after the attempt count, in live and dead records) and
/// keyed the due index by priority level, which [`migrate`] rebuilds at
/// the end.
fn v2_to_v3(txn: &mut dyn Txn) -> Result<(), StoreError> {
    let level = u32::from(JobPriority::Normal.level()).to_be_bytes();
    rewrite(txn, Table::Jobs, |raw| {
        skip_v2_fields(&mut Reader::new(raw)).ok()?;
        Some(insert(raw, 4, &level))
    })?;
    rewrite(txn, Table::Dead, |raw| {
        // Death time and reason, then the job record.
        let mut reader = Reader::new(raw);
        reader.u64().ok()?;
        reader.bytes().ok()?;
        let at = raw.len() - reader.0.len();
        skip_v2_fields(&mut reader).ok()?;
        Some(insert(raw, at + 4, &level))
    })
}

/// Version 4 added the trace context of the enqueuing work (none in a
/// migrated record, written just before the payload, in live and dead
/// records).
fn v3_to_v4(txn: &mut dyn Txn) -> Result<(), StoreError> {
    let none = u32::MAX.to_be_bytes();
    rewrite(txn, Table::Jobs, |raw| {
        let mut reader = Reader::new(raw);
        skip_v3_fields(&mut reader).ok()?;
        Some(insert(raw, raw.len() - reader.0.len(), &none))
    })?;
    rewrite(txn, Table::Dead, |raw| {
        // Death time and reason, then the job record.
        let mut reader = Reader::new(raw);
        reader.u64().ok()?;
        reader.bytes().ok()?;
        skip_v3_fields(&mut reader).ok()?;
        Some(insert(raw, raw.len() - reader.0.len(), &none))
    })
}

/// The fields of a version 1 job record before its payload.
fn skip_v1_fields(reader: &mut Reader<'_>) -> Result<(), StoreError> {
    reader.u32()?; // attempt
    reader.u64()?; // run time
    reader.u64()?; // claim
    reader.bytes()?; // worker
    reader.u64()?; // locked until
    reader.opt()?; // unique key
    reader.opt()?; // checkpoint
    Ok(())
}

/// The fields of a version 2 job record before its payload.
fn skip_v2_fields(reader: &mut Reader<'_>) -> Result<(), StoreError> {
    skip_v1_fields(reader)?;
    for _ in 0..reader.u32()? {
        reader.u32()?; // attempt
        reader.u64()?; // time
        reader.bytes()?; // message
    }
    Ok(())
}

/// The fields of a version 3 job record before its payload: a version 2
/// record with the priority level after the attempt count.
fn skip_v3_fields(reader: &mut Reader<'_>) -> Result<(), StoreError> {
    reader.u32()?; // attempt
    reader.u32()?; // priority level
    reader.u64()?; // run time
    reader.u64()?; // claim
    reader.bytes()?; // worker
    reader.u64()?; // locked until
    reader.opt()?; // unique key
    reader.opt()?; // checkpoint
    for _ in 0..reader.u32()? {
        reader.u32()?; // attempt
        reader.u64()?; // time
        reader.bytes()?; // message
    }
    Ok(())
}

/// Replaces every value of `table` that `change` gives a new form for.
fn rewrite(
    txn: &mut dyn Txn,
    table: Table,
    change: impl Fn(&[u8]) -> Option<Vec<u8>>,
) -> Result<(), StoreError> {
    for (key, raw) in txn.scan(table, &[], None, usize::MAX)? {
        if let Some(new) = change(&raw) {
            txn.put(table, &key, &new)?;
        }
    }
    Ok(())
}

/// `raw` with `bytes` inserted at `at`.
fn insert(raw: &[u8], at: usize, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + bytes.len());
    out.extend_from_slice(&raw[..at]);
    out.extend_from_slice(bytes);
    out.extend_from_slice(&raw[at..]);
    out
}

/// Writes job `id` of `queue` (due at `run_at`, waiting, no unique key or
/// checkpoint) in the layout of format `version` (1, 2 or 3), with its due
/// entry, plus from version 2 a dead job `id + 1` that died with reason
/// `"gave up"`, and marks the store as written in that format: a store as
/// an older version of RDA left it.
#[cfg(all(test, feature = "local", not(target_arch = "wasm32")))]
pub(crate) fn write_old_format(
    txn: &mut dyn Txn,
    version: u64,
    queue: &str,
    id: u64,
    run_at: rda_base::time::Wall,
    payload: &[u8],
) -> Result<(), StoreError> {
    use super::{FORMAT_KEY, Writer, name_prefix, ordered};
    use rda_base::time::Wall;

    let record = |writer: Writer| {
        let writer = writer.u32(0);
        // Version 3 put the priority level (Normal) after the attempt.
        let writer = if version >= 3 { writer.u32(1) } else { writer };
        let writer = writer
            .wall(run_at)
            .u64(0)
            .bytes(b"")
            .wall(Wall::from_unix_millis(i64::MIN))
            .opt(None)
            .opt(None);
        let writer = if version >= 2 { writer.u32(0) } else { writer };
        writer.rest(payload)
    };
    let key = |id: u64| {
        let mut key = name_prefix(queue);
        key.extend_from_slice(&id.to_be_bytes());
        key
    };
    txn.put(Table::Jobs, &key(id), &record(Writer::default()))?;
    let mut due = name_prefix(queue);
    if version >= 3 {
        // Version 3 keyed the due index by priority level.
        due.push(1);
    }
    due.extend_from_slice(&ordered(run_at).to_be_bytes());
    due.extend_from_slice(&id.to_be_bytes());
    txn.put(Table::Due, &due, &[])?;
    if version >= 2 {
        let dead = record(Writer::default().wall(run_at).bytes(b"gave up"));
        txn.put(Table::Dead, &key(id + 1), &dead)?;
    }
    txn.put(Table::Meta, b"counter", &(id + 1).to_be_bytes())?;
    txn.put(Table::Meta, FORMAT_KEY, &version.to_be_bytes())
}

/// Marks the store as written in format `version`.
#[cfg(all(test, feature = "local", not(target_arch = "wasm32")))]
pub(crate) fn mark_format(txn: &mut dyn Txn, version: u64) -> Result<(), StoreError> {
    txn.put(Table::Meta, super::FORMAT_KEY, &version.to_be_bytes())
}
