//! The in-memory backend against the conformance suite.

use std::sync::Arc;
use std::time::Duration;

use rda_base::error::RetryClass;
use rda_base::rt::BoxFuture;
use rda_base::time::{Wall, secs};
use rda_rt::test::TestClock;
use rda_store::queue::{ClaimedJob, DeadJob, Enqueued, JobId, JobInfo, NewJob, QueueStore, Retry};
use rda_store::{Expect, Kv, Memory, StoreError, StoreErrorKind, conformance};

fn store() -> (Memory, TestClock) {
    let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
    (Memory::new(Arc::new(clock.clone())), clock)
}

#[tokio::test(start_paused = true)]
async fn passes_the_conformance_suite() {
    let (store, clock) = store();
    conformance::all(&store, |by| {
        let clock = clock.clone();
        async move { clock.advance(by).await }
    })
    .await;
    conformance::dead_checkpoints(&store).await;
}

#[tokio::test(start_paused = true)]
async fn purges_expired_entries() {
    let (store, clock) = store();
    store
        .put("a", vec![1], Some(secs(5)), Expect::Any)
        .await
        .unwrap();
    store.put("b", vec![2], None, Expect::Any).await.unwrap();
    assert_eq!(store.purge_expired().await.unwrap(), 0);
    clock.advance(secs(5)).await;
    assert_eq!(store.purge_expired().await.unwrap(), 1);
    assert!(store.get("b").await.unwrap().is_some());
}

#[tokio::test(start_paused = true)]
async fn clones_share_data() {
    let (store, _clock) = store();
    let other = store.clone();
    store.put("k", vec![7], None, Expect::Absent).await.unwrap();
    assert_eq!(other.get("k").await.unwrap().unwrap().value, [7]);
}

/// The engine reads a queue's jobs in batches; none is skipped or seen
/// twice where one ends.
#[tokio::test(start_paused = true)]
async fn counts_and_lists_a_queue_of_several_batches() {
    let (store, _clock) = store();
    let now = Wall::from_unix_millis(1_700_000_000_000);
    for index in 0..1300_u32 {
        let run_at = now.saturating_add(secs(60 * u64::from(index % 2)));
        let job = NewJob::new(index.to_le_bytes().to_vec()).run_at(run_at);
        store.enqueue("many", job).await.unwrap();
    }
    store.enqueue("other", NewJob::new(vec![])).await.unwrap();
    let stats = store.stats("many", now).await.unwrap();
    assert_eq!((stats.due, stats.scheduled), (650, 650));
    let jobs = store.list_after("many", None, 1200).await.unwrap();
    assert_eq!(jobs.len(), 1200);
    assert!(jobs.windows(2).all(|pair| pair[0].id < pair[1].id));
    let rest = store
        .list_after("many", Some(jobs[1199].id), 1200)
        .await
        .unwrap();
    assert_eq!(rest.len(), 100);
}

/// A backend that implements only what `QueueStore` requires plus the dead
/// set, so the provided paging and counting methods run their default
/// implementations.
struct Minimal(Memory);

impl QueueStore for Minimal {
    fn enqueue<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, Result<Enqueued, StoreError>> {
        self.0.enqueue(queue, job)
    }

    fn claim<'a>(
        &'a self,
        queue: &'a str,
        worker: &'a str,
        max: usize,
        visibility: Duration,
    ) -> BoxFuture<'a, Result<Vec<ClaimedJob>, StoreError>> {
        self.0.claim(queue, worker, max, visibility)
    }

    fn heartbeat<'a>(
        &'a self,
        job: &'a ClaimedJob,
        visibility: Duration,
    ) -> BoxFuture<'a, Result<Wall, StoreError>> {
        self.0.heartbeat(job, visibility)
    }

    fn checkpoint<'a>(
        &'a self,
        job: &'a ClaimedJob,
        data: Vec<u8>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        self.0.checkpoint(job, data)
    }

    fn complete<'a>(&'a self, job: &'a ClaimedJob) -> BoxFuture<'a, Result<(), StoreError>> {
        self.0.complete(job)
    }

    fn release<'a>(
        &'a self,
        job: &'a ClaimedJob,
        retry: Retry,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        self.0.release(job, retry)
    }

    fn remove<'a>(&'a self, queue: &'a str, id: JobId) -> BoxFuture<'a, Result<bool, StoreError>> {
        self.0.remove(queue, id)
    }

    fn list<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<JobInfo>, StoreError>> {
        self.0.list(queue, limit)
    }

    fn next_due<'a>(&'a self, queue: &'a str) -> BoxFuture<'a, Result<Option<Wall>, StoreError>> {
        self.0.next_due(queue)
    }

    fn fail<'a>(
        &'a self,
        job: &'a ClaimedJob,
        retry: Retry,
        error: &'a str,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        self.0.fail(job, retry, error)
    }

    fn bury<'a>(
        &'a self,
        job: &'a ClaimedJob,
        reason: &'a str,
        error: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        self.0.bury(job, reason, error)
    }

    fn dead<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DeadJob>, StoreError>> {
        self.0.dead(queue, limit)
    }
}

#[tokio::test(start_paused = true)]
async fn a_store_without_an_optional_method_says_so() {
    let (store, _clock) = store();
    let store = Minimal(store);
    let missing = store.forget_dead_checkpoint("q", JobId(7)).await;
    assert!(!missing.expect("no such dead job"));
    store
        .enqueue("q", NewJob::new(b"x".to_vec()))
        .await
        .expect("enqueued");
    let claimed = store.claim("q", "w", 1, Duration::from_secs(60)).await;
    let job = claimed.expect("claimed").remove(0);
    store.bury(&job, "no use", None).await.expect("buried");
    let error = store
        .forget_dead_checkpoint("q", job.id)
        .await
        .expect_err("the default cannot do it");
    assert_eq!(error.kind(), StoreErrorKind::Unsupported);
    assert_eq!(error.retry_class(), RetryClass::Never);
}

#[tokio::test(start_paused = true)]
async fn default_paging_and_counting_pass_the_inspection_suite() {
    let (store, clock) = store();
    conformance::inspection(&Minimal(store), |by| {
        let clock = clock.clone();
        async move { clock.advance(by).await }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn the_default_find_unique_and_replace_pass_their_suite() {
    let (store, _clock) = store();
    conformance::unique_keys(&Minimal(store)).await;
}

#[tokio::test(start_paused = true)]
async fn a_backend_without_signals_has_no_listener() {
    let (store, _clock) = store();
    let minimal = Minimal(store.clone());
    assert!(minimal.listen("q").is_none());
    conformance::signals(&minimal).await;
    // Memory signals a job added through another handle.
    let mut listener = store.listen("q").unwrap();
    let other = store.clone();
    other.enqueue("q", NewJob::new(vec![1])).await.unwrap();
    listener.notified().await;
}
