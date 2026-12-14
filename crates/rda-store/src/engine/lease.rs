//! Lease operations.
//!
//! A lease record is `fence, expires_at, owner`. Releasing sets `expires_at`
//! to the minimum time instead of deleting the record, so the next owner's
//! fence still continues from the last one.

use std::time::Duration;

use rda_base::time::Wall;

use super::{Reader, Table, Txn, Writer, deadline};
use crate::StoreError;
use crate::lease::Lease;

struct Record {
    fence: u64,
    expires_at: Wall,
    owner: Box<str>,
}

impl Record {
    fn live(&self, now: Wall) -> bool {
        self.expires_at > now
    }

    fn lease(self, key: &str) -> Lease {
        Lease {
            key: key.into(),
            owner: self.owner,
            fence: self.fence,
            expires_at: self.expires_at,
        }
    }
}

fn read(txn: &mut dyn Txn, key: &str) -> Result<Option<Record>, StoreError> {
    let Some(raw) = txn.get(Table::Lease, key.as_bytes())? else {
        return Ok(None);
    };
    let mut reader = Reader::new(&raw);
    Ok(Some(Record {
        fence: reader.u64()?,
        expires_at: reader.wall()?,
        owner: reader.text()?,
    }))
}

fn write(txn: &mut dyn Txn, key: &str, record: &Record) -> Result<(), StoreError> {
    let raw = Writer::default()
        .u64(record.fence)
        .wall(record.expires_at)
        .bytes(record.owner.as_bytes())
        .0;
    txn.put(Table::Lease, key.as_bytes(), &raw)
}

pub(crate) fn acquire(
    txn: &mut dyn Txn,
    key: &str,
    owner: &str,
    ttl: Duration,
    now: Wall,
) -> Result<Option<Lease>, StoreError> {
    let previous = read(txn, key)?;
    let fence = match &previous {
        Some(record) if record.live(now) && *record.owner != *owner => return Ok(None),
        // The same owner acquiring again extends its lease.
        Some(record) if record.live(now) => record.fence,
        Some(record) => record.fence.checked_add(1).ok_or_else(|| {
            StoreError::corrupt(format!("the fence of lease `{key}` is exhausted"))
        })?,
        None => 1,
    };
    let record = Record {
        fence,
        expires_at: deadline(now, ttl),
        owner: owner.into(),
    };
    write(txn, key, &record)?;
    Ok(Some(record.lease(key)))
}

/// The record of `lease` if it is still the live holder of its key.
fn held(txn: &mut dyn Txn, lease: &Lease, now: Wall) -> Result<Option<Record>, StoreError> {
    Ok(read(txn, &lease.key)?
        .filter(|record| record.fence == lease.fence && record.owner == lease.owner)
        .filter(|record| record.live(now)))
}

pub(crate) fn renew(
    txn: &mut dyn Txn,
    lease: &Lease,
    ttl: Duration,
    now: Wall,
) -> Result<Lease, StoreError> {
    let Some(mut record) = held(txn, lease, now)? else {
        return Err(StoreError::conflict(format!(
            "the lease `{}` (fence {}) has expired or been taken over; stop using the \
             resource and acquire it again",
            lease.key, lease.fence
        )));
    };
    record.expires_at = deadline(now, ttl);
    write(txn, &lease.key, &record)?;
    Ok(record.lease(&lease.key))
}

pub(crate) fn release(txn: &mut dyn Txn, lease: &Lease, now: Wall) -> Result<(), StoreError> {
    if let Some(mut record) = held(txn, lease, now)? {
        record.expires_at = Wall::from_unix_millis(i64::MIN);
        write(txn, &lease.key, &record)?;
    }
    Ok(())
}

pub(crate) fn current(
    txn: &mut dyn Txn,
    key: &str,
    now: Wall,
) -> Result<Option<Lease>, StoreError> {
    Ok(read(txn, key)?
        .filter(|record| record.live(now))
        .map(|record| record.lease(key)))
}
