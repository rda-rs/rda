//! [`Memory`]: the in-process backend.

use std::collections::BTreeMap;
use std::fmt;
use std::future::ready;
use std::ops::Bound;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};

use crate::StoreError;
use crate::engine::{self, Entries, Table, Txn};
use crate::kv::{Expect, Kv, KvEntry};
use crate::lease::{Lease, LeaseStore};
use crate::queue::{
    ClaimedJob, DeadJob, Enqueued, JobId, JobInfo, NewJob, QueueListener, QueueSignals, QueueStats,
    QueueStore, Retry,
};

/// The in-process store backend: [`Kv`], [`LeaseStore`] and [`QueueStore`]
/// in memory.
///
/// Nothing survives the process, so use it for tests and for bots that need
/// no persistence; use `LocalStore` (the `local` feature) to keep data across
/// restarts. Behaviour is identical to the persistent backends, including
/// expiry, fences and claim recovery, so code tested against `Memory` runs
/// unchanged on them.
///
/// Time comes from the [`Clock`], so tests on a paused test clock control
/// expiry exactly. Every operation completes immediately under one mutex;
/// the returned futures never wait.
///
/// Cloning gives another handle to the same data.
///
/// # Examples
///
/// ```
/// # async fn run(clock: std::sync::Arc<dyn rda_base::time::Clock>) -> Result<(), rda_store::StoreError> {
/// use rda_store::{Expect, Kv, Memory};
///
/// let store = Memory::new(clock);
/// let version = store.put("greeting", b"hello".to_vec(), None, Expect::Absent).await?;
/// let entry = store.get("greeting").await?.unwrap();
/// assert_eq!((entry.value.as_slice(), entry.version), (&b"hello"[..], version));
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct Memory(Arc<Inner>);

struct Inner {
    clock: Arc<dyn Clock>,
    /// Every table in one map; keys are the table's index byte followed by
    /// the key within the table.
    data: Mutex<BTreeMap<Vec<u8>, Vec<u8>>>,
    signals: QueueSignals,
}

impl Memory {
    /// An empty store that measures expiry with `clock`.
    // On wasm32 the clock need not be `Send`: everything runs on the one
    // JavaScript thread.
    #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self(Arc::new(Inner {
            clock,
            data: Mutex::default(),
            signals: QueueSignals::new(),
        }))
    }

    /// Removes every expired [`Kv`] entry now and returns how many there were.
    ///
    /// Expired entries are invisible to reads either way; purging only frees
    /// their memory. Call it periodically if you write many entries with a
    /// TTL that are never read or overwritten again.
    pub fn purge_expired(&self) -> usize {
        let removed = self.run(engine::kv_purge_expired).unwrap_or(0);
        usize::try_from(removed).unwrap_or(usize::MAX)
    }

    /// Runs one operation under the lock with the current store time.
    fn run<T>(
        &self,
        op: impl FnOnce(&mut dyn Txn, Wall) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        // A panic while holding the lock cannot leave a map half-updated in a
        // way that breaks later operations, so poisoning is ignored.
        let mut data = self.0.data.lock().unwrap_or_else(PoisonError::into_inner);
        // Read the time under the lock, so operations see it in the order
        // they apply: an operation never acts at a time earlier than one
        // that was applied before it.
        let now = self.0.clock.wall();
        op(&mut MemoryTxn(&mut data), now)
    }

    fn ready<'a, T: Send + 'a>(
        &self,
        op: impl FnOnce(&mut dyn Txn, Wall) -> Result<T, StoreError>,
    ) -> BoxFuture<'a, Result<T, StoreError>> {
        Box::pin(ready(self.run(op)))
    }
}

impl fmt::Debug for Memory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let entries = self
            .0
            .data
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        f.debug_struct("Memory").field("entries", &entries).finish()
    }
}

struct MemoryTxn<'a>(&'a mut BTreeMap<Vec<u8>, Vec<u8>>);

fn full_key(table: Table, key: &[u8]) -> Vec<u8> {
    let mut full = Vec::with_capacity(key.len() + 1);
    full.push(table as u8);
    full.extend_from_slice(key);
    full
}

impl Txn for MemoryTxn<'_> {
    fn get(&mut self, table: Table, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.0.get(&full_key(table, key)).cloned())
    }

    fn put(&mut self, table: Table, key: &[u8], value: &[u8]) -> Result<(), StoreError> {
        self.0.insert(full_key(table, key), value.to_vec());
        Ok(())
    }

    fn remove(&mut self, table: Table, key: &[u8]) -> Result<(), StoreError> {
        self.0.remove(&full_key(table, key));
        Ok(())
    }

    fn scan(
        &mut self,
        table: Table,
        start: &[u8],
        end: Option<&[u8]>,
        limit: usize,
    ) -> Result<Entries, StoreError> {
        let end = match end {
            Some(end) => full_key(table, end),
            // The first key of the next table.
            None => vec![table as u8 + 1],
        };
        let range = (
            Bound::Included(full_key(table, start)),
            Bound::Excluded(end),
        );
        Ok(self
            .0
            .range::<Vec<u8>, _>(range)
            .take(limit)
            .map(|(key, value)| (key[1..].to_vec(), value.clone()))
            .collect())
    }
}

impl Kv for Memory {
    fn now(&self) -> BoxFuture<'_, Result<Wall, StoreError>> {
        Box::pin(ready(Ok(self.0.clock.wall())))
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

impl LeaseStore for Memory {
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

impl QueueStore for Memory {
    fn enqueue<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, Result<Enqueued, StoreError>> {
        let enqueued = self.run(|txn, now| engine::queue::enqueue(txn, queue, job, now));
        if let Ok(Enqueued::Created(_)) = enqueued {
            self.0.signals.notify(queue);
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
            self.0.signals.notify(queue);
        }
        Box::pin(ready(added))
    }

    fn listen(&self, queue: &str) -> Option<QueueListener> {
        Some(self.0.signals.listen(queue))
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
            self.0.signals.notify(queue);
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rda_base::time::{Wall, secs};
    use rda_rt::test::TestClock;

    use super::Memory;
    use crate::engine::queue;
    use crate::queue::{NewJob, QueueStore};

    #[tokio::test(start_paused = true)]
    async fn corrupt_job_records_are_quarantined() {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let store = Memory::new(Arc::new(clock));
        crate::conformance::corrupt_records(&store, |name, id| {
            let store = store.clone();
            async move {
                store.run(|txn, _| queue::corrupt(txn, name, id)).unwrap();
            }
        })
        .await;
    }

    /// A damaged record is reported (and so logged by `into_jobs`) by the
    /// claim that quarantines it, and never again. Checked on the claim
    /// result rather than through a log subscriber, whose callsite cache
    /// is shared with the tests running beside this one.
    #[tokio::test(start_paused = true)]
    async fn quarantined_jobs_are_reported_once() {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let store = Memory::new(Arc::new(clock));
        let id = store.enqueue("q", NewJob::new(vec![1])).await.unwrap().id();
        store.run(|txn, _| queue::corrupt(txn, "q", id)).unwrap();
        let mut reported = Vec::new();
        for _ in 0..2 {
            let claimed = store
                .run(|txn, now| queue::claim(txn, "q", "w", 10, secs(10), now))
                .unwrap();
            assert!(claimed.jobs.is_empty());
            reported.extend(claimed.quarantined);
        }
        assert_eq!(reported, vec![id]);
    }
}
