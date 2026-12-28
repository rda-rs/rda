//! [`LeaseStore`]: exclusive, expiring ownership of a named resource, with a
//! fence token.

use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Wall;

use crate::StoreError;

/// Ownership of a key in a [`LeaseStore`], valid until [`expires_at`].
///
/// Backends build one with [`Lease::new`].
///
/// [`expires_at`]: Self::expires_at
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Lease {
    /// The leased key.
    pub key: Box<str>,
    /// Who holds the lease, as given to [`LeaseStore::acquire`].
    pub owner: Box<str>,
    /// The fence token: increments every time the key gets a new owner and
    /// never goes back, not even across releases or restarts of a persistent
    /// backend. Writes guarded by a lease carry the fence, so a write from an
    /// owner that has since lost the lease can be recognised and rejected.
    pub fence: u64,
    /// When the lease ends unless it is renewed (store time).
    pub expires_at: Wall,
}

impl Lease {
    /// The lease of `key` held by `owner` with `fence`, ending at
    /// `expires_at` (store time). For backends: they return it from
    /// [`LeaseStore::acquire`] and [`LeaseStore::renew`].
    pub fn new(
        key: impl Into<Box<str>>,
        owner: impl Into<Box<str>>,
        fence: u64,
        expires_at: Wall,
    ) -> Self {
        Self {
            key: key.into(),
            owner: owner.into(),
            fence,
            expires_at,
        }
    }
}

/// Exclusive, expiring ownership of named resources (shard sessions,
/// singletons, partitions), with a monotonic fence token.
///
/// A lease is held by an *owner*: a string that identifies one running
/// instance (for example host name plus process ID plus a random suffix). Two
/// instances must never use the same owner string, or they would share the
/// lease.
///
/// # Names
///
/// A fence never starts again, so a store remembers every name that was
/// ever leased, also after the lease was released or expired: a record of
/// some tens of bytes that nothing deletes. Use names from a fixed set (a
/// shard, a task, a partition). For a resource of an open set, such as one
/// per user or per message, hash its ID to one of, say, 1024 names; the
/// resources that share a name then wait for each other.
///
/// Renew a lease well before it expires (RDA renews at a third of the TTL)
/// and stop working on the resource as soon as renewal fails with a
/// [`Conflict`](crate::StoreErrorKind::Conflict).
///
/// # Contract
///
/// Every backend passes [`conformance::lease`](crate::conformance::lease).
pub trait LeaseStore: MaybeSend + MaybeSync + 'static {
    /// Tries to take `key` for `owner` for `ttl`.
    ///
    /// Returns the new lease when the key was free (never leased, released or
    /// expired); its fence is one higher than the previous owner's. Returns
    /// `None` when another owner holds a live lease. When `owner` already
    /// holds the key, the lease is extended like [`renew`](Self::renew) and
    /// keeps its fence.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn acquire<'a>(
        &'a self,
        key: &'a str,
        owner: &'a str,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Option<Lease>, StoreError>>;

    /// Extends `lease` to `ttl` from now and returns the updated lease (same
    /// fence, later expiry).
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Conflict`](crate::StoreErrorKind::Conflict) when
    /// the lease has expired or another owner (or a later fence) holds the
    /// key; the caller has lost the resource and must stop using it.
    fn renew<'a>(
        &'a self,
        lease: &'a Lease,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Lease, StoreError>>;

    /// Gives up `lease` so another owner can acquire the key at once. Releasing
    /// a lease that has already expired or been taken over does nothing.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn release<'a>(&'a self, lease: &'a Lease) -> BoxFuture<'a, Result<(), StoreError>>;

    /// The live lease on `key`, or `None` when nobody holds it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn current<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Lease>, StoreError>>;
}
