//! The shared conformance suite every store backend must pass.
//!
//! Each function exercises the full contract of one capability trait and
//! panics with a description of the first violation. Run them from your
//! backend's tests, on a clock the test controls:
//!
//! ```
//! use std::sync::Arc;
//!
//! use rda_base::time::Wall;
//! use rda_rt::test::TestClock;
//! use rda_store::{Memory, conformance};
//!
//! # #[tokio::main(flavor = "current_thread", start_paused = true)]
//! # async fn main() {
//! let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
//! let store = Memory::new(Arc::new(clock.clone()));
//! conformance::all(&store, |by| {
//!     let clock = clock.clone();
//!     async move { clock.advance(by).await }
//! })
//! .await;
//! # }
//! ```
//!
//! `advance` must move the backend's store time forward by exactly the given
//! duration. The suite uses keys and queue names starting with
//! `conformance:` and leaves some entries behind, so give it a fresh store.

use std::future::{Future, poll_fn};
use std::task::Poll;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Wall, secs};

use crate::kv::{Expect, Kv};
use crate::lease::LeaseStore;
use crate::queue::{Enqueued, JobState, NewJob, QueueStore, Retry};
use crate::{StoreError, StoreErrorKind};

/// Runs [`kv`], [`lease`] and [`queue`] against one store.
///
/// # Panics
///
/// Panics when the store violates a contract or an operation fails.
pub async fn all<S, A, F>(store: &S, advance: A)
where
    S: Kv + LeaseStore + QueueStore + ?Sized,
    A: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    kv(store, &advance).await;
    lease(store, &advance).await;
    queue(store, &advance).await;
}

fn ok<T>(result: Result<T, StoreError>, what: &str) -> T {
    result.unwrap_or_else(|error| panic!("{what} failed: {error}"))
}

fn conflict<T: std::fmt::Debug>(result: Result<T, StoreError>, what: &str) {
    match result {
        Err(error) if error.kind() == StoreErrorKind::Conflict => {}
        other => panic!("{what} must fail with a conflict, got {other:?}"),
    }
}

/// Polls all futures concurrently and returns their outputs in order.
async fn join_all<T>(futures: Vec<BoxFuture<'_, T>>) -> Vec<T> {
    let mut slots: Vec<(BoxFuture<'_, T>, Option<T>)> =
        futures.into_iter().map(|future| (future, None)).collect();
    poll_fn(|cx| {
        let mut pending = false;
        for (future, output) in &mut slots {
            if output.is_none() {
                match future.as_mut().poll(cx) {
                    Poll::Ready(value) => *output = Some(value),
                    Poll::Pending => pending = true,
                }
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(())
        }
    })
    .await;
    slots.into_iter().filter_map(|(_, output)| output).collect()
}

/// Tests the [`Kv`] contract: versions, compare-and-set, deletion and expiry.
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn kv<S, A, F>(store: &S, advance: A)
where
    S: Kv + ?Sized,
    A: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    let key = "conformance:kv";
    assert_eq!(
        ok(store.get(key).await, "get"),
        None,
        "a new key must be absent"
    );

    let first = ok(
        store.put(key, b"one".to_vec(), None, Expect::Absent).await,
        "put",
    );
    let entry = ok(store.get(key).await, "get").expect("a written key must be present");
    assert_eq!(entry.value, b"one");
    assert_eq!(entry.version, first);
    assert_eq!(entry.expires_at, None);
    conflict(
        store.put(key, b"x".to_vec(), None, Expect::Absent).await,
        "put(Absent) on a present key",
    );

    let second = ok(
        store
            .put(key, b"two".to_vec(), None, Expect::Version(first))
            .await,
        "CAS put",
    );
    assert!(second > first, "versions must increase");
    conflict(
        store
            .put(key, b"x".to_vec(), None, Expect::Version(first))
            .await,
        "CAS put with a stale version",
    );
    let third = ok(
        store.put(key, b"three".to_vec(), None, Expect::Any).await,
        "put(Any)",
    );
    assert_eq!(
        ok(store.get(key).await, "get").map(|e| e.value),
        Some(b"three".to_vec())
    );

    conflict(
        store.delete(key, Expect::Version(second)).await,
        "delete with a stale version",
    );
    conflict(
        store.delete(key, Expect::Absent).await,
        "delete(Absent) on a present key",
    );
    assert!(ok(
        store.delete(key, Expect::Version(third)).await,
        "delete"
    ));
    assert_eq!(
        ok(store.get(key).await, "get"),
        None,
        "a deleted key must be absent"
    );
    assert!(!ok(
        store.delete(key, Expect::Any).await,
        "delete of an absent key"
    ));
    conflict(
        store
            .put(key, b"x".to_vec(), None, Expect::Version(third))
            .await,
        "CAS put on a deleted key",
    );
    let again = ok(
        store
            .put(key, b"again".to_vec(), None, Expect::Absent)
            .await,
        "put after delete",
    );
    assert!(
        again > third,
        "a recreated key must get a new, higher version"
    );

    // Expiry.
    let key = "conformance:kv-ttl";
    let before = ok(store.now().await, "now");
    ok(
        store
            .put(key, b"t".to_vec(), Some(secs(10)), Expect::Absent)
            .await,
        "put with ttl",
    );
    let after = ok(store.now().await, "now");
    let expires = ok(store.get(key).await, "get")
        .and_then(|e| e.expires_at)
        .expect("expiry");
    assert!(
        expires >= before.saturating_add(secs(10)) && expires <= after.saturating_add(secs(10))
    );
    advance(secs(9)).await;
    assert!(
        ok(store.get(key).await, "get").is_some(),
        "an entry must live until its expiry"
    );
    advance(secs(2)).await;
    assert_eq!(
        ok(store.get(key).await, "get"),
        None,
        "an expired entry must read as absent"
    );
    assert!(
        ok(store.now().await, "now") >= after.saturating_add(secs(11)),
        "store time must follow the clock"
    );
    conflict(
        store.delete(key, Expect::Version(0)).await,
        "delete of an expired key by version",
    );
    ok(
        store
            .put(key, b"u".to_vec(), Some(secs(5)), Expect::Absent)
            .await,
        "put(Absent) on an expired key",
    );
    // A write without a TTL removes the old expiry.
    ok(
        store.put(key, b"v".to_vec(), None, Expect::Any).await,
        "put without ttl",
    );
    advance(secs(60)).await;
    let entry = ok(store.get(key).await, "get").expect("an entry without ttl must not expire");
    assert_eq!((entry.value, entry.expires_at), (b"v".to_vec(), None));
}

/// Tests the [`LeaseStore`] contract: exclusive ownership, fence monotonicity,
/// renewal, release, expiry and racing acquires.
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn lease<S, A, F>(store: &S, advance: A)
where
    S: LeaseStore + ?Sized,
    A: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    let key = "conformance:lease";
    let ttl = secs(15);
    assert_eq!(ok(store.current(key).await, "current"), None);

    let a = ok(store.acquire(key, "a", ttl).await, "acquire").expect("a free key must be acquired");
    assert_eq!((&*a.key, &*a.owner), (key, "a"));
    assert_eq!(
        ok(store.acquire(key, "b", ttl).await, "acquire"),
        None,
        "a held key must not be acquired"
    );
    assert_eq!(ok(store.current(key).await, "current"), Some(a.clone()));

    advance(secs(5)).await;
    let again =
        ok(store.acquire(key, "a", ttl).await, "re-acquire").expect("the owner re-acquires");
    assert_eq!(
        again.fence, a.fence,
        "re-acquiring by the same owner keeps the fence"
    );
    assert!(again.expires_at > a.expires_at);
    let renewed = ok(store.renew(&a, ttl).await, "renew");
    assert_eq!(renewed.fence, a.fence);

    ok(store.release(&renewed).await, "release");
    assert_eq!(
        ok(store.current(key).await, "current"),
        None,
        "a released key must be free"
    );
    let b = ok(store.acquire(key, "b", ttl).await, "acquire").expect("a released key is acquired");
    assert!(b.fence > a.fence, "a new owner must get a higher fence");
    conflict(store.renew(&a, ttl).await, "renewing a lost lease");
    ok(store.release(&a).await, "releasing a lost lease");
    assert_eq!(
        ok(store.current(key).await, "current"),
        Some(b.clone()),
        "a stale release must not free the key"
    );

    // Expiry.
    advance(secs(16)).await;
    assert_eq!(
        ok(store.current(key).await, "current"),
        None,
        "an expired lease must be gone"
    );
    conflict(store.renew(&b, ttl).await, "renewing an expired lease");
    let c = ok(store.acquire(key, "a", ttl).await, "acquire").expect("an expired key is acquired");
    assert!(c.fence > b.fence, "the fence must increase after expiry");
    ok(store.release(&c).await, "release");

    // Racing acquires: exactly one owner wins.
    let key = "conformance:lease-race";
    let owners = ["r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7"];
    let results = join_all(
        owners
            .iter()
            .map(|owner| store.acquire(key, owner, ttl))
            .collect(),
    )
    .await;
    let winners: Vec<_> = results
        .into_iter()
        .filter_map(|r| ok(r, "racing acquire"))
        .collect();
    assert_eq!(
        winners.len(),
        1,
        "exactly one racing acquire must win: {winners:?}"
    );
}

/// Tests the [`QueueStore`] contract: ordering, delays, claims and their
/// visibility timeout, heartbeats, checkpoints, completion, release,
/// at-least-once recovery, unique keys, removal and queue isolation.
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn queue<S, A, F>(store: &S, advance: A)
where
    S: QueueStore + ?Sized,
    A: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    let q = "conformance:queue";
    assert!(ok(store.claim(q, "w", 10, secs(10)).await, "claim").is_empty());
    assert_eq!(ok(store.next_due(q).await, "next_due"), None);

    let start = ok(store.next_due("conformance:none").await, "next_due");
    assert_eq!(start, None);
    let mut ids = Vec::new();
    for n in 0..3u8 {
        let id = ok(store.enqueue(q, NewJob::new(vec![n])).await, "enqueue");
        assert!(matches!(id, Enqueued::Created(_)));
        ids.push(id.id());
    }
    assert!(ids.windows(2).all(|w| w[0] < w[1]), "job IDs must increase");
    let now = due_now(store, q).await;
    let delayed = ok(
        store
            .enqueue(
                q,
                NewJob::new(b"later".to_vec()).run_at(now.saturating_add(secs(60))),
            )
            .await,
        "enqueue",
    )
    .id();
    ok(
        store
            .enqueue("conformance:other", NewJob::new(b"other".to_vec()))
            .await,
        "enqueue",
    );

    let first = ok(store.claim(q, "w", 2, secs(10)).await, "claim");
    assert_eq!(
        first.iter().map(|j| j.id).collect::<Vec<_>>(),
        ids[..2],
        "jobs come in due order"
    );
    assert!(
        first
            .iter()
            .all(|j| j.attempt == 1 && j.checkpoint.is_none() && &*j.queue == q)
    );
    assert_eq!(first[0].payload, [0]);
    let third = ok(store.claim(q, "w", 10, secs(10)).await, "claim");
    assert_eq!(
        third.iter().map(|j| j.id).collect::<Vec<_>>(),
        [ids[2]],
        "delayed and other-queue jobs stay"
    );
    assert!(ok(store.claim(q, "w", 0, secs(10)).await, "claim(0)").is_empty());

    ok(store.complete(&first[0]).await, "complete");
    conflict(store.complete(&first[0]).await, "completing twice");
    let listed = ok(store.list(q, 10).await, "list");
    assert_eq!(
        listed.iter().map(|j| j.id).collect::<Vec<_>>(),
        [ids[1], ids[2], delayed]
    );
    assert!(matches!(&listed[0].state, JobState::Claimed { worker, .. } if &**worker == "w"));
    assert!(matches!(listed[2].state, JobState::Waiting { .. }));
    assert_eq!(ok(store.list(q, 1).await, "list").len(), 1);

    // Heartbeat and checkpoint keep job 2; job 3's claim lapses and is recovered.
    let job2 = &first[1];
    let until = ok(store.heartbeat(job2, secs(60)).await, "heartbeat");
    assert!(until > job2.locked_until);
    ok(store.checkpoint(job2, b"half".to_vec()).await, "checkpoint");
    advance(secs(11)).await;
    let recovered = ok(store.claim(q, "v", 10, secs(10)).await, "claim");
    assert_eq!(
        recovered
            .iter()
            .map(|j| (j.id, j.attempt))
            .collect::<Vec<_>>(),
        [(ids[2], 2)],
        "a lapsed claim is recovered"
    );
    assert_ne!(recovered[0].claim, third[0].claim);
    conflict(
        store.heartbeat(&third[0], secs(10)).await,
        "heartbeat on a lost claim",
    );
    conflict(
        store.checkpoint(&third[0], vec![]).await,
        "checkpoint on a lost claim",
    );
    conflict(store.complete(&third[0]).await, "complete on a lost claim");
    conflict(
        store.release(&third[0], Retry::at(now)).await,
        "release on a lost claim",
    );
    ok(store.complete(&recovered[0]).await, "complete");

    // Release with a refund keeps the checkpoint.
    let now = due_now(store, q).await;
    ok(
        store.release(job2, Retry::at(now).refund()).await,
        "release",
    );
    conflict(
        store.heartbeat(job2, secs(10)).await,
        "heartbeat after release",
    );
    let retried = ok(store.claim(q, "w", 10, secs(10)).await, "claim");
    assert_eq!(retried.len(), 1);
    assert_eq!(
        (retried[0].id, retried[0].attempt),
        (ids[1], 1),
        "a refunded attempt is taken back"
    );
    assert_eq!(retried[0].checkpoint.as_deref(), Some(&b"half"[..]));
    ok(
        store
            .release(&retried[0], Retry::at(now.saturating_add(secs(30))))
            .await,
        "release",
    );
    assert!(
        ok(store.claim(q, "w", 10, secs(10)).await, "claim").is_empty(),
        "a released job waits for its retry time"
    );

    // The delayed job and the retried job become due.
    let next = ok(store.next_due(q).await, "next_due").expect("jobs are queued");
    assert_eq!(next, now.saturating_add(secs(30)));
    advance(secs(60)).await;
    let late = ok(store.claim(q, "w", 10, secs(10)).await, "claim");
    assert_eq!(
        late.iter().map(|j| j.id).collect::<Vec<_>>(),
        [ids[1], delayed]
    );
    assert_eq!(late[0].attempt, 2);
    for job in &late {
        ok(store.complete(job).await, "complete");
    }
    assert_eq!(ok(store.next_due(q).await, "next_due"), None);

    // Unique keys and removal.
    let unique = ok(
        store.enqueue(q, NewJob::new(vec![]).unique("k")).await,
        "enqueue",
    );
    assert!(matches!(unique, Enqueued::Created(_)));
    let duplicate = ok(
        store.enqueue(q, NewJob::new(vec![1]).unique("k")).await,
        "enqueue",
    );
    assert_eq!(duplicate, Enqueued::Existing(unique.id()));
    assert!(ok(store.remove(q, unique.id()).await, "remove"));
    assert!(!ok(store.remove(q, unique.id()).await, "remove twice"));
    let fresh = ok(
        store.enqueue(q, NewJob::new(vec![]).unique("k")).await,
        "enqueue",
    );
    assert!(
        matches!(fresh, Enqueued::Created(id) if id != unique.id()),
        "removal frees the unique key"
    );
    let claimed = ok(store.claim(q, "w", 10, secs(10)).await, "claim");
    assert_eq!(
        claimed.iter().map(|j| j.id).collect::<Vec<_>>(),
        [fresh.id()]
    );
    ok(store.complete(&claimed[0]).await, "complete");
    let after = ok(
        store.enqueue(q, NewJob::new(vec![]).unique("k")).await,
        "enqueue",
    );
    assert!(
        matches!(after, Enqueued::Created(_)),
        "completion frees the unique key"
    );
    assert!(ok(store.remove(q, after.id()).await, "remove"));

    let other = ok(
        store.claim("conformance:other", "w", 10, secs(10)).await,
        "claim",
    );
    assert_eq!(other.len(), 1, "queues are separate");
    assert_eq!(other[0].payload, b"other");
}

/// The store time, read through a job's run time (the queue has no `now`).
async fn due_now<S: QueueStore + ?Sized>(store: &S, queue: &str) -> Wall {
    let probe = format!("{queue}:probe");
    let id = ok(store.enqueue(&probe, NewJob::new(vec![])).await, "enqueue").id();
    let now = ok(store.next_due(&probe).await, "next_due").expect("the probe job is queued");
    assert!(ok(store.remove(&probe, id).await, "remove"));
    now
}
