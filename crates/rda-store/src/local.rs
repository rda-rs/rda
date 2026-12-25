//! [`LocalStore`]: the persistent single-process backend, one file on disk.

use std::fmt;
use std::future::Future;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use rda_base::rt::{BoxFuture, Runtime};
use rda_base::time::{Clock, Wall};
use redb::{Database, ReadableTable, TableDefinition, WriteTransaction};

use crate::StoreError;
use crate::engine::{self, Entries, Table, Txn};
use crate::kv::{Expect, Kv, KvEntry};
use crate::lease::{Lease, LeaseStore};
use crate::queue::{
    ClaimedJob, DeadJob, Enqueued, JobId, JobInfo, NewJob, QueueListener, QueueSignals, QueueStats,
    QueueStore, Retry,
};

/// The persistent store backend for one process on one machine:
/// [`Kv`], [`LeaseStore`] and [`QueueStore`] in a single database file.
///
/// Data survives restarts and crashes, so durable jobs, View state and leases
/// continue where the previous run stopped. Behaviour is identical to
/// [`Memory`](crate::Memory); both pass the same
/// [`conformance`](crate::conformance) suite.
///
/// # One process only
///
/// The file is locked exclusively while a `LocalStore` has it open: a second
/// process (or a second `open` in the same process) fails with
/// [`Unavailable`](crate::StoreErrorKind::Unavailable). This also keeps a
/// stray development instance from running beside the real bot on the same
/// data. The store does **not** work across containers or machines, and
/// should not be placed on a network file system; use a networked backend
/// (Redis) to share state between processes. Share one `LocalStore` within
/// the process by cloning it.
///
/// # Crash safety
///
/// Every operation is one ACID transaction, and every write is committed with
/// an `fsync` before its future completes: once an operation returns `Ok`,
/// its effect survives a crash or power loss. An operation interrupted by a
/// crash is either fully applied or not at all. After an unclean shutdown the
/// next [`open`](Self::open) recovers the file from its last committed state,
/// which may take a moment for a large file. Read-only operations do not
/// write to disk.
///
/// Writes are serialized, and each waits for the disk flush, so expect write
/// throughput in the hundreds to low thousands per second depending on the
/// disk; reads are much cheaper.
///
/// # Blocking
///
/// File I/O runs on the [`Runtime`]'s blocking thread pool, never on the
/// async executor. Dropping a returned future does not cancel the operation:
/// it may still be applied.
///
/// # Upgrades
///
/// The file records the format version it was written in. When a newer
/// version of RDA opens a file written in an older format,
/// [`open`](Self::open) migrates it in place, in one transaction, keeping
/// every key-value entry, lease, job and dead job; the migration is logged
/// at `info`. After that, an older version of RDA can no longer open the
/// file. A file written by a newer version of RDA than the one opening it
/// is refused with an error that names both format versions: upgrade RDA,
/// or point the bot at a different file.
///
/// # Time
///
/// Expiry is measured in wall time from the [`Clock`], so TTLs keep counting
/// while the process is down. A wall clock that jumps backwards extends
/// expiries by the size of the jump.
///
/// # Examples
///
/// ```no_run
/// # use std::sync::Arc;
/// # async fn run(clock: Arc<dyn rda_base::time::Clock>, runtime: Arc<dyn rda_base::rt::Runtime>) -> Result<(), rda_store::StoreError> {
/// use rda_store::{Expect, Kv, LocalStore};
///
/// let store = LocalStore::open("data/bot.redb", clock, runtime)?;
/// store.put("greeting", b"hello".to_vec(), None, Expect::Any).await?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct LocalStore(Arc<Inner>);

struct Inner {
    db: Database,
    path: PathBuf,
    clock: Arc<dyn Clock>,
    runtime: Arc<dyn Runtime>,
    signals: QueueSignals,
}

impl LocalStore {
    /// Opens the database file at `path`, creating it (and missing parent
    /// directories) when it does not exist.
    ///
    /// This blocks while the file is opened and, after an unclean shutdown,
    /// recovered; call it during startup, not from a busy async task. On Unix
    /// a new file is created readable and writable by its owner only.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with
    /// [`Unavailable`](crate::StoreErrorKind::Unavailable) when the file is
    /// already open (in this or another process) or cannot be created or
    /// read, and with [`Corrupt`](crate::StoreErrorKind::Corrupt) when it is
    /// not a store file, is damaged, or was written by a newer version of
    /// RDA (a file from an older version is migrated; see
    /// [Upgrades](Self#upgrades)).
    pub fn open(
        path: impl AsRef<Path>,
        clock: Arc<dyn Clock>,
        runtime: Arc<dyn Runtime>,
    ) -> Result<Self, StoreError> {
        let path = path.as_ref().to_path_buf();
        prepare_file(&path)?;
        let db = Database::create(&path).map_err(|error| backend(error, &path))?;
        let txn = db.begin_write().map_err(|error| backend(error, &path))?;
        {
            let mut tables = RedbTxn::new(&txn);
            for table in Table::ALL {
                txn.open_table(definition(table))
                    .map_err(|error| backend(error, &path))?;
            }
            engine::check_format(&mut tables, &format!("the store file {}", path.display()))?;
        }
        txn.commit().map_err(|error| backend(error, &path))?;
        Ok(Self(Arc::new(Inner {
            db,
            path,
            clock,
            runtime,
            signals: QueueSignals::new(),
        })))
    }

    /// The path of the database file.
    pub fn path(&self) -> &Path {
        &self.0.path
    }

    /// Removes every expired [`Kv`] entry and returns how many there were.
    ///
    /// Expired entries are invisible to reads either way; purging frees their
    /// space in the file. Call it periodically if you write many entries with
    /// a TTL that are never read or overwritten again.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the file cannot be read or written.
    pub fn purge_expired(&self) -> BoxFuture<'static, Result<u64, StoreError>> {
        self.run(engine::kv_purge_expired)
    }

    /// Runs one operation in its own write transaction on the blocking pool.
    /// The transaction is committed (with fsync) only if the operation wrote
    /// something and succeeded; otherwise it is aborted.
    fn run<T, F>(&self, op: F) -> BoxFuture<'static, Result<T, StoreError>>
    where
        T: Send + 'static,
        F: FnOnce(&mut dyn Txn, Wall) -> Result<T, StoreError> + Send + 'static,
    {
        let inner = Arc::clone(&self.0);
        let (sender, receiver) = oneshot();
        let work = move || {
            let result = (|| {
                let txn = inner
                    .db
                    .begin_write()
                    .map_err(|error| backend(error, &inner.path))?;
                // Read the time only once this transaction holds the write
                // lock: an operation queued behind others (or behind a slow
                // fsync) then acts at the time it applies, never at a time
                // earlier than an operation applied before it. Otherwise a
                // claim could see a heartbeat's renewal as already lapsed,
                // or a TTL would start before the write happened.
                let now = inner.clock.wall();
                let mut tables = RedbTxn::new(&txn);
                let result = op(&mut tables, now);
                let dirty = tables.dirty;
                match result {
                    Ok(value) if dirty => {
                        txn.commit().map_err(|error| backend(error, &inner.path))?;
                        Ok(value)
                    }
                    other => {
                        txn.abort().map_err(|error| backend(error, &inner.path))?;
                        other
                    }
                }
            })();
            // Let go of the database before reporting, so that once the last
            // handle is dropped after an awaited operation, the file is closed
            // and can be opened again at once.
            drop(inner);
            sender.send(result);
        };
        // The handle is dropped: the work runs to completion detached.
        drop(self.0.runtime.spawn_blocking(Box::new(work)));
        Box::pin(receiver)
    }
}

impl fmt::Debug for LocalStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalStore")
            .field("path", &self.0.path)
            .finish_non_exhaustive()
    }
}

/// Creates missing parent directories and, on Unix, an empty owner-only file
/// that redb then initializes.
fn prepare_file(path: &Path) -> Result<(), StoreError> {
    let io = |error: std::io::Error| {
        StoreError::unavailable(format!(
            "cannot create the store file `{}`: {error}",
            path.display()
        ))
        .with_source(error)
    };
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(io)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
        {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io(error)),
        }
    }
    Ok(())
}

/// The redb table behind a logical table. Keys and values are raw bytes.
fn definition(table: Table) -> TableDefinition<'static, &'static [u8], &'static [u8]> {
    TableDefinition::new(table.name())
}

/// Converts a redb error, keeping it as the source.
fn backend(error: impl Into<redb::Error>, path: &Path) -> StoreError {
    let error: redb::Error = error.into();
    let path = path.display();
    let store_error = match &error {
        redb::Error::DatabaseAlreadyOpen | redb::Error::LockProtocolMismatch => {
            StoreError::unavailable(format!(
                "the store file `{path}` is already open in another process or by another \
                 LocalStore; only one process may use it at a time"
            ))
        }
        redb::Error::Corrupted(_) | redb::Error::UpgradeRequired(_) => StoreError::corrupt(
            format!("the store file `{path}` is damaged or not a store file: {error}"),
        ),
        _ => StoreError::unavailable(format!("the store file `{path}` failed: {error}")),
    };
    store_error.with_source(error)
}

struct RedbTxn<'a> {
    txn: &'a WriteTransaction,
    /// Whether anything was written, so read-only operations skip the commit.
    dirty: bool,
}

impl<'a> RedbTxn<'a> {
    fn new(txn: &'a WriteTransaction) -> Self {
        Self { txn, dirty: false }
    }

    fn table(
        &self,
        table: Table,
    ) -> Result<redb::Table<'a, &'static [u8], &'static [u8]>, StoreError> {
        self.txn
            .open_table(definition(table))
            .map_err(|error| inner_error(error.into()))
    }
}

/// Converts a redb error inside a transaction, where the path is not at hand.
fn inner_error(error: redb::Error) -> StoreError {
    match &error {
        redb::Error::Corrupted(_) => {
            StoreError::corrupt(format!("the store file is damaged: {error}"))
        }
        _ => StoreError::unavailable(format!("the store file failed: {error}")),
    }
    .with_source(error)
}

impl Txn for RedbTxn<'_> {
    fn get(&mut self, table: Table, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        let table = self.table(table)?;
        let value = table.get(key).map_err(|error| inner_error(error.into()))?;
        Ok(value.map(|guard| guard.value().to_vec()))
    }

    fn put(&mut self, table: Table, key: &[u8], value: &[u8]) -> Result<(), StoreError> {
        self.dirty = true;
        let mut table = self.table(table)?;
        table
            .insert(key, value)
            .map_err(|error| inner_error(error.into()))?;
        Ok(())
    }

    fn remove(&mut self, table: Table, key: &[u8]) -> Result<(), StoreError> {
        self.dirty = true;
        let mut table = self.table(table)?;
        table
            .remove(key)
            .map_err(|error| inner_error(error.into()))?;
        Ok(())
    }

    fn scan(
        &mut self,
        table: Table,
        start: &[u8],
        end: Option<&[u8]>,
        limit: usize,
    ) -> Result<Entries, StoreError> {
        let table = self.table(table)?;
        let end = end.map_or(Bound::Unbounded, Bound::Excluded);
        let range = table
            .range((Bound::Included(start), end))
            .map_err(|error| inner_error(error.into()))?;
        let mut entries = Vec::new();
        for entry in range.take(limit) {
            let (key, value) = entry.map_err(|error| inner_error(error.into()))?;
            entries.push((key.value().to_vec(), value.value().to_vec()));
        }
        Ok(entries)
    }
}

// ---------------------------------------------------------------------------
// A one-shot channel from the blocking pool back to the awaiting task.

struct Slot<T> {
    value: Option<Result<T, StoreError>>,
    closed: bool,
    waker: Option<Waker>,
}

struct Sender<T>(Arc<Mutex<Slot<T>>>);
struct Receiver<T>(Arc<Mutex<Slot<T>>>);

fn oneshot<T>() -> (Sender<T>, Receiver<T>) {
    let slot = Arc::new(Mutex::new(Slot {
        value: None,
        closed: false,
        waker: None,
    }));
    (Sender(Arc::clone(&slot)), Receiver(slot))
}

impl<T> Sender<T> {
    fn send(self, value: Result<T, StoreError>) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).value = Some(value);
        // Dropping `self` closes the slot and wakes the receiver.
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        slot.closed = true;
        if let Some(waker) = slot.waker.take() {
            waker.wake();
        }
    }
}

impl<T> Future for Receiver<T> {
    type Output = Result<T, StoreError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(value) = slot.value.take() {
            return Poll::Ready(value);
        }
        if slot.closed {
            // The work was dropped without sending: it panicked, or the
            // runtime shut down before running it.
            return Poll::Ready(Err(StoreError::unavailable(
                "the storage operation stopped before it finished (it panicked or the \
                 runtime shut down)",
            )));
        }
        slot.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

// ---------------------------------------------------------------------------
// Capability impls: copy borrowed arguments, then run on the blocking pool.

impl Kv for LocalStore {
    fn now(&self) -> BoxFuture<'_, Result<Wall, StoreError>> {
        Box::pin(std::future::ready(Ok(self.0.clock.wall())))
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<KvEntry>, StoreError>> {
        let key = key.to_owned();
        self.run(move |txn, now| engine::kv_get(txn, &key, now))
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        value: Vec<u8>,
        ttl: Option<Duration>,
        expect: Expect,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        let key = key.to_owned();
        self.run(move |txn, now| engine::kv_put(txn, &key, &value, ttl, expect, now))
    }

    fn delete<'a>(
        &'a self,
        key: &'a str,
        expect: Expect,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        let key = key.to_owned();
        self.run(move |txn, now| engine::kv_delete(txn, &key, expect, now))
    }

    fn purge_expired(&self) -> BoxFuture<'_, Result<u64, StoreError>> {
        self.run(engine::kv_purge_expired)
    }
}

impl LeaseStore for LocalStore {
    fn acquire<'a>(
        &'a self,
        key: &'a str,
        owner: &'a str,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
        let (key, owner) = (key.to_owned(), owner.to_owned());
        self.run(move |txn, now| engine::lease::acquire(txn, &key, &owner, ttl, now))
    }

    fn renew<'a>(
        &'a self,
        lease: &'a Lease,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Lease, StoreError>> {
        let lease = lease.clone();
        self.run(move |txn, now| engine::lease::renew(txn, &lease, ttl, now))
    }

    fn release<'a>(&'a self, lease: &'a Lease) -> BoxFuture<'a, Result<(), StoreError>> {
        let lease = lease.clone();
        self.run(move |txn, now| engine::lease::release(txn, &lease, now))
    }

    fn current<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
        let key = key.to_owned();
        self.run(move |txn, now| engine::lease::current(txn, &key, now))
    }
}

impl QueueStore for LocalStore {
    fn enqueue<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, Result<Enqueued, StoreError>> {
        let owned = queue.to_owned();
        let run = self.run(move |txn, now| engine::queue::enqueue(txn, &owned, job, now));
        Box::pin(async move {
            let enqueued = run.await?;
            if let Enqueued::Created(_) = enqueued {
                self.0.signals.notify(queue);
            }
            Ok(enqueued)
        })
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
        let (name, worker) = (queue.to_owned(), worker.to_owned());
        let claimed = self
            .run(move |txn, now| engine::queue::claim(txn, &name, &worker, max, visibility, now));
        Box::pin(async move { Ok(claimed.await?.into_jobs(queue)) })
    }

    fn heartbeat<'a>(
        &'a self,
        job: &'a ClaimedJob,
        visibility: Duration,
    ) -> BoxFuture<'a, Result<Wall, StoreError>> {
        let job = job.clone();
        self.run(move |txn, now| engine::queue::heartbeat(txn, &job, visibility, now))
    }

    fn checkpoint<'a>(
        &'a self,
        job: &'a ClaimedJob,
        data: Vec<u8>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        let job = job.clone();
        self.run(move |txn, _| engine::queue::checkpoint(txn, &job, data))
    }

    fn complete<'a>(&'a self, job: &'a ClaimedJob) -> BoxFuture<'a, Result<(), StoreError>> {
        let job = job.clone();
        self.run(move |txn, _| engine::queue::complete(txn, &job))
    }

    fn release<'a>(
        &'a self,
        job: &'a ClaimedJob,
        retry: Retry,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        let job = job.clone();
        self.run(move |txn, _| engine::queue::release(txn, &job, retry))
    }

    fn remove<'a>(&'a self, queue: &'a str, id: JobId) -> BoxFuture<'a, Result<bool, StoreError>> {
        let queue = queue.to_owned();
        self.run(move |txn, _| engine::queue::remove(txn, &queue, id))
    }

    fn list<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<JobInfo>, StoreError>> {
        let queue = queue.to_owned();
        self.run(move |txn, _| engine::queue::list(txn, &queue, None, limit))
    }

    fn next_due<'a>(&'a self, queue: &'a str) -> BoxFuture<'a, Result<Option<Wall>, StoreError>> {
        let queue = queue.to_owned();
        self.run(move |txn, _| engine::queue::next_due(txn, &queue))
    }

    fn fail<'a>(
        &'a self,
        job: &'a ClaimedJob,
        retry: Retry,
        error: &'a str,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        let (job, error) = (job.clone(), error.to_owned());
        self.run(move |txn, now| engine::queue::fail(txn, &job, retry, &error, now))
    }

    fn bury<'a>(
        &'a self,
        job: &'a ClaimedJob,
        reason: &'a str,
        error: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        let (job, reason, error) = (job.clone(), reason.to_owned(), error.map(str::to_owned));
        self.run(move |txn, now| engine::queue::bury(txn, &job, &reason, error.as_deref(), now))
    }

    fn dead<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DeadJob>, StoreError>> {
        let queue = queue.to_owned();
        self.run(move |txn, _| engine::queue::dead(txn, &queue, None, limit))
    }

    fn list_after<'a>(
        &'a self,
        queue: &'a str,
        after: Option<JobId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<JobInfo>, StoreError>> {
        let queue = queue.to_owned();
        self.run(move |txn, _| engine::queue::list(txn, &queue, after, limit))
    }

    fn dead_after<'a>(
        &'a self,
        queue: &'a str,
        after: Option<JobId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DeadJob>, StoreError>> {
        let queue = queue.to_owned();
        self.run(move |txn, _| engine::queue::dead(txn, &queue, after, limit))
    }

    fn stats<'a>(
        &'a self,
        queue: &'a str,
        now: Wall,
    ) -> BoxFuture<'a, Result<QueueStats, StoreError>> {
        let queue = queue.to_owned();
        self.run(move |txn, _| engine::queue::stats(txn, &queue, now))
    }

    fn retry_dead<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
        at: Wall,
    ) -> BoxFuture<'a, Result<Option<Enqueued>, StoreError>> {
        let owned = queue.to_owned();
        let run = self.run(move |txn, _| engine::queue::retry_dead(txn, &owned, id, at));
        Box::pin(async move {
            let retried = run.await?;
            if let Some(Enqueued::Created(_)) = retried {
                self.0.signals.notify(queue);
            }
            Ok(retried)
        })
    }

    fn forget_dead_checkpoint<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        let queue = queue.to_owned();
        self.run(move |txn, _| engine::queue::forget_dead_checkpoint(txn, &queue, id))
    }

    fn delete_dead<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        let queue = queue.to_owned();
        self.run(move |txn, _| engine::queue::delete_dead(txn, &queue, id))
    }

    fn purge_dead<'a>(
        &'a self,
        queue: &'a str,
        before: Wall,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        let queue = queue.to_owned();
        self.run(move |txn, _| engine::queue::purge_dead(txn, &queue, before))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    use rda_base::time::Wall;
    use rda_rt::test::TestClock;
    use rda_rt::tokio::{TaskTracker, TokioRuntime};

    use super::LocalStore;
    use crate::engine::queue;

    #[tokio::test(start_paused = true)]
    async fn corrupt_job_records_are_quarantined() {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rda-store-local-unit-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
        let store = LocalStore::open(dir.join("store.redb"), Arc::new(clock), runtime).unwrap();
        crate::conformance::corrupt_records(&store, |name, id| {
            let store = store.clone();
            async move {
                store
                    .run(move |txn, _| queue::corrupt(txn, name, id))
                    .await
                    .unwrap();
            }
        })
        .await;
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fresh directory for one test's store file.
    fn scratch() -> std::path::PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rda-store-local-migrate-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Opens `path`, writes a key-value entry, leaves the file as format
    /// `version` with one job (and one dead job from version 2), reopens
    /// it, and checks that everything is still there and works.
    async fn migrates_from(version: u64) {
        use crate::kv::{Expect, Kv};
        use crate::queue::{JobPriority, QueueStore};

        let dir = scratch();
        let path = dir.join("store.redb");
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
        let open = || LocalStore::open(&path, Arc::new(clock.clone()), runtime.clone());
        let store = open().unwrap();
        store
            .put("settings", b"de".to_vec(), None, Expect::Any)
            .await
            .unwrap();
        let run_at = Wall::from_unix_millis(1_600_000_000_000);
        store
            .run(move |txn, _| {
                crate::engine::migrate::write_old_format(txn, version, "mail", 7, run_at, b"hi")
            })
            .await
            .unwrap();
        drop(store);

        let store = open().unwrap();
        let entry = store.get("settings").await.unwrap().unwrap();
        assert_eq!(entry.value, b"de");
        let claimed = store
            .claim("mail", "w", 10, std::time::Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(claimed.len(), 1, "the due index was rebuilt");
        assert_eq!(claimed[0].id.0, 7);
        assert_eq!(claimed[0].payload, b"hi");
        assert_eq!(claimed[0].priority, JobPriority::Normal);
        assert_eq!(claimed[0].trace, None, "old records carry no trace context");
        let dead = store.dead("mail", 10).await.unwrap();
        if version >= 2 {
            assert_eq!(dead.len(), 1);
            assert_eq!((dead[0].id.0, dead[0].reason.as_ref()), (8, "gave up"));
            assert_eq!(dead[0].payload, b"hi");
        } else {
            assert!(dead.is_empty());
        }
        // New IDs continue after the migrated ones.
        let enqueued = store
            .enqueue("mail", crate::queue::NewJob::new(b"next".to_vec()))
            .await
            .unwrap();
        assert!(enqueued.id().0 > 8);
        drop(store);
        // Opening again finds the current format and changes nothing.
        let store = open().unwrap();
        assert_eq!(store.list("mail", 10).await.unwrap().len(), 2);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(start_paused = true)]
    async fn a_format_1_file_is_migrated_and_keeps_its_data() {
        migrates_from(1).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_format_2_file_is_migrated_and_keeps_its_data() {
        migrates_from(2).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_format_3_file_is_migrated_and_keeps_its_data() {
        migrates_from(3).await;
    }

    #[tokio::test(start_paused = true)]
    async fn trace_contexts_survive_a_reopen_and_the_dead_set() {
        use crate::queue::{NewJob, QueueStore};
        use rda_base::trace::TraceContext;

        let dir = scratch();
        let path = dir.join("store.redb");
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
        let open = || LocalStore::open(&path, Arc::new(clock.clone()), runtime.clone());
        let trace = TraceContext::from_traceparent(
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        );
        let store = open().unwrap();
        let job = NewJob::new(b"hi".to_vec()).trace(trace);
        let id = store.enqueue("mail", job).await.unwrap().id();
        drop(store);

        let store = open().unwrap();
        let visibility = std::time::Duration::from_secs(60);
        let claimed = store.claim("mail", "w", 1, visibility).await.unwrap();
        assert_eq!(claimed[0].trace, trace);
        store.bury(&claimed[0], "gave up", None).await.unwrap();
        let now = Wall::from_unix_millis(1_700_000_000_000);
        store.retry_dead("mail", id, now).await.unwrap();
        let claimed = store.claim("mail", "w", 1, visibility).await.unwrap();
        assert_eq!(claimed[0].trace, trace, "a retried dead job keeps it");
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(start_paused = true)]
    async fn a_file_from_a_newer_version_is_refused_with_both_versions() {
        let dir = scratch();
        let path = dir.join("store.redb");
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
        let open = || LocalStore::open(&path, Arc::new(clock.clone()), runtime.clone());
        let store = open().unwrap();
        let newer = crate::engine::FORMAT_VERSION + 1;
        store
            .run(move |txn, _| crate::engine::migrate::mark_format(txn, newer))
            .await
            .unwrap();
        drop(store);

        let error = open().unwrap_err();
        assert_eq!(error.kind(), crate::StoreErrorKind::Corrupt);
        let message = error.to_string();
        assert!(message.contains("newer version of RDA"), "{message}");
        assert!(
            message.contains(&format!("format version {newer}")),
            "{message}"
        );
        assert!(
            message.contains(&format!("up to {}", crate::engine::FORMAT_VERSION)),
            "{message}"
        );
        assert!(message.contains("store.redb"), "{message}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
