//! [`Kv`]: versioned key-value storage with compare-and-set and expiry.

use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Wall;

use crate::StoreError;

/// A value read from a [`Kv`] store.
///
/// Backends build one with [`KvEntry::new`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct KvEntry {
    /// The stored bytes.
    pub value: Vec<u8>,
    /// The version the last write gave this entry. Pass it as
    /// [`Expect::Version`] to overwrite the entry only if nobody wrote it in
    /// between.
    ///
    /// Versions come from one counter per store, so they are never reused: a
    /// key that is deleted and written again gets a new, higher version and a
    /// stale compare-and-set cannot succeed by accident.
    pub version: u64,
    /// When the entry expires (store time, see [`Kv::now`]), or `None` if it
    /// does not.
    pub expires_at: Option<Wall>,
}

impl KvEntry {
    /// An entry holding `value` at `version`, expiring at `expires_at`
    /// (store time) or never when it is `None`. For backends: they return
    /// it from [`Kv::get`] and the other reads.
    pub fn new(value: Vec<u8>, version: u64, expires_at: Option<Wall>) -> Self {
        Self {
            value,
            version,
            expires_at,
        }
    }
}

/// The precondition of a [`Kv`] write.
///
/// The three cases are the whole space of a compare-and-set (no check, no
/// entry, this entry), so the enum is exhaustive by design.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Expect {
    /// Write unconditionally.
    Any,
    /// Write only if the key has no live entry (it was never written, was
    /// deleted, or has expired).
    Absent,
    /// Write only if the live entry has exactly this version.
    Version(u64),
}

/// Versioned key-value storage with compare-and-set and per-entry expiry.
///
/// This is the capability behind View state, Flow state, guild configuration
/// and deduplication keys. Keys are strings; namespace them by feature (for
/// example `"view:1234"`). Values are opaque bytes: encode them yourself.
///
/// # Time
///
/// Expiry is measured in *store time*, the backend's notion of wall time
/// ([`now`](Self::now)): the [`Clock`](rda_base::time::Clock) of an
/// in-process backend, the server clock of a networked one. Wall time is used
/// rather than monotonic time because entries outlive the process. An entry
/// whose expiry has passed reads as absent. Backends that do not drop
/// expired entries by themselves free their space in
/// [`purge_expired`](Self::purge_expired), which the owner of the store
/// calls now and then.
///
/// # Contract
///
/// Every backend passes [`conformance::kv`](crate::conformance::kv).
pub trait Kv: MaybeSend + MaybeSync + 'static {
    /// The backend's current time, against which expiry is measured.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Unavailable`](crate::StoreErrorKind::Unavailable)
    /// when a networked backend cannot be reached.
    fn now(&self) -> BoxFuture<'_, Result<Wall, StoreError>>;

    /// Reads the live entry for `key`, or `None` when there is none or it has
    /// expired.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails or the stored entry is corrupt.
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<KvEntry>, StoreError>>;

    /// Writes `value` under `key` if `expect` holds, and returns the new
    /// version.
    ///
    /// With `ttl` the entry expires that long after the write; with `None` it
    /// lives until it is overwritten or deleted. A write always replaces the
    /// previous expiry.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Conflict`](crate::StoreErrorKind::Conflict) when
    /// `expect` does not hold (nothing is written), or another kind when the
    /// backend fails.
    fn put<'a>(
        &'a self,
        key: &'a str,
        value: Vec<u8>,
        ttl: Option<Duration>,
        expect: Expect,
    ) -> BoxFuture<'a, Result<u64, StoreError>>;

    /// Deletes the entry for `key` if `expect` holds. Returns whether a live
    /// entry was removed; deleting an absent key with [`Expect::Any`] or
    /// [`Expect::Absent`] succeeds and returns `false`.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Conflict`](crate::StoreErrorKind::Conflict) when
    /// `expect` does not hold, or another kind when the backend fails.
    fn delete<'a>(
        &'a self,
        key: &'a str,
        expect: Expect,
    ) -> BoxFuture<'a, Result<bool, StoreError>>;

    /// Removes every expired entry and returns how many there were.
    ///
    /// Expired entries already read as absent; purging only frees the
    /// space they take, so call it periodically when entries are written
    /// with a TTL and may never be read or overwritten again. The default
    /// does nothing and returns 0, for backends that drop expired entries
    /// by themselves (such as one built on a server with native expiry).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn purge_expired(&self) -> BoxFuture<'_, Result<u64, StoreError>> {
        Box::pin(std::future::ready(Ok(0)))
    }
}
