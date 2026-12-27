//! The store semantics, written once over an ordered byte-key map.
//!
//! [`Memory`](crate::Memory) and `LocalStore` both implement [`Txn`] (a
//! mutex-guarded `BTreeMap` and a redb write transaction) and call the
//! operations here, so the two backends behave identically by construction.
//!
//! Every operation runs inside one transaction. Operations read and decode
//! everything they need before their first write where they can, so a decode
//! error rarely leaves a half-applied change behind even in `Memory`, whose
//! transactions cannot roll back.

use std::time::Duration;

use rda_base::time::Wall;

use crate::StoreError;
use crate::kv::{Expect, KvEntry};

pub(crate) mod lease;
pub(crate) mod migrate;
pub(crate) mod queue;

/// The logical tables of a store: what a [`Tables`](crate::tables::Tables)
/// backend keeps apart. Each table is an ordered map from byte keys to byte
/// values; keys of different tables never meet.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Table {
    /// Store metadata: the ID counter and the format version.
    Meta,
    /// `Kv` entries by key.
    Kv,
    /// Lease records by key; kept after release so fences never go back.
    Lease,
    /// Job records by `(queue, id)`.
    Jobs,
    /// The due index: `(queue, priority level, due time, id)`, empty values.
    Due,
    /// Unique keys: `(queue, key)` to job ID.
    Unique,
    /// Dead jobs by `(queue, id)`.
    Dead,
}

impl Table {
    /// Every table, in the order of their indexes, for backends that create
    /// them up front.
    pub(crate) const ALL: [Table; 7] = [
        Table::Meta,
        Table::Kv,
        Table::Lease,
        Table::Jobs,
        Table::Due,
        Table::Unique,
        Table::Dead,
    ];

    /// The table's name in a persistent backend: a short lowercase ASCII
    /// word, unique among the tables. Part of the stored format, so it
    /// never changes; a backend may use it as a key prefix or column value.
    pub fn name(self) -> &'static str {
        match self {
            Table::Meta => "meta",
            Table::Kv => "kv",
            Table::Lease => "lease",
            Table::Jobs => "jobs",
            Table::Due => "due",
            Table::Unique => "unique",
            Table::Dead => "dead",
        }
    }
}

/// Key and value pairs returned by [`Txn::scan`], in key order.
pub type Entries = Vec<(Vec<u8>, Vec<u8>)>;

/// One transaction over the store's [tables](Table): reads and writes of
/// byte keys and values, compared byte by byte.
///
/// A [`Tables`](crate::tables::Tables) backend hands one to each store
/// operation. Reads see the transaction's own writes.
pub trait Txn {
    /// The value of `key` in `table`, if there is one.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn get(&mut self, table: Table, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError>;

    /// Sets `key` in `table` to `value`, replacing an earlier value.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn put(&mut self, table: Table, key: &[u8], value: &[u8]) -> Result<(), StoreError>;

    /// Removes `key` from `table`; nothing happens when it is not there.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn remove(&mut self, table: Table, key: &[u8]) -> Result<(), StoreError>;

    /// Up to `limit` entries of `table` with `start <= key < end` (no upper
    /// bound when `end` is `None`), in key order. Keys compare as unsigned
    /// bytes, a shorter key before a longer one it is a prefix of.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn scan(
        &mut self,
        table: Table,
        start: &[u8],
        end: Option<&[u8]>,
        limit: usize,
    ) -> Result<Entries, StoreError>;
}

/// The format version persistent backends record in [`Table::Meta`].
///
/// Raise it whenever a record or key layout changes, and add the step from
/// the previous version to [`migrate::migrate`].
pub(crate) const FORMAT_VERSION: u64 = 4;
const FORMAT_KEY: &[u8] = b"format";
const COUNTER_KEY: &[u8] = b"counter";

/// Records the format version in a new store, migrates one written in an
/// older format, and refuses one written in a newer format.
///
/// `location` names the store in error messages, such as
/// `"the store file data/bot.redb"`.
///
/// # Errors
///
/// [`Corrupt`](crate::StoreErrorKind::Corrupt) when the store was written
/// by a newer version of RDA, or in a format too old to migrate; the
/// backend's error when a read or write fails.
pub(crate) fn check_format(txn: &mut dyn Txn, location: &str) -> Result<(), StoreError> {
    let found = match txn.get(Table::Meta, FORMAT_KEY)? {
        None => return txn.put(Table::Meta, FORMAT_KEY, &FORMAT_VERSION.to_be_bytes()),
        Some(raw) => Reader::new(&raw).u64()?,
    };
    if found == FORMAT_VERSION {
        return Ok(());
    }
    if found > FORMAT_VERSION {
        return Err(StoreError::corrupt(format!(
            "{location} was written by a newer version of RDA (store format version {found}); \
             this version reads format versions up to {FORMAT_VERSION}. Upgrade RDA to the \
             version that wrote it or later, or use a different file"
        )));
    }
    if found < migrate::OLDEST {
        return Err(StoreError::corrupt(format!(
            "{location} has store format version {found}, which this version of RDA cannot \
             migrate (the oldest it migrates is {}); use a different file",
            migrate::OLDEST
        )));
    }
    migrate::migrate(txn, found, FORMAT_VERSION)?;
    txn.put(Table::Meta, FORMAT_KEY, &FORMAT_VERSION.to_be_bytes())?;
    tracing::info!(
        from = found,
        to = FORMAT_VERSION,
        "migrated {location} to the current store format"
    );
    Ok(())
}

/// The next value of the store-wide counter behind versions, fences of claims
/// and job IDs. Never returns the same value twice and never returns 0.
fn next_id(txn: &mut dyn Txn) -> Result<u64, StoreError> {
    let current = match txn.get(Table::Meta, COUNTER_KEY)? {
        Some(raw) => Reader::new(&raw).u64()?,
        None => 0,
    };
    let next = current
        .checked_add(1)
        .ok_or_else(|| StoreError::corrupt("the store's ID counter is exhausted"))?;
    txn.put(Table::Meta, COUNTER_KEY, &next.to_be_bytes())?;
    Ok(next)
}

// ---------------------------------------------------------------------------
// Encoding

/// Appends big-endian fields to a buffer.
#[derive(Default)]
pub(crate) struct Writer(pub(crate) Vec<u8>);

impl Writer {
    pub(crate) fn u32(mut self, value: u32) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    pub(crate) fn u64(mut self, value: u64) -> Self {
        self.0.extend_from_slice(&value.to_be_bytes());
        self
    }
    pub(crate) fn wall(self, value: Wall) -> Self {
        self.u64(ordered(value))
    }
    pub(crate) fn bytes(self, value: &[u8]) -> Self {
        let len = u32::try_from(value.len()).unwrap_or(u32::MAX);
        let mut this = self.u32(len);
        this.0.extend_from_slice(value);
        this
    }
    pub(crate) fn opt(self, value: Option<&[u8]>) -> Self {
        match value {
            None => self.u32(u32::MAX),
            Some(bytes) => self.bytes(bytes),
        }
    }
    pub(crate) fn rest(mut self, value: &[u8]) -> Vec<u8> {
        self.0.extend_from_slice(value);
        self.0
    }
}

/// Reads fields written by [`Writer`]; every short read is a corrupt record.
pub(crate) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn new(raw: &'a [u8]) -> Self {
        Self(raw)
    }
    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8], StoreError> {
        if self.0.len() < n {
            return Err(StoreError::corrupt("a stored record is truncated"));
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }
    pub(crate) fn u32(&mut self) -> Result<u32, StoreError> {
        let mut buf = [0; 4];
        buf.copy_from_slice(self.take(4)?);
        Ok(u32::from_be_bytes(buf))
    }
    pub(crate) fn u64(&mut self) -> Result<u64, StoreError> {
        let mut buf = [0; 8];
        buf.copy_from_slice(self.take(8)?);
        Ok(u64::from_be_bytes(buf))
    }
    pub(crate) fn wall(&mut self) -> Result<Wall, StoreError> {
        self.u64().map(from_ordered)
    }
    pub(crate) fn opt(&mut self) -> Result<Option<&'a [u8]>, StoreError> {
        match self.u32()? {
            u32::MAX => Ok(None),
            len => self.take(len as usize).map(Some),
        }
    }
    pub(crate) fn bytes(&mut self) -> Result<&'a [u8], StoreError> {
        self.opt()?
            .ok_or_else(|| StoreError::corrupt("a required field of a stored record is missing"))
    }
    pub(crate) fn text(&mut self) -> Result<Box<str>, StoreError> {
        to_text(self.bytes()?)
    }
    fn rest(self) -> &'a [u8] {
        self.0
    }
}

fn to_text(bytes: &[u8]) -> Result<Box<str>, StoreError> {
    std::str::from_utf8(bytes)
        .map(Box::from)
        .map_err(|_| StoreError::corrupt("a stored text field is not UTF-8"))
}

/// Maps wall time onto `u64` so that byte order matches time order.
fn ordered(wall: Wall) -> u64 {
    (wall.as_unix_millis() as u64) ^ (1 << 63)
}

fn from_ordered(raw: u64) -> Wall {
    Wall::from_unix_millis((raw ^ (1 << 63)) as i64)
}

/// A length-prefixed key part, so that prefixes of different names never
/// overlap.
fn name_prefix(name: &str) -> Vec<u8> {
    // Room for what a key adds to the name, at most a priority level, a due
    // time and an ID, so that building one allocates once.
    const TAIL: usize = 1 + 8 + 8;
    let key = Vec::with_capacity(size_of::<u32>() + name.len() + TAIL);
    Writer(key).bytes(name.as_bytes()).0
}

/// The smallest key greater than every key that starts with `prefix`, or
/// `None` when there is none.
fn prefix_end(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut end = prefix.to_vec();
    while let Some(last) = end.pop() {
        if last < u8::MAX {
            end.push(last + 1);
            return Some(end);
        }
    }
    None
}

fn deadline(now: Wall, ttl: Duration) -> Wall {
    now.saturating_add(ttl)
}

// ---------------------------------------------------------------------------
// Kv

/// Reads the version and the expiry of a stored entry; the value follows
/// them in the returned reader.
fn decode_kv(raw: &[u8]) -> Result<(u64, Option<Wall>, Reader<'_>), StoreError> {
    let mut reader = Reader::new(raw);
    let version = reader.u64()?;
    let expires_at = match reader.u32()? {
        0 => None,
        _ => Some(reader.wall()?),
    };
    Ok((version, expires_at, reader))
}

fn live_kv(txn: &mut dyn Txn, key: &str, now: Wall) -> Result<Option<KvEntry>, StoreError> {
    let Some(mut raw) = txn.get(Table::Kv, key.as_bytes())? else {
        return Ok(None);
    };
    let (version, expires_at, value) = decode_kv(&raw)?;
    if expires_at.is_some_and(|at| at <= now) {
        return Ok(None);
    }
    // The value stays in the buffer it was read into.
    let head = raw.len() - value.rest().len();
    raw.drain(..head);
    Ok(Some(KvEntry {
        value: raw,
        version,
        expires_at,
    }))
}

fn check_expect(live: Option<&KvEntry>, expect: Expect, key: &str) -> Result<(), StoreError> {
    let holds = match expect {
        Expect::Any => true,
        Expect::Absent => live.is_none(),
        Expect::Version(version) => live.is_some_and(|entry| entry.version == version),
    };
    if holds {
        Ok(())
    } else {
        Err(StoreError::conflict(format!(
            "the entry `{key}` does not match {expect:?}; read it again before writing"
        )))
    }
}

pub(crate) fn kv_get(
    txn: &mut dyn Txn,
    key: &str,
    now: Wall,
) -> Result<Option<KvEntry>, StoreError> {
    live_kv(txn, key, now)
}

pub(crate) fn kv_put(
    txn: &mut dyn Txn,
    key: &str,
    value: &[u8],
    ttl: Option<Duration>,
    expect: Expect,
    now: Wall,
) -> Result<u64, StoreError> {
    let live = live_kv(txn, key, now)?;
    check_expect(live.as_ref(), expect, key)?;
    let version = next_id(txn)?;
    // The version, whether it expires, when, and the value.
    let writer = Writer(Vec::with_capacity(8 + 4 + 8 + value.len())).u64(version);
    let writer = match ttl {
        None => writer.u32(0),
        Some(ttl) => writer.u32(1).wall(deadline(now, ttl)),
    };
    txn.put(Table::Kv, key.as_bytes(), &writer.rest(value))?;
    Ok(version)
}

pub(crate) fn kv_delete(
    txn: &mut dyn Txn,
    key: &str,
    expect: Expect,
    now: Wall,
) -> Result<bool, StoreError> {
    let live = live_kv(txn, key, now)?;
    check_expect(live.as_ref(), expect, key)?;
    txn.remove(Table::Kv, key.as_bytes())?;
    Ok(live.is_some())
}

/// How many entries [`kv_purge_expired`] holds in memory at a time.
const PURGE_BATCH: usize = 512;

/// Removes every expired `Kv` entry and returns how many there were. An
/// entry that cannot be read stays, and does not keep the others.
pub(crate) fn kv_purge_expired(txn: &mut dyn Txn, now: Wall) -> Result<u64, StoreError> {
    let mut removed = 0;
    let mut start = Vec::new();
    loop {
        let batch = txn.scan(Table::Kv, &start, None, PURGE_BATCH)?;
        let last_batch = batch.len() < PURGE_BATCH;
        for (key, raw) in batch {
            match decode_kv(&raw) {
                Ok((_, Some(expires_at), _)) if expires_at <= now => {
                    txn.remove(Table::Kv, &key)?;
                    removed += 1;
                }
                Ok(_) => {}
                Err(error) => tracing::warn!(
                    key = %String::from_utf8_lossy(&key),
                    %error,
                    "skipped an unreadable entry while removing the expired ones"
                ),
            }
            // The next key after this one.
            start = key;
            start.push(0);
        }
        if last_batch {
            return Ok(removed);
        }
    }
}
