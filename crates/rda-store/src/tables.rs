//! [`TableStore`]: the store semantics of [`Memory`](crate::Memory) on any
//! synchronous, transactional, ordered key-value backend.
//!
//! A backend implements [`Tables`]: it runs one closure at a time inside a
//! [`Transaction`] over a few ordered byte-key maps (the [`Table`]s).
//! [`TableStore`] puts [`Kv`], [`LeaseStore`] and [`QueueStore`] on top,
//! with the same code `Memory` and `LocalStore` use, so a new backend
//! behaves exactly like them, expiry, fences, claim recovery, priorities
//! and the dead set included, and passes the
//! [conformance suite](crate::conformance) by construction.
//!
//! This fits storage that answers synchronously, such as an embedded
//! database or the SQLite storage of a Cloudflare Durable Object. A
//! backend reached over the network implements the capability traits
//! directly instead.

use std::fmt;
use std::future::ready;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::{Clock, Wall};

use crate::StoreError;
use crate::engine::{self, Txn};
pub use crate::engine::{Entries, Table, Txn as Transaction};
use crate::kv::{Expect, Kv, KvEntry};
use crate::lease::{Lease, LeaseStore};
use crate::queue::{
    ClaimedJob, DeadJob, Enqueued, JobId, JobInfo, NewJob, QueueListener, QueueSignals, QueueStats,
    QueueStore, Retry,
};

/// A synchronous, transactional backend of ordered byte-key maps, one per
/// [`Table`]: what a [`TableStore`] needs.
///
/// # Contract
///
/// - [`transaction`](Self::transaction) runs `op` to completion before it
///   returns, and no other transaction runs at the same time (a mutex, or
///   a single-threaded runtime).
/// - When `op` returns `Ok`, all its writes are kept together; when it
///   returns `Err`, the backend should discard them. Store operations read
///   and decode what they need before their first write where they can, so
///   a backend that cannot roll back (as `Memory`) rarely keeps half of
///   one, but a backend that can should.
/// - Keys order as unsigned bytes ([`Transaction::scan`]).
pub trait Tables: MaybeSend + MaybeSync + 'static {
    /// Runs `op` in one transaction and returns its result.
    ///
    /// # Errors
    ///
    /// `op`'s error, or [`StoreError`] when the backend fails to start or
    /// keep the transaction.
    fn transaction<T>(
        &self,
        op: impl FnOnce(&mut dyn Transaction) -> Result<T, StoreError>,
    ) -> Result<T, StoreError>;
}

/// [`Kv`], [`LeaseStore`] and [`QueueStore`] on a [`Tables`] backend, with
/// the semantics of [`Memory`](crate::Memory). See the
/// [module docs](self).
///
/// Time comes from the [`Clock`]. Every operation is one transaction that
/// completes before the call returns; the returned futures never wait.
/// [`QueueStore::listen`] signals jobs enqueued through this value (and
/// its clones), not writes by other handles to the same storage.
pub struct TableStore<B> {
    inner: Arc<Inner<B>>,
}

struct Inner<B> {
    tables: B,
    clock: Arc<dyn Clock>,
    signals: QueueSignals,
}

impl<B> Clone for TableStore<B> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<B> fmt::Debug for TableStore<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TableStore").finish_non_exhaustive()
    }
}

impl<B: Tables> TableStore<B> {
    /// A store on `tables`, timed by `clock`.
    ///
    /// The format version is recorded in a new backend. A backend that
    /// holds data in an older format is migrated in the same transaction,
    /// keeping every entry, lease and job, as `LocalStore` (feature
    /// `local`) does; one written by a newer version of RDA is refused.
    ///
    /// # Errors
    ///
    /// [`StoreError`] ([`Corrupt`](crate::StoreErrorKind::Corrupt)) when
    /// the backend holds data written by a newer version of RDA, or the
    /// backend's own error.
    // On wasm32 the clock and backend need not be `Send`: everything runs
    // on the one JavaScript thread.
    #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
    pub fn open(tables: B, clock: Arc<dyn Clock>) -> Result<Self, StoreError> {
        tables.transaction(|txn| engine::check_format(txn, "the store"))?;
        Ok(Self {
            inner: Arc::new(Inner {
                tables,
                clock,
                signals: QueueSignals::new(),
            }),
        })
    }

    /// The backend.
    pub fn tables(&self) -> &B {
        &self.inner.tables
    }

    /// Runs one operation in a transaction with the current store time.
    fn run<T>(
        &self,
        op: impl FnOnce(&mut dyn Txn, Wall) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        self.inner.tables.transaction(|txn| {
            // Read inside the transaction, so operations see the time in
            // the order they apply.
            let now = self.inner.clock.wall();
            op(txn, now)
        })
    }

    fn ready<'a, T: MaybeSend + 'a>(
        &self,
        op: impl FnOnce(&mut dyn Txn, Wall) -> Result<T, StoreError>,
    ) -> BoxFuture<'a, Result<T, StoreError>> {
        Box::pin(ready(self.run(op)))
    }
}

impl<B: Tables> Kv for TableStore<B> {
    fn now(&self) -> BoxFuture<'_, Result<Wall, StoreError>> {
        Box::pin(ready(Ok(self.inner.clock.wall())))
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<KvEntry>, StoreError>> {
        self.ready(|txn, now| engine::kv_get(txn, key, now))
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        value: Vec<u8>,
        ttl: Option<Duration>,
        expect: Expect,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        self.ready(|txn, now| engine::kv_put(txn, key, &value, ttl, expect, now))
    }

    fn delete<'a>(
        &'a self,
        key: &'a str,
        expect: Expect,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        self.ready(|txn, now| engine::kv_delete(txn, key, expect, now))
    }

    fn purge_expired(&self) -> BoxFuture<'_, Result<u64, StoreError>> {
        self.ready(engine::kv_purge_expired)
    }
}

impl<B: Tables> LeaseStore for TableStore<B> {
    fn acquire<'a>(
        &'a self,
        key: &'a str,
        owner: &'a str,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
        self.ready(|txn, now| engine::lease::acquire(txn, key, owner, ttl, now))
    }

    fn renew<'a>(
        &'a self,
        lease: &'a Lease,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Lease, StoreError>> {
        self.ready(|txn, now| engine::lease::renew(txn, lease, ttl, now))
    }

    fn release<'a>(&'a self, lease: &'a Lease) -> BoxFuture<'a, Result<(), StoreError>> {
        self.ready(|txn, now| engine::lease::release(txn, lease, now))
    }

    fn current<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
        self.ready(|txn, now| engine::lease::current(txn, key, now))
    }
}

impl<B: Tables> QueueStore for TableStore<B> {
    fn enqueue<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, Result<Enqueued, StoreError>> {
        let enqueued = self.run(|txn, now| engine::queue::enqueue(txn, queue, job, now));
        if let Ok(Enqueued::Created(_)) = enqueued {
            self.inner.signals.notify(queue);
        }
        Box::pin(ready(enqueued))
    }

    fn find_unique<'a>(
        &'a self,
        queue: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<JobId>, StoreError>> {
        self.ready(|txn, _| engine::queue::unique_holder(txn, queue, key))
    }

    fn replace<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, Result<Enqueued, StoreError>> {
        let added = self.run(|txn, now| engine::queue::replace(txn, queue, job, now));
        if added.is_ok() {
            self.inner.signals.notify(queue);
        }
        Box::pin(ready(added))
    }

    fn listen(&self, queue: &str) -> Option<QueueListener> {
        Some(self.inner.signals.listen(queue))
    }

    fn claim<'a>(
        &'a self,
        queue: &'a str,
        worker: &'a str,
        max: usize,
        visibility: Duration,
    ) -> BoxFuture<'a, Result<Vec<ClaimedJob>, StoreError>> {
        let claimed = self
            .run(|txn, now| engine::queue::claim(txn, queue, worker, max, visibility, now))
            .map(|claimed| claimed.into_jobs(queue));
        Box::pin(ready(claimed))
    }

    fn heartbeat<'a>(
        &'a self,
        job: &'a ClaimedJob,
        visibility: Duration,
    ) -> BoxFuture<'a, Result<Wall, StoreError>> {
        self.ready(|txn, now| engine::queue::heartbeat(txn, job, visibility, now))
    }

    fn checkpoint<'a>(
        &'a self,
        job: &'a ClaimedJob,
        data: Vec<u8>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        self.ready(|txn, _| engine::queue::checkpoint(txn, job, data))
    }

    fn complete<'a>(&'a self, job: &'a ClaimedJob) -> BoxFuture<'a, Result<(), StoreError>> {
        self.ready(|txn, _| engine::queue::complete(txn, job))
    }

    fn release<'a>(
        &'a self,
        job: &'a ClaimedJob,
        retry: Retry,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        self.ready(|txn, _| engine::queue::release(txn, job, retry))
    }

    fn remove<'a>(&'a self, queue: &'a str, id: JobId) -> BoxFuture<'a, Result<bool, StoreError>> {
        self.ready(|txn, _| engine::queue::remove(txn, queue, id))
    }

    fn list<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<JobInfo>, StoreError>> {
        self.ready(|txn, _| engine::queue::list(txn, queue, None, limit))
    }

    fn next_due<'a>(&'a self, queue: &'a str) -> BoxFuture<'a, Result<Option<Wall>, StoreError>> {
        self.ready(|txn, _| engine::queue::next_due(txn, queue))
    }

    fn fail<'a>(
        &'a self,
        job: &'a ClaimedJob,
        retry: Retry,
        error: &'a str,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        self.ready(|txn, now| engine::queue::fail(txn, job, retry, error, now))
    }

    fn bury<'a>(
        &'a self,
        job: &'a ClaimedJob,
        reason: &'a str,
        error: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        self.ready(|txn, now| engine::queue::bury(txn, job, reason, error, now))
    }

    fn dead<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DeadJob>, StoreError>> {
        self.ready(|txn, _| engine::queue::dead(txn, queue, None, limit))
    }

    fn list_after<'a>(
        &'a self,
        queue: &'a str,
        after: Option<JobId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<JobInfo>, StoreError>> {
        self.ready(|txn, _| engine::queue::list(txn, queue, after, limit))
    }

    fn dead_after<'a>(
        &'a self,
        queue: &'a str,
        after: Option<JobId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DeadJob>, StoreError>> {
        self.ready(|txn, _| engine::queue::dead(txn, queue, after, limit))
    }

    fn stats<'a>(
        &'a self,
        queue: &'a str,
        now: Wall,
    ) -> BoxFuture<'a, Result<QueueStats, StoreError>> {
        self.ready(|txn, _| engine::queue::stats(txn, queue, now))
    }

    fn retry_dead<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
        at: Wall,
    ) -> BoxFuture<'a, Result<Option<Enqueued>, StoreError>> {
        let retried = self.run(|txn, _| engine::queue::retry_dead(txn, queue, id, at));
        if let Ok(Some(Enqueued::Created(_))) = retried {
            self.inner.signals.notify(queue);
        }
        Box::pin(ready(retried))
    }

    fn forget_dead_checkpoint<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        self.ready(|txn, _| engine::queue::forget_dead_checkpoint(txn, queue, id))
    }

    fn delete_dead<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        self.ready(|txn, _| engine::queue::delete_dead(txn, queue, id))
    }

    fn purge_dead<'a>(
        &'a self,
        queue: &'a str,
        before: Wall,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        self.ready(|txn, _| engine::queue::purge_dead(txn, queue, before))
    }
}
