//! The redb-backed `LocalStore`: the conformance suite, persistence across
//! reopening, and the single-process lock.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use rda_base::time::{Clock, Wall, secs};
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_store::queue::{NewJob, QueueStore, Retry};
use rda_store::{Expect, Kv, LeaseStore, LocalStore, StoreErrorKind, conformance};

/// A fresh directory under the system temp directory, removed on drop.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let name = format!(
            "rda-store-local-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }

    fn file(&self) -> PathBuf {
        self.0.join("nested").join("store.redb")
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn clock() -> TestClock {
    TestClock::new(Wall::from_unix_millis(1_700_000_000_000))
}

fn open(path: &Path, clock: &TestClock) -> LocalStore {
    let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
    LocalStore::open(path, Arc::new(clock.clone()), runtime).unwrap()
}

#[tokio::test(start_paused = true)]
async fn passes_the_conformance_suite() {
    let dir = TempDir::new();
    let clock = clock();
    let store = open(&dir.file(), &clock);
    conformance::all(&store, |by| {
        let clock = clock.clone();
        async move { clock.advance(by).await }
    })
    .await;
    conformance::dead_checkpoints(&store).await;
}

#[tokio::test(start_paused = true)]
async fn data_survives_reopening() {
    let dir = TempDir::new();
    let clock = clock();
    let store = open(&dir.file(), &clock);
    assert_eq!(store.path(), dir.file());

    let version = store
        .put("kept", b"value".to_vec(), None, Expect::Absent)
        .await
        .unwrap();
    store
        .put("short", vec![1], Some(secs(30)), Expect::Any)
        .await
        .unwrap();
    let lease = store
        .acquire("shard:0", "a", secs(15))
        .await
        .unwrap()
        .unwrap();
    LeaseStore::release(&store, &lease).await.unwrap();
    let job = store
        .enqueue("jobs", NewJob::new(b"work".to_vec()).unique("u"))
        .await
        .unwrap();
    let claimed = store.claim("jobs", "w", 1, secs(60)).await.unwrap();
    store
        .checkpoint(&claimed[0], b"step 2".to_vec())
        .await
        .unwrap();
    QueueStore::release(&store, &claimed[0], Retry::at(clock.wall()))
        .await
        .unwrap();
    drop(store);

    let store = open(&dir.file(), &clock);
    let entry = store.get("kept").await.unwrap().unwrap();
    assert_eq!(
        (entry.value.as_slice(), entry.version),
        (&b"value"[..], version)
    );
    assert!(store.get("short").await.unwrap().is_some());
    // Versions continue from where they stopped.
    let next = store.put("other", vec![], None, Expect::Any).await.unwrap();
    assert!(next > version);
    // Fences never go back, even across restarts.
    let lease2 = store
        .acquire("shard:0", "b", secs(15))
        .await
        .unwrap()
        .unwrap();
    assert!(lease2.fence > lease.fence);
    // The job, its attempt count, checkpoint and unique key are all kept.
    let again = store
        .enqueue("jobs", NewJob::new(vec![]).unique("u"))
        .await
        .unwrap();
    assert_eq!(again.id(), job.id());
    let claimed = store.claim("jobs", "w", 1, secs(60)).await.unwrap();
    assert_eq!(claimed[0].attempt, 2);
    assert_eq!(claimed[0].checkpoint.as_deref(), Some(&b"step 2"[..]));
    assert_eq!(claimed[0].payload, b"work");
    drop(store);

    // Expiry keeps counting while the store is closed.
    clock.advance(secs(31)).await;
    let store = open(&dir.file(), &clock);
    assert_eq!(store.get("short").await.unwrap(), None);
    assert_eq!(store.purge_expired().await.unwrap(), 1);
    assert_eq!(store.purge_expired().await.unwrap(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_file_is_locked_while_open() {
    let dir = TempDir::new();
    let clock = clock();
    let store = open(&dir.file(), &clock);
    let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
    let error = LocalStore::open(dir.file(), Arc::new(clock.clone()), runtime).unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Unavailable);
    assert!(error.to_string().contains("already open"), "{error}");
    drop(store);
    open(&dir.file(), &clock);
}

#[tokio::test(start_paused = true)]
async fn a_file_that_is_not_a_store_is_refused() {
    let dir = TempDir::new();
    std::fs::create_dir_all(dir.file().parent().unwrap()).unwrap();
    std::fs::write(dir.file(), b"definitely not a database file").unwrap();
    let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
    let error = LocalStore::open(dir.file(), Arc::new(clock()), runtime).unwrap_err();
    assert_ne!(error.kind(), StoreErrorKind::Conflict, "{error}");
}

#[tokio::test(start_paused = true)]
async fn a_session_and_its_snapshot_survive_reopening() {
    use rda_store::session::{SessionRecord, SessionStore, SnapshotStore};

    let dir = TempDir::new();
    let clock = clock();
    let store = Arc::new(open(&dir.file(), &clock));
    let sessions = SessionStore::new(store.clone(), store.clone());
    let lease = sessions.acquire(0, "a", secs(15)).await.unwrap().unwrap();
    let snapshot = SnapshotStore::new(store.clone())
        .put(0, b"cache", secs(600))
        .await
        .unwrap();
    let mut record = SessionRecord::new("session", 0, 1);
    record.watermark_seq = 7;
    record.snapshot = Some(snapshot);
    sessions.save(&mut record, &lease, secs(600)).await.unwrap();
    sessions.release(&lease).await.unwrap();
    drop((sessions, store));

    let store = Arc::new(open(&dir.file(), &clock));
    let sessions = SessionStore::new(store.clone(), store.clone());
    let lease = sessions.acquire(0, "b", secs(15)).await.unwrap().unwrap();
    assert!(lease.fence > record.fence, "released: free at once");
    assert_eq!(sessions.load(0).await.unwrap(), Some(record));
    assert_eq!(
        SnapshotStore::new(store)
            .get(0, snapshot)
            .await
            .unwrap()
            .as_deref(),
        Some(&b"cache"[..])
    );
}
