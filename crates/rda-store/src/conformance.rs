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
//!
//! [`FlakyLeases`] is for the other side, code that uses a store: leases
//! that fail, answer late or never answer when a test wants them to.

mod flaky;

pub use flaky::{FlakyLeases, LeaseAnswer, LeaseCall};

use std::future::{Future, poll_fn};
use std::task::Poll;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Wall, secs};

use crate::blob::{BlobInfo, BlobReader, BlobStore, MAX_NAME_LEN, MAX_READ_LEN, MAX_SEGMENT_LEN};
use crate::kv::{Expect, Kv};
use crate::lease::LeaseStore;
use crate::queue::{
    ClaimedJob, Enqueued, JobId, JobPriority, JobState, MAX_ERROR_LEN, MAX_ERRORS, NewJob,
    QueueStats, QueueStore, Retry,
};
use crate::{StoreError, StoreErrorKind};

/// Runs [`kv`], [`lease`], [`queue`], [`claims`], [`priorities`],
/// [`dead_jobs`], [`inspection`], [`unique_keys`], [`extreme_times`],
/// [`trace_contexts`] and [`signals`] against one store. It needs a backend
/// with a dead set; one without runs the other suites one by one. Blob
/// storage is a backend of its own: test it with [`blobs`].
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
    claims(store, &advance).await;
    priorities(store, &advance).await;
    dead_jobs(store, &advance).await;
    inspection(store, &advance).await;
    unique_keys(store).await;
    extreme_times(store).await;
    trace_contexts(store).await;
    signals(store).await;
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

/// Tests the [`Kv`] contract: versions, compare-and-set (also by several
/// writers at once), deletion, expiry and purging.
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

    // The longest TTL works like any other.
    let written = store.put(key, b"w".to_vec(), Some(Duration::MAX), Expect::Any);
    ok(written.await, "put with the longest ttl");
    advance(secs(60)).await;
    let entry = ok(store.get(key).await, "get").expect("the longest ttl must not expire yet");
    assert!(entry.expires_at.is_some());

    // An expired entry is absent to writes and deletes too, whether or not
    // the backend still has it.
    let key = "conformance:kv-expired";
    let kept = "conformance:kv-kept";
    let written = ok(
        store.put(key, vec![], Some(secs(5)), Expect::Any).await,
        "put of an empty value",
    );
    assert_eq!(
        ok(store.get(key).await, "get").map(|entry| entry.value),
        Some(vec![]),
        "an empty value is not an absent key"
    );
    ok(
        store
            .put(kept, b"k".to_vec(), Some(secs(60)), Expect::Any)
            .await,
        "put with ttl",
    );
    advance(secs(6)).await;
    conflict(
        store
            .put(key, b"x".to_vec(), None, Expect::Version(written))
            .await,
        "CAS put on an expired key",
    );
    conflict(
        store.delete(key, Expect::Version(written)).await,
        "delete of an expired key by its version",
    );
    assert!(
        !ok(store.delete(key, Expect::Absent).await, "delete(Absent)"),
        "deleting an expired key removes no live entry"
    );
    ok(
        store
            .put(key, b"x".to_vec(), Some(secs(5)), Expect::Absent)
            .await,
        "put(Absent) on an expired key",
    );
    advance(secs(6)).await;
    assert!(
        !ok(store.delete(key, Expect::Any).await, "delete"),
        "deleting an expired key removes no live entry"
    );
    ok(store.purge_expired().await, "purge_expired");
    assert!(
        ok(store.get(kept).await, "get").is_some(),
        "a purge keeps entries that have not expired"
    );

    // Racing writes that expect the same: exactly one wins.
    let key = "conformance:kv-race";
    let first = one_writer_wins(store, key, Expect::Absent).await;
    let second = one_writer_wins(store, key, Expect::Version(first)).await;
    assert!(second > first, "versions must increase");
}

/// Writes `key` several times at once, each expecting `expect`; the version
/// of the one write that got through.
async fn one_writer_wins<S: Kv + ?Sized>(store: &S, key: &str, expect: Expect) -> u64 {
    let puts = (0..8u8).map(|n| store.put(key, vec![n], None, expect));
    let mut won = Vec::new();
    for (n, result) in (0..8u8).zip(join_all(puts.collect()).await) {
        match result {
            Ok(version) => won.push((n, version)),
            Err(error) => assert_eq!(
                error.kind(),
                StoreErrorKind::Conflict,
                "a write that lost a race must fail with a conflict: {error}"
            ),
        }
    }
    assert_eq!(won.len(), 1, "exactly one racing write must win: {won:?}");
    let (value, version) = won[0];
    let entry = ok(store.get(key).await, "get").expect("a written key must be present");
    assert_eq!((entry.value, entry.version), (vec![value], version));
    version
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

    // A key taken again by the owner that had it before is a new lease.
    let d = ok(store.acquire(key, "a", ttl).await, "acquire").expect("a released key is acquired");
    assert!(d.fence > c.fence, "a released lease must not come back");
    advance(secs(16)).await;
    ok(store.release(&d).await, "releasing an expired lease");
    let e = ok(store.acquire(key, "a", ttl).await, "acquire").expect("an expired key is acquired");
    assert!(e.fence > d.fence, "an expired lease must not come back");
    conflict(store.renew(&d, ttl).await, "renewing an earlier lease");
    ok(store.release(&d).await, "releasing an earlier lease");
    assert_eq!(
        ok(store.current(key).await, "current"),
        Some(e.clone()),
        "an earlier lease of the same owner must not free the key"
    );
    ok(store.release(&e).await, "release");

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

    // The longest TTL works like any other.
    let key = "conformance:lease-forever";
    let lease =
        ok(store.acquire(key, "a", Duration::MAX).await, "acquire").expect("a free lease is taken");
    let lease = ok(store.renew(&lease, Duration::MAX).await, "renew");
    advance(secs(60)).await;
    let other = store.acquire(key, "b", secs(1));
    assert!(ok(other.await, "acquire").is_none(), "still held");
    ok(store.release(&lease).await, "release");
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
    let elsewhere = "conformance:queue:elsewhere";
    let other = ok(
        store.enqueue(elsewhere, NewJob::new(vec![9])).await,
        "enqueue",
    )
    .id();
    assert!(
        other > ids[2],
        "job IDs are unique in the store, across queues"
    );
    assert!(ok(store.remove(elsewhere, other).await, "remove"));
    let now = due_now(store, q).await;
    let delayed_at = now.saturating_add(secs(60));
    let delayed = ok(
        store
            .enqueue(q, NewJob::new(b"later".to_vec()).run_at(delayed_at))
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
    assert!(
        first.iter().all(|j| j.due_at == now),
        "a job is due from its run time"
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
    let listed = ok(store.list(q, 10).await, "list");
    assert_eq!(
        listed[0].checkpoint.as_deref(),
        Some(&b"half"[..]),
        "listed with its checkpoint"
    );
    assert_eq!(listed[1].checkpoint, None);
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
    assert_eq!(
        recovered[0].due_at, third[0].locked_until,
        "a recovered job is due from its claim's lapse"
    );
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
    assert_eq!(late[0].due_at, now.saturating_add(secs(30)));
    assert_eq!(late[1].due_at, delayed_at, "the delayed job");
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

/// Tests what a claim of [`QueueStore`] is worth: callers that claim at
/// once never get the same job, a claim that lapsed still belongs to its
/// worker until the job is claimed again, and one whose job was removed is
/// lost for every operation. Also that an empty payload and an empty
/// checkpoint come back as they are. Needs no dead set.
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn claims<S, A, F>(store: &S, advance: A)
where
    S: QueueStore + ?Sized,
    A: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    let q = "conformance:claims";
    let add = async |payload: Vec<u8>| {
        let added = store.enqueue(q, NewJob::new(payload)).await;
        ok(added, "enqueue").id()
    };
    let claim = async || ok(store.claim(q, "w", 20, secs(10)).await, "claim");

    // A caller may get fewer jobs than there are while others claim, so
    // what is left is claimed afterwards.
    let mut ids = Vec::new();
    for n in 0..16u8 {
        ids.push(add(vec![n]).await);
    }
    let racing = (0..8).map(|_| store.claim(q, "w", 3, secs(10)));
    let mut taken = Vec::new();
    for jobs in join_all(racing.collect()).await {
        taken.extend(ok(jobs, "claim at once"));
    }
    taken.extend(claim().await);
    let mut seen: Vec<_> = taken.iter().map(|job| job.id).collect();
    seen.sort_unstable();
    assert_eq!(seen, ids, "each job must be claimed once");
    for job in &taken {
        ok(store.complete(job).await, "complete");
    }

    // Lapsed, but nobody claimed the jobs since.
    let mut ids = Vec::new();
    for _ in 0..6 {
        ids.push(add(vec![]).await);
    }
    let jobs = claim().await;
    assert_eq!(jobs.iter().map(|job| job.id).collect::<Vec<_>>(), ids);
    advance(secs(11)).await;
    let now = due_now(store, q).await;
    let later = now.saturating_add(secs(20));
    let until = ok(
        store.heartbeat(&jobs[0], secs(60)).await,
        "heartbeat on a lapsed claim",
    );
    assert_eq!(until, now.saturating_add(secs(60)));
    ok(
        store.checkpoint(&jobs[1], vec![]).await,
        "checkpoint on a lapsed claim",
    );
    ok(store.complete(&jobs[2]).await, "complete on a lapsed claim");
    ok(
        store.release(&jobs[3], Retry::at(later)).await,
        "release on a lapsed claim",
    );
    ok(
        store
            .fail(&jobs[4], Retry::at(later).refund(), "failed")
            .await,
        "fail on a lapsed claim",
    );
    ok(
        store.bury(&jobs[5], "gave_up", None).await,
        "bury on a lapsed claim",
    );
    let again = claim().await;
    assert_eq!(
        again
            .iter()
            .map(|job| (job.id, job.attempt))
            .collect::<Vec<_>>(),
        [(ids[1], 2)],
        "only the job left alone is due again"
    );
    assert!(again[0].payload.is_empty());
    assert_eq!(
        again[0].checkpoint.as_deref(),
        Some(&b""[..]),
        "an empty checkpoint is not a missing one"
    );
    ok(store.complete(&again[0]).await, "complete");

    // Cancelled while a worker has it.
    let job = &jobs[0];
    assert!(ok(store.remove(q, job.id).await, "remove"));
    conflict(
        store.heartbeat(job, secs(10)).await,
        "heartbeat of a removed job",
    );
    conflict(
        store.checkpoint(job, vec![]).await,
        "checkpoint of a removed job",
    );
    conflict(
        store.release(job, Retry::at(now)).await,
        "release of a removed job",
    );
    conflict(
        store.fail(job, Retry::at(now), "failed").await,
        "fail of a removed job",
    );
    conflict(
        store.bury(job, "gave_up", None).await,
        "bury of a removed job",
    );
    conflict(store.complete(job).await, "complete of a removed job");

    advance(secs(20)).await;
    let retried = claim().await;
    assert_eq!(
        retried
            .iter()
            .map(|job| (job.id, job.attempt))
            .collect::<Vec<_>>(),
        [(ids[3], 2), (ids[4], 1)],
        "the attempt is taken back only where that was asked for"
    );
    for job in &retried {
        ok(store.complete(job).await, "complete");
    }
    assert_eq!(ok(store.next_due(q).await, "next_due"), None);
}

/// Tests what [`QueueStore`] does with the job that holds a unique key:
/// finding it with [`find_unique`](QueueStore::find_unique), and putting
/// another one in its place with [`replace`](QueueStore::replace), also
/// while it is claimed.
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn unique_keys<S>(store: &S)
where
    S: QueueStore + ?Sized,
{
    let q = "conformance:unique";
    let job = |payload: &[u8]| NewJob::new(payload.to_vec()).unique("k");
    let listed = async || ok(store.list(q, 10).await, "list");
    let due = due_now(store, q).await;
    let later = due.saturating_add(secs(3600));

    assert_eq!(ok(store.find_unique(q, "k").await, "find_unique"), None);
    let first = ok(
        store.replace(q, job(b"first").run_at(later)).await,
        "replace without a job to replace",
    );
    assert!(matches!(first, Enqueued::Created(_)), "nothing to replace");
    let first = first.id();
    ok(store.enqueue(q, NewJob::new(vec![])).await, "enqueue");
    let other = NewJob::new(vec![]).unique("other").run_at(later);
    let other = ok(store.enqueue(q, other).await, "enqueue").id();
    let found = ok(store.find_unique(q, "k").await, "find_unique");
    assert_eq!(found, Some(first));
    let elsewhere = store.find_unique("conformance:unique:2", "k").await;
    assert_eq!(ok(elsewhere, "find_unique"), None, "queues are separate");

    // The new job is another one, with a run time and priority of its own.
    let second = job(b"second").run_at(due).priority(JobPriority::High);
    let second = ok(store.replace(q, second).await, "replace");
    let replaced = |added: Enqueued| match added {
        Enqueued::Replaced { id, old } => (id, old),
        other => panic!("replace gave {other:?} although a job had the key"),
    };
    let (second, old) = replaced(second);
    assert_eq!(old, first, "the job that is gone is named");
    assert_ne!(second, first, "a new job has a new ID");
    let found = ok(store.find_unique(q, "k").await, "find_unique");
    assert_eq!(found, Some(second));
    let jobs = listed().await;
    assert_eq!(jobs.len(), 3, "only the job with the key was replaced");
    assert!(jobs.iter().any(|job| job.id == other));
    assert!(!ok(store.remove(q, first).await, "remove"));

    // A claimed job loses its claim, and the new one starts over.
    let claimed = ok(store.claim(q, "w", 1, secs(60)).await, "claim").remove(0);
    assert_eq!((claimed.id, &claimed.payload[..]), (second, &b"second"[..]));
    ok(store.checkpoint(&claimed, vec![1]).await, "checkpoint");
    let retry = Retry::at(due);
    ok(store.fail(&claimed, retry, "failed").await, "fail");
    let claimed = ok(store.claim(q, "w", 1, secs(60)).await, "claim").remove(0);
    assert_eq!((claimed.id, claimed.attempt), (second, 2));
    let third = job(b"third").run_at(due).priority(JobPriority::High);
    let (third, old) = replaced(ok(store.replace(q, third).await, "replace"));
    assert_eq!(old, second);
    conflict(
        store.heartbeat(&claimed, secs(60)).await,
        "a heartbeat of a replaced job",
    );
    conflict(store.complete(&claimed).await, "completing a replaced job");
    let claimed = ok(store.claim(q, "w", 1, secs(60)).await, "claim").remove(0);
    assert_eq!((claimed.id, claimed.attempt), (third, 1));
    assert_eq!(claimed.payload, b"third");
    assert_eq!(claimed.checkpoint, None, "the checkpoint is gone");
    assert_eq!(claimed.last_error, None, "the errors are gone");
    ok(store.complete(&claimed).await, "complete");
    assert_eq!(ok(store.find_unique(q, "k").await, "find_unique"), None);

    // Without a key there is nothing to replace.
    let count = listed().await.len();
    let added = ok(store.replace(q, NewJob::new(vec![])).await, "replace");
    assert!(matches!(added, Enqueued::Created(_)), "there is no key");

    // Many at once leave one job, and each takes the place of another one.
    let at_once = (0..8).map(|i: u8| store.replace(q, job(&[i]).run_at(later)));
    let added = join_all(at_once.collect()).await.into_iter();
    let added: Vec<_> = added.map(|added| ok(added, "replace at once")).collect();
    let mut gone: Vec<_> = added
        .iter()
        .filter_map(|added| match added {
            Enqueued::Replaced { old, .. } => Some(*old),
            _ => None,
        })
        .collect();
    gone.sort_unstable();
    gone.dedup();
    assert_eq!(gone.len(), 7, "one was the first: {added:?}");
    let held = ok(store.find_unique(q, "k").await, "find_unique").expect("a job is left");
    assert!(!gone.contains(&held) && added.iter().any(|added| added.id() == held));
    let jobs = listed().await;
    assert_eq!(jobs.len(), count + 2);
    for job in jobs {
        ok(store.remove(q, job.id).await, "remove");
    }
}

/// Tests the claim order of [`QueueStore`] across [priorities](JobPriority):
/// higher priorities first, aging by [`JobPriority::AGING`] per level, and
/// [`next_due`](QueueStore::next_due) over all priorities.
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn priorities<S, A, F>(store: &S, advance: A)
where
    S: QueueStore + ?Sized,
    A: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    let q = "conformance:priority";
    let enqueue = async |priority: JobPriority, payload: u8| {
        let job = NewJob::new(vec![payload]).priority(priority);
        ok(store.enqueue(q, job).await, "enqueue").id()
    };
    let claim_all = async || {
        let jobs = ok(store.claim(q, "w", 10, secs(10)).await, "claim");
        for job in &jobs {
            ok(store.complete(job).await, "complete");
        }
        jobs
    };

    // Due at the same time: strictly by priority, then by ID.
    let low = enqueue(JobPriority::Low, 0).await;
    let bulk = enqueue(JobPriority::Bulk, 1).await;
    let normal = enqueue(JobPriority::Normal, 2).await;
    let high = enqueue(JobPriority::High, 3).await;
    let normal2 = enqueue(JobPriority::Normal, 4).await;
    let listed = ok(store.list(q, 10).await, "list");
    assert_eq!(listed[0].priority, JobPriority::Low);
    let first = ok(store.claim(q, "w", 2, secs(10)).await, "claim");
    assert_eq!(
        first.iter().map(|j| (j.id, j.priority)).collect::<Vec<_>>(),
        [(high, JobPriority::High), (normal, JobPriority::Normal)],
        "the highest priorities are claimed first"
    );
    for job in &first {
        ok(store.complete(job).await, "complete");
    }
    let rest: Vec<_> = claim_all().await.iter().map(|j| j.id).collect();
    assert_eq!(rest, [normal2, low, bulk]);

    // Aging: a job overdue long enough goes before a higher priority.
    let old_low = enqueue(JobPriority::Low, 5).await;
    let old_normal = enqueue(JobPriority::Normal, 6).await;
    advance(secs(25 * 60)).await;
    let new_high = enqueue(JobPriority::High, 7).await;
    let new_normal = enqueue(JobPriority::Normal, 8).await;
    let order: Vec<_> = claim_all().await.iter().map(|j| j.id).collect();
    assert_eq!(
        order,
        [old_normal, old_low, new_high, new_normal],
        "a job ranks by its due time plus the aging of its level"
    );

    // `next_due` is the earliest due time over every priority.
    let now = due_now(store, q).await;
    let bulk_job = NewJob::new(vec![]).priority(JobPriority::Bulk);
    let high_job = NewJob::new(vec![]).priority(JobPriority::High);
    ok(
        store
            .enqueue(q, high_job.run_at(now.saturating_add(secs(20))))
            .await,
        "enqueue",
    );
    ok(
        store
            .enqueue(q, bulk_job.run_at(now.saturating_add(secs(10))))
            .await,
        "enqueue",
    );
    assert_eq!(
        ok(store.next_due(q).await, "next_due"),
        Some(now.saturating_add(secs(10)))
    );
    assert!(claim_all().await.is_empty(), "nothing is due yet");
    advance(secs(20)).await;
    let late = claim_all().await;
    assert_eq!(
        late.iter().map(|j| j.priority).collect::<Vec<_>>(),
        [JobPriority::High, JobPriority::Bulk],
        "due 10 s apart, three levels apart: High first"
    );
    assert_eq!(ok(store.next_due(q).await, "next_due"), None);
}

/// Tests the dead set of [`QueueStore`]: [`bury`](QueueStore::bury) keeps
/// a job's payload, checkpoint and newest errors, frees its unique key, and
/// the job can be listed, retried, deleted and purged; a claim carries the
/// newest error ([`ClaimedJob::last_error`]), also after releases.
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn dead_jobs<S, A, F>(store: &S, advance: A)
where
    S: QueueStore + ?Sized,
    A: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    let q = "conformance:dead";
    let claim_one = async || {
        let mut jobs = ok(store.claim(q, "w", 1, secs(10)).await, "claim");
        assert_eq!(jobs.len(), 1, "one job is due");
        jobs.remove(0)
    };
    let id = ok(
        store
            .enqueue(q, NewJob::new(b"data".to_vec()).unique("u"))
            .await,
        "enqueue",
    )
    .id();
    let first = claim_one().await;
    ok(store.checkpoint(&first, b"cp".to_vec()).await, "checkpoint");
    let now = due_now(store, q).await;
    assert_eq!(first.last_error, None, "a new job has no errors");
    ok(store.fail(&first, Retry::at(now), "e1").await, "fail");
    let released = claim_one().await;
    let last = |job: &ClaimedJob| {
        job.last_error
            .as_ref()
            .map(|error| (error.attempt, error.message.to_string()))
    };
    assert_eq!(
        last(&released),
        Some((1, "e1".to_owned())),
        "a claim carries the newest error"
    );
    assert_eq!(
        released.last_error.as_ref().map(|error| error.at),
        Some(now),
        "an error has the store time it was recorded at"
    );
    conflict(
        store.fail(&first, Retry::at(now), "late").await,
        "fail on a lost claim",
    );
    ok(
        store.release(&released, Retry::at(now).refund()).await,
        "release",
    );
    let second = claim_one().await;
    assert_eq!(second.attempt, 2);
    assert_eq!(
        last(&second),
        Some((1, "e1".to_owned())),
        "a release keeps the newest error"
    );
    ok(store.bury(&second, "gave_up", Some("e2")).await, "bury");
    conflict(store.complete(&second).await, "completing a buried job");
    conflict(
        store.bury(&second, "again", None).await,
        "burying a lost claim",
    );

    let dead = ok(store.dead(q, 10).await, "dead");
    assert_eq!(dead.len(), 1, "the buried job is in the dead set");
    let job = &dead[0];
    assert_eq!((job.id, job.attempt), (id, 2));
    assert_eq!(job.payload, b"data");
    assert_eq!(job.checkpoint.as_deref(), Some(&b"cp"[..]));
    assert_eq!(job.unique_key.as_deref(), Some("u"));
    assert_eq!(&*job.reason, "gave_up");
    let errors: Vec<_> = job
        .errors
        .iter()
        .map(|e| (e.attempt, &*e.message))
        .collect();
    assert_eq!(errors, [(1, "e1"), (2, "e2")], "errors oldest first");
    assert!(ok(store.list(q, 10).await, "list").is_empty());
    assert_eq!(ok(store.next_due(q).await, "next_due"), None);

    // The unique key was freed; retrying waits while another job holds it.
    let holder = ok(
        store.enqueue(q, NewJob::new(vec![]).unique("u")).await,
        "enqueue",
    );
    assert!(matches!(holder, Enqueued::Created(other) if other != id));
    assert_eq!(
        ok(store.retry_dead(q, id, now).await, "retry_dead"),
        Some(Enqueued::Existing(holder.id())),
        "retrying respects the unique key"
    );
    assert_eq!(ok(store.dead(q, 10).await, "dead").len(), 1);
    assert!(ok(store.remove(q, holder.id()).await, "remove"));
    assert_eq!(
        ok(store.retry_dead(q, id, now).await, "retry_dead"),
        Some(Enqueued::Created(id))
    );
    assert!(ok(store.dead(q, 10).await, "dead").is_empty());
    assert_eq!(
        ok(store.retry_dead(q, id, now).await, "retry_dead"),
        None,
        "the dead set no longer has the job"
    );
    let duplicate = ok(
        store.enqueue(q, NewJob::new(vec![]).unique("u")).await,
        "enqueue",
    );
    assert_eq!(
        duplicate,
        Enqueued::Existing(id),
        "the retried job holds its key"
    );
    let retried = claim_one().await;
    assert_eq!(retried.id, id);
    assert_eq!(
        (retried.attempt, retried.payload.as_slice()),
        (1, &b"data"[..])
    );
    assert_eq!(retried.checkpoint.as_deref(), Some(&b"cp"[..]));
    assert_eq!(
        last(&retried),
        Some((2, "e2".to_owned())),
        "a retried job keeps its errors"
    );

    // Only the newest errors are kept, each cut to the maximum length.
    let mut job = retried;
    let long = "é".repeat(MAX_ERROR_LEN);
    for _ in 0..MAX_ERRORS {
        ok(store.fail(&job, Retry::at(now), &long).await, "fail");
        job = claim_one().await;
    }
    ok(store.bury(&job, "attempts_exhausted", None).await, "bury");
    let dead = ok(store.dead(q, 10).await, "dead");
    let errors = &dead[0].errors;
    assert_eq!(
        errors.len(),
        MAX_ERRORS,
        "at most {MAX_ERRORS} errors are kept"
    );
    assert_eq!(
        errors.iter().map(|e| e.attempt).collect::<Vec<_>>(),
        (1..=10).collect::<Vec<_>>(),
        "the oldest errors (of the earlier life) are dropped"
    );
    assert!(
        errors
            .iter()
            .all(|e| e.message.len() <= MAX_ERROR_LEN && e.message.starts_with('é'))
    );

    // Deleting and purging.
    assert!(ok(store.delete_dead(q, id).await, "delete_dead"));
    assert!(!ok(store.delete_dead(q, id).await, "delete_dead twice"));
    for payload in [1u8, 2] {
        ok(
            store.enqueue(q, NewJob::new(vec![payload])).await,
            "enqueue",
        );
        let job = claim_one().await;
        ok(store.bury(&job, "gave_up", None).await, "bury");
        advance(secs(60)).await;
    }
    let now = due_now(store, q).await;
    let purged = ok(
        store.purge_dead(q, now.saturating_sub(secs(90))).await,
        "purge_dead",
    );
    assert_eq!(
        purged, 1,
        "only the job that died before the cutoff is purged"
    );
    let left = ok(store.dead(q, 10).await, "dead");
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].payload, [2]);
    assert_eq!(
        ok(store.dead("conformance:none", 10).await, "dead").len(),
        0
    );
}

/// Tests the management side of [`QueueStore`] for a backend with a dead
/// set: paging through jobs and dead jobs by ID with
/// [`list_after`](QueueStore::list_after) and
/// [`dead_after`](QueueStore::dead_after), and counting them by state with
/// [`stats`](QueueStore::stats).
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn inspection<S, A, F>(store: &S, advance: A)
where
    S: QueueStore + ?Sized,
    A: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    let q = "conformance:inspect";
    let now = due_now(store, q).await;
    assert_eq!(
        ok(store.stats(q, now).await, "stats"),
        QueueStats::default()
    );
    let mut ids = Vec::new();
    for n in 0..4u8 {
        ids.push(ok(store.enqueue(q, NewJob::new(vec![n])).await, "enqueue").id());
    }
    let later = NewJob::new(b"later".to_vec()).run_at(now.saturating_add(secs(60)));
    ids.push(ok(store.enqueue(q, later).await, "enqueue").id());

    let page = |after, limit| store.list_after(q, after, limit);
    let first = ok(page(None, 2).await, "list_after");
    assert_eq!(first.iter().map(|j| j.id).collect::<Vec<_>>(), ids[..2]);
    assert_eq!(first[0].payload, [0]);
    let second = ok(page(Some(ids[1]), 2).await, "list_after");
    assert_eq!(second.iter().map(|j| j.id).collect::<Vec<_>>(), ids[2..4]);
    let last = ok(page(Some(ids[3]), 2).await, "list_after");
    assert_eq!(
        last.iter().map(|j| j.id).collect::<Vec<_>>(),
        ids[4..],
        "a short page is the last"
    );
    assert!(ok(page(Some(ids[4]), 2).await, "list_after").is_empty());

    // One dead, one failed and waiting for its retry, one running.
    let claimed = ok(store.claim(q, "w", 2, secs(10)).await, "claim");
    ok(store.bury(&claimed[0], "gave_up", None).await, "bury");
    let retry = Retry::at(now.saturating_add(secs(30)));
    ok(store.fail(&claimed[1], retry, "e1").await, "fail");
    let running = ok(store.claim(q, "w", 1, secs(10)).await, "claim");
    assert_eq!(running[0].id, ids[2]);
    let failed = ok(page(Some(ids[0]), 1).await, "list_after");
    assert_eq!(failed[0].id, ids[1]);
    assert_eq!(
        failed[0]
            .errors
            .iter()
            .map(|e| &*e.message)
            .collect::<Vec<_>>(),
        ["e1"],
        "a listed job carries its errors"
    );
    let stats = ok(store.stats(q, now).await, "stats");
    assert_eq!(
        (stats.scheduled, stats.due, stats.running, stats.dead),
        (2, 1, 1, 1)
    );
    assert_eq!(stats.oldest_due, Some(now));

    // A lapsed claim counts as due again, from the time it lapsed.
    advance(secs(11)).await;
    let later_now = now.saturating_add(secs(11));
    let stats = ok(store.stats(q, later_now).await, "stats");
    assert_eq!((stats.due, stats.running), (2, 0));
    assert_eq!(
        stats.oldest_due,
        Some(now),
        "the oldest due job sets the lag"
    );

    for job in ok(store.claim(q, "w", 2, secs(10)).await, "claim") {
        ok(store.bury(&job, "gave_up", None).await, "bury");
    }
    let dead = |after, limit| store.dead_after(q, after, limit);
    let first = ok(dead(None, 2).await, "dead_after");
    assert_eq!(
        first.iter().map(|j| j.id).collect::<Vec<_>>(),
        [ids[0], ids[2]]
    );
    let rest = ok(dead(Some(ids[2]), 2).await, "dead_after");
    assert_eq!(rest.iter().map(|j| j.id).collect::<Vec<_>>(), [ids[3]]);
    assert_eq!(ok(store.stats(q, later_now).await, "stats").dead, 3);
}

/// Tests [`QueueStore`] at the edges of the time range: run times of
/// `i64::MIN` and `i64::MAX` milliseconds and values that a 64-bit float
/// cannot hold exactly come back unchanged, and a claim or heartbeat for
/// [`Duration::MAX`] (or any visibility that runs past the end of time)
/// saturates at `i64::MAX` milliseconds instead of failing or wrapping.
/// A job whose run time is `i64::MAX` waits forever; one at `i64::MIN`
/// is due at once.
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn extreme_times<S>(store: &S)
where
    S: QueueStore + ?Sized,
{
    let q = "conformance:extremes";
    let now = due_now(store, q).await;
    let end = Wall::from_unix_millis(i64::MAX);
    let start = Wall::from_unix_millis(i64::MIN);
    // Above 2^53: the nearest 64-bit floats are 16 apart.
    let odd_millis = 123_456_789_012_345_679;
    let odd = Wall::from_unix_millis(odd_millis);
    let enqueue = |payload: &'static [u8], at: Wall, priority: JobPriority| {
        store.enqueue(
            q,
            NewJob::new(payload.to_vec()).run_at(at).priority(priority),
        )
    };
    let never = ok(enqueue(b"never", end, JobPriority::Bulk).await, "enqueue").id();
    let far = ok(enqueue(b"far", odd, JobPriority::Normal).await, "enqueue").id();
    let past = ok(enqueue(b"past", start, JobPriority::Bulk).await, "enqueue").id();

    let states = |jobs: Vec<crate::queue::JobInfo>| -> Vec<JobState> {
        jobs.into_iter().map(|job| job.state).collect()
    };
    assert_eq!(
        states(ok(store.list(q, 10).await, "list")),
        [
            JobState::Waiting { run_at: end },
            JobState::Waiting { run_at: odd },
            JobState::Waiting { run_at: start },
        ],
        "run times are kept exactly"
    );
    assert_eq!(ok(store.next_due(q).await, "next_due"), Some(start));

    let claimed = ok(store.claim(q, "w", 10, Duration::MAX).await, "claim");
    assert_eq!(
        claimed.iter().map(|job| job.id).collect::<Vec<_>>(),
        [past],
        "only the job at the start of time is due"
    );
    let job = &claimed[0];
    assert_eq!(job.due_at, start);
    assert_eq!(job.locked_until, end, "a claim for Duration::MAX saturates");
    assert_eq!(
        ok(store.list_after(q, Some(far), 1).await, "list_after")[0].state,
        JobState::Claimed {
            worker: "w".into(),
            locked_until: end,
        }
    );
    assert_eq!(ok(store.next_due(q).await, "next_due"), Some(odd));
    assert!(ok(store.claim(q, "w", 10, secs(10)).await, "claim").is_empty());

    let odd_visibility = Duration::from_millis(odd_millis as u64);
    assert_eq!(
        ok(store.heartbeat(job, odd_visibility).await, "heartbeat"),
        now.saturating_add(odd_visibility),
        "a lapse beyond 2^53 ms is exact"
    );
    assert_eq!(
        ok(store.heartbeat(job, Duration::MAX).await, "heartbeat"),
        end,
        "a heartbeat for Duration::MAX saturates"
    );

    ok(store.release(job, Retry::at(start)).await, "release");
    let again = ok(store.claim(q, "w", 10, secs(10)).await, "claim");
    assert_eq!(again.iter().map(|job| job.id).collect::<Vec<_>>(), [past]);
    assert_eq!(again[0].due_at, start);
    assert_eq!(again[0].locked_until, now.saturating_add(secs(10)));
    ok(store.complete(&again[0]).await, "complete");

    let stats = ok(store.stats(q, now).await, "stats");
    assert_eq!((stats.scheduled, stats.due, stats.oldest_due), (2, 0, None));
    let stats = ok(store.stats(q, end).await, "stats");
    assert_eq!(
        (stats.scheduled, stats.due, stats.oldest_due),
        (0, 2, Some(odd)),
        "at the end of time every job is due"
    );
    assert_eq!(
        ok(store.list(q, usize::MAX).await, "list").len(),
        2,
        "the largest page size is accepted"
    );
    assert!(ok(store.claim(q, "w", usize::MAX, secs(10)).await, "claim").is_empty());
    assert!(ok(store.remove(q, never).await, "remove"));
    assert!(ok(store.remove(q, far).await, "remove"));
}

/// Tests how [`QueueStore`] treats a job record it cannot read (a damaged
/// store, or data written by an incompatible version): [`claim`] and
/// [`list`] skip it and keep serving the other jobs, a skipped record does
/// not take a place on a page of [`list_after`], [`stats`] does not count
/// it, before or after a claim has passed it, the record is no longer due
/// once a claim has passed it, its unique key can be used by a new job,
/// and [`remove`] deletes it.
///
/// Not part of [`all`]: the backend has to plant the damage. `corrupt`
/// receives a queue and a job ID and must overwrite the stored record of
/// that job so the backend cannot read it, for example by writing bytes
/// that do not decode or a field that is not a number. A backend whose
/// storage rules out unreadable records (typed columns with constraints)
/// has nothing to plant and does not run this check.
///
/// [`claim`]: QueueStore::claim
/// [`list`]: QueueStore::list
/// [`list_after`]: QueueStore::list_after
/// [`stats`]: QueueStore::stats
/// [`remove`]: QueueStore::remove
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn corrupt_records<S, C, F>(store: &S, corrupt: C)
where
    S: QueueStore + ?Sized,
    C: Fn(&'static str, JobId) -> F,
    F: Future<Output = ()>,
{
    let q = "conformance:corrupt";
    let job = |payload: &[u8]| {
        NewJob::new(payload.to_vec()).unique(payload.to_vec().escape_ascii().to_string())
    };
    let bad = ok(store.enqueue(q, job(b"bad")).await, "enqueue").id();
    let good = ok(store.enqueue(q, job(b"good")).await, "enqueue").id();
    corrupt(q, bad).await;

    let listed: Vec<_> = ok(store.list(q, 10).await, "list")
        .into_iter()
        .map(|info| info.id)
        .collect();
    assert_eq!(listed, [good], "list skips the damaged record");
    let page = ok(store.list_after(q, None, 1).await, "list_after");
    assert_eq!(
        page.iter().map(|info| info.id).collect::<Vec<_>>(),
        [good],
        "a skipped record does not take a place on a page"
    );
    let now = due_now(store, q).await;
    let stats = ok(store.stats(q, now).await, "stats");
    assert_eq!(
        (stats.scheduled, stats.due, stats.running),
        (0, 1, 0),
        "stats skip the damaged record"
    );

    // The damaged job is first in line; `claim` still hands out one job.
    let claimed = ok(store.claim(q, "w", 1, secs(30)).await, "claim");
    assert_eq!(
        claimed.iter().map(|job| job.id).collect::<Vec<_>>(),
        [good],
        "claim skips the damaged record"
    );
    let stats = ok(store.stats(q, now).await, "stats");
    assert_eq!(
        (stats.scheduled, stats.due, stats.running),
        (0, 0, 1),
        "stats skip the damaged record once a claim passed it"
    );
    assert!(
        ok(store.claim(q, "w", 10, secs(30)).await, "claim").is_empty(),
        "the damaged record is no longer due"
    );

    // Its unique key is free again, and `remove` deletes the record.
    let again = ok(store.enqueue(q, job(b"bad")).await, "enqueue");
    assert!(
        matches!(again, Enqueued::Created(id) if id != bad),
        "a damaged job does not hold its unique key"
    );
    assert!(ok(store.remove(q, bad).await, "remove"));
    assert!(!ok(store.remove(q, bad).await, "remove"));
    ok(store.complete(&claimed[0]).await, "complete");
    assert!(ok(store.remove(q, again.id()).await, "remove"));
}

/// Tests [`QueueStore::forget_dead_checkpoint`]: the dead job keeps
/// everything but its checkpoint, and starts without one after
/// [`retry_dead`](QueueStore::retry_dead). Needs a backend with a dead set
/// that implements the method; [`all`] does not include it.
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn dead_checkpoints<S>(store: &S)
where
    S: QueueStore + ?Sized,
{
    let q = "conformance:dead-checkpoints";
    let forget = async |id| {
        ok(
            store.forget_dead_checkpoint(q, id).await,
            "forget_dead_checkpoint",
        )
    };
    let job = NewJob::new(b"data".to_vec()).unique("u");
    let id = ok(store.enqueue(q, job).await, "enqueue").id();
    assert!(!forget(id).await, "a waiting job is not in the dead set");
    let mut claimed = ok(store.claim(q, "w", 1, secs(10)).await, "claim");
    let job = claimed.remove(0);
    ok(store.checkpoint(&job, b"cp".to_vec()).await, "checkpoint");
    ok(store.bury(&job, "gave_up", Some("e1")).await, "bury");
    let before = ok(store.dead(q, 10).await, "dead").remove(0);
    assert_eq!(before.checkpoint.as_deref(), Some(&b"cp"[..]));
    assert!(forget(id).await);
    assert!(forget(id).await, "without a checkpoint nothing changes");
    let after = ok(store.dead(q, 10).await, "dead").remove(0);
    assert_eq!(after.checkpoint, None);
    let rest = |job: &crate::queue::DeadJob| {
        (
            (job.id, job.payload.clone(), job.attempt, job.died_at),
            (job.unique_key.clone(), job.reason.clone()),
            job.errors.clone(),
        )
    };
    assert_eq!(rest(&after), rest(&before), "only the checkpoint is gone");
    let now = due_now(store, q).await;
    ok(store.retry_dead(q, id, now).await, "retry_dead");
    let mut claimed = ok(store.claim(q, "w", 1, secs(10)).await, "claim");
    let job = claimed.remove(0);
    assert_eq!((job.id, job.checkpoint.as_deref()), (id, None));
    ok(store.complete(&job).await, "complete");
}

/// Checks the wake-up signals of [`QueueStore::listen`]: a listener
/// completes after [`enqueue`](QueueStore::enqueue) adds a job, and after
/// [`retry_dead`](QueueStore::retry_dead) puts one back (on a backend with
/// a dead set). Passes at once for a backend without signals (`listen`
/// returns `None`).
///
/// A backend that delivers signals through the network may need a moment;
/// a broken one makes this wait forever, so run it under a timeout.
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn signals<S>(store: &S)
where
    S: QueueStore + ?Sized,
{
    let q = "conformance:signals";
    let Some(mut listener) = store.listen(q) else {
        return;
    };
    assert_eq!(listener.queue(), q);
    let id = ok(store.enqueue(q, NewJob::new(vec![1])).await, "enqueue");
    assert!(matches!(id, Enqueued::Created(_)));
    listener.notified().await;

    let claimed = ok(store.claim(q, "w", 1, secs(10)).await, "claim");
    assert_eq!(claimed.len(), 1, "the job is due");
    ok(store.bury(&claimed[0], "gave_up", None).await, "bury");
    let now = due_now(store, q).await;
    let retried = ok(store.retry_dead(q, id.id(), now).await, "retry_dead");
    if retried.is_some() {
        assert_eq!(retried, Some(Enqueued::Created(id.id())));
        listener.notified().await;
    }
    let claimed = ok(store.claim(q, "w", 1, secs(10)).await, "claim");
    for job in &claimed {
        ok(store.complete(job).await, "complete");
    }
}

/// Tests that [`QueueStore`] keeps a job's [trace context](NewJob::trace):
/// every claim hands back the one it was enqueued with, also after a
/// release and after [`bury`](QueueStore::bury) and
/// [`retry_dead`](QueueStore::retry_dead); a job enqueued without one is
/// claimed without one. Needs a backend with a dead set.
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn trace_contexts<S>(store: &S)
where
    S: QueueStore + ?Sized,
{
    use rda_base::trace::TraceContext;

    let q = "conformance:trace";
    let trace = TraceContext::new(
        0x0af7_6519_16cd_43dd_8448_eb21_1c80_319c,
        0xb7ad_6b71_6920_3331,
        true,
    );
    let claim_one = async || {
        let mut jobs = ok(store.claim(q, "w", 1, secs(10)).await, "claim");
        assert_eq!(jobs.len(), 1, "one job is due");
        jobs.remove(0)
    };
    let id = ok(
        store.enqueue(q, NewJob::new(vec![1]).trace(trace)).await,
        "enqueue",
    )
    .id();
    let first = claim_one().await;
    assert_eq!(
        first.trace, trace,
        "a claim carries the enqueued trace context"
    );
    let now = due_now(store, q).await;
    ok(store.fail(&first, Retry::at(now), "e").await, "fail");
    let second = claim_one().await;
    assert_eq!(
        second.trace, trace,
        "a released job keeps its trace context"
    );
    ok(store.bury(&second, "gave_up", None).await, "bury");
    let retried = ok(store.retry_dead(q, id, now).await, "retry_dead");
    assert_eq!(retried, Some(Enqueued::Created(id)));
    let third = claim_one().await;
    assert_eq!(
        third.trace, trace,
        "a retried dead job keeps its trace context"
    );
    ok(store.complete(&third).await, "complete");

    ok(store.enqueue(q, NewJob::new(vec![2])).await, "enqueue");
    let plain = claim_one().await;
    assert_eq!(
        plain.trace, None,
        "a job enqueued without a trace context has none"
    );
    ok(store.complete(&plain).await, "complete");
}

/// The store time, read through a job's run time (the queue has no `now`).
async fn due_now<S: QueueStore + ?Sized>(store: &S, queue: &str) -> Wall {
    let probe = format!("{queue}:probe");
    let id = ok(store.enqueue(&probe, NewJob::new(vec![])).await, "enqueue").id();
    let now = ok(store.next_due(&probe).await, "next_due").expect("the probe job is queued");
    assert!(ok(store.remove(&probe, id).await, "remove"));
    now
}

/// Tests the [`BlobStore`] contract: atomic publishing, replacing, reading a
/// blob that is replaced or deleted meanwhile, several writers, names,
/// listing in pages, and deletion.
///
/// `advance` moves the store's time ([`BlobStore::now`]) forward, as for the
/// other suites. The blobs are named `conformance/..`; the suite deletes most
/// of them, so give it a fresh store.
///
/// # Panics
///
/// Panics when the store violates the contract or an operation fails.
pub async fn blobs<S, A, F>(store: &S, advance: A)
where
    S: BlobStore + ?Sized,
    A: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    blob_contents(store, &advance).await;
    blob_writers(store).await;
    blob_names(store).await;
    blob_lists(store).await;
}

/// Writes `pieces` as the blob `name`.
async fn write_blob<S: BlobStore + ?Sized>(store: &S, name: &str, pieces: &[&[u8]]) -> BlobInfo {
    let mut writer = ok(store.create(name).await, "create");
    for piece in pieces {
        ok(writer.write(piece.to_vec()).await, "write");
    }
    ok(writer.finish().await, "finish")
}

/// Reads what is left of a blob.
async fn read_rest(reader: &mut Box<dyn BlobReader>) -> Vec<u8> {
    let mut bytes = Vec::new();
    while let Some(piece) = ok(reader.read().await, "read") {
        assert!(!piece.is_empty(), "a piece must not be empty");
        assert!(
            piece.len() <= MAX_READ_LEN,
            "a piece must not be longer than MAX_READ_LEN, got {}",
            piece.len()
        );
        bytes.extend_from_slice(&piece);
    }
    assert_eq!(
        ok(reader.read().await, "read at the end"),
        None,
        "the end must stay the end"
    );
    bytes
}

/// The contents of the blob `name`, `None` when it is absent. Checks that
/// `info` and the reader agree on it.
async fn read_blob<S: BlobStore + ?Sized>(store: &S, name: &str) -> Option<Vec<u8>> {
    let info = ok(store.info(name).await, "info");
    let Some(mut reader) = ok(store.open(name).await, "open") else {
        assert_eq!(info, None, "info finds {name:?} but open does not");
        return None;
    };
    assert_eq!(
        info.as_ref(),
        Some(reader.info()),
        "info and the reader must agree"
    );
    let bytes = read_rest(&mut reader).await;
    assert_eq!(&*reader.info().name, name);
    assert_eq!(reader.info().size, bytes.len() as u64, "size of {name:?}");
    Some(bytes)
}

async fn blob_contents<S, A, F>(store: &S, advance: A)
where
    S: BlobStore + ?Sized,
    A: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    let name = "conformance/contents.bin";
    assert_eq!(read_blob(store, name).await, None, "a new name is absent");
    assert!(
        !ok(store.delete(name).await, "delete"),
        "deleting an absent blob must return false"
    );

    let before = ok(store.now().await, "now");
    let written = write_blob(store, name, &[b"Hello", b"", b", ", b"world"]).await;
    assert_eq!((&*written.name, written.size), (name, 12));
    assert_eq!(
        read_blob(store, name).await.as_deref(),
        Some(&b"Hello, world"[..])
    );
    advance(secs(60)).await;
    let info = ok(store.info(name).await, "info").expect("the blob is there");
    let rounding = secs(2);
    assert!(
        info.written_at >= before.saturating_sub(rounding)
            && info.written_at <= before.saturating_add(secs(30)),
        "written_at must be the store time of the write ({before:?}), got {:?}",
        info.written_at
    );

    // Replacing changes the contents and the time.
    let mut old = ok(store.open(name).await, "open").expect("the blob is there");
    write_blob(store, name, &[b"new"]).await;
    let info = ok(store.info(name).await, "info").expect("the blob is there");
    assert!(
        info.written_at >= before.saturating_add(secs(60)).saturating_sub(rounding),
        "replacing a blob must set its time again"
    );
    assert_eq!(read_blob(store, name).await.as_deref(), Some(&b"new"[..]));
    assert_eq!(
        read_rest(&mut old).await,
        b"Hello, world",
        "a reader must keep reading the blob it was opened on after it is replaced"
    );
    let mut old = ok(store.open(name).await, "open").expect("the blob is there");
    assert!(ok(store.delete(name).await, "delete"));
    assert_eq!(read_blob(store, name).await, None, "a deleted blob is gone");
    assert_eq!(
        read_rest(&mut old).await,
        b"new",
        "a reader must keep reading the blob it was opened on after it is deleted"
    );
    assert!(!ok(store.delete(name).await, "delete again"));

    // Nothing in it, with and without an empty write.
    write_blob(store, name, &[]).await;
    assert_eq!(read_blob(store, name).await.as_deref(), Some(&b""[..]));
    write_blob(store, name, &[b""]).await;
    assert_eq!(read_blob(store, name).await.as_deref(), Some(&b""[..]));

    // Longer than any piece, in writes of very different lengths. The
    // pattern does not repeat at a power of two, so swapped pieces show.
    let large: Vec<u8> = (0..3 * MAX_READ_LEN + 77)
        .map(|index| u8::try_from(index % 251).unwrap_or(0))
        .collect();
    let (first, rest) = large.split_at(10);
    let (second, rest) = rest.split_at(MAX_READ_LEN + 1);
    let mut pieces = vec![first, second];
    pieces.extend(rest.chunks(100_003));
    write_blob(store, name, &pieces).await;
    assert!(
        read_blob(store, name)
            .await
            .is_some_and(|read| read == large),
        "a large blob must come back unchanged"
    );
    assert!(ok(store.delete(name).await, "delete"));
}

async fn blob_writers<S: BlobStore + ?Sized>(store: &S) {
    let name = "conformance/writers.bin";

    // Unfinished blobs are invisible, and leave nothing when dropped.
    let mut writer = ok(store.create(name).await, "create");
    ok(writer.write(vec![1; 2 * MAX_READ_LEN]).await, "write");
    assert_eq!(
        read_blob(store, name).await,
        None,
        "a blob must not be visible before finish"
    );
    assert!(
        ok(store.list("conformance/", None, 10).await, "list").is_empty(),
        "an unfinished blob must not be listed"
    );
    drop(writer);
    assert_eq!(read_blob(store, name).await, None);

    write_blob(store, name, &[b"kept"]).await;
    let mut writer = ok(store.create(name).await, "create");
    ok(writer.write(b"dropped".to_vec()).await, "write");
    assert_eq!(read_blob(store, name).await.as_deref(), Some(&b"kept"[..]));
    drop(writer);
    assert_eq!(
        read_blob(store, name).await.as_deref(),
        Some(&b"kept"[..]),
        "a dropped writer must leave the earlier blob"
    );

    // Two writers of one name: the last to finish wins, unmixed.
    let mut one = ok(store.create(name).await, "create");
    let mut two = ok(store.create(name).await, "create");
    ok(one.write(b"one".to_vec()).await, "write");
    ok(two.write(b"two".to_vec()).await, "write");
    ok(one.write(b" one".to_vec()).await, "write");
    ok(two.finish().await, "finish");
    assert_eq!(read_blob(store, name).await.as_deref(), Some(&b"two"[..]));
    ok(one.finish().await, "finish");
    assert_eq!(
        read_blob(store, name).await.as_deref(),
        Some(&b"one one"[..]),
        "the writer that finishes last must win"
    );

    // Many at the same time, while others delete.
    let writes = (0..16_u8)
        .map(|number| {
            Box::pin(async move {
                let bytes = vec![number; 1000];
                write_blob(store, name, &[&bytes, &bytes]).await;
                if number % 4 == 0 {
                    ok(store.delete(name).await, "delete");
                }
            }) as BoxFuture<'_, ()>
        })
        .collect();
    join_all(writes).await;
    if let Some(bytes) = read_blob(store, name).await {
        assert_eq!(bytes.len(), 2000);
        assert!(
            bytes.iter().all(|byte| *byte == bytes[0]),
            "the blobs of two writers must not be mixed"
        );
    }
    ok(store.delete(name).await, "delete");
}

async fn blob_names<S: BlobStore + ?Sized>(store: &S) {
    // Each is a blob of its own, on every operating system.
    let segment = "s".repeat(MAX_SEGMENT_LEN);
    let mut long = [segment.as_str(); 6].join("/");
    long.truncate(MAX_NAME_LEN - "conformance/names/".len());
    let long = long.trim_end_matches('/').to_owned();
    let names = [
        "a",
        "A",
        "a/b",
        "a/b/c",
        "a.b",
        "a.b/c",
        "a.",
        "a ",
        " a",
        "a%2fb",
        "a:b",
        "C:/x",
        ".hidden",
        "...",
        "con",
        "nul.txt",
        "com1",
        "*?\"<>|",
        "\u{e9}",
        "e\u{301}",
        "\u{1f600}",
        "-rf",
        "~",
        "$HOME",
        "%",
        &long,
    ];
    for name in names {
        let name = format!("conformance/names/{name}");
        write_blob(store, &name, &[name.as_bytes()]).await;
    }
    let mut expected: Vec<String> = names
        .iter()
        .map(|name| format!("conformance/names/{name}"))
        .collect();
    expected.sort_unstable();
    for name in &expected {
        assert_eq!(
            read_blob(store, name).await.as_deref(),
            Some(name.as_bytes()),
            "{name:?} must be a blob of its own"
        );
    }
    let listed = ok(store.list("conformance/names/", None, 1000).await, "list");
    let listed: Vec<&str> = listed.iter().map(|blob| &*blob.name).collect();
    assert_eq!(listed, expected, "names must be listed as written, sorted");
    for name in &expected {
        assert!(ok(store.delete(name).await, "delete"), "{name:?}");
    }

    let too_long = "s/".repeat(MAX_NAME_LEN / 2) + "s";
    let long_segment = "s".repeat(MAX_SEGMENT_LEN + 1);
    for name in [
        "",
        "/",
        "/a",
        "a/",
        "a//b",
        ".",
        "..",
        "../a",
        "a/../b",
        "a/..",
        "a/./b",
        "a\\b",
        "..\\a",
        "a\0",
        "a\nb",
        &too_long,
        &long_segment,
    ] {
        let kinds = [
            ("create", store.create(name).await.map(drop)),
            ("open", store.open(name).await.map(drop)),
            ("info", store.info(name).await.map(drop)),
            ("delete", store.delete(name).await.map(drop)),
        ];
        for (what, result) in kinds {
            match result {
                Err(error) if error.kind() == StoreErrorKind::Invalid => {}
                other => panic!("{what} must refuse the name {name:?} as invalid, got {other:?}"),
            }
        }
    }
}

async fn blob_lists<S: BlobStore + ?Sized>(store: &S) {
    let names = [
        "conformance/list/1/a.txt",
        "conformance/list/1/b",
        "conformance/list/10/a.txt",
        "conformance/list/2",
        // `-` sorts before `/`, and `/` before `0`.
        "conformance/list/2-x/a.txt",
        "conformance/list/2/a.txt",
        "conformance/list/20",
    ];
    for name in names.iter().rev() {
        write_blob(store, name, &[name.as_bytes()]).await;
    }
    let mut sorted = names;
    sorted.sort_unstable();
    assert_eq!(sorted, names, "the suite's own order");

    let list = async |prefix: &str, after: Option<&str>, limit: usize| -> Vec<String> {
        ok(store.list(prefix, after, limit).await, "list")
            .into_iter()
            .map(|blob| {
                assert_eq!(blob.size, blob.name.len() as u64, "size in a list");
                blob.name.into()
            })
            .collect()
    };
    let all = "conformance/list/";
    assert_eq!(
        list(all, None, 100).await,
        names,
        "a list is sorted by name"
    );
    assert_eq!(list("conformance/list/1", None, 100).await, names[..3]);
    assert_eq!(list("conformance/list/1/", None, 100).await, names[..2]);
    assert_eq!(list("conformance/list/2", None, 100).await, names[3..]);
    assert_eq!(
        list("conformance/list/1/a.txt", None, 100).await,
        names[..1]
    );
    assert!(list("conformance/list/3", None, 100).await.is_empty());
    assert!(list("../", None, 100).await.is_empty());
    assert!(list(all, None, 0).await.is_empty());
    for limit in 1..=names.len() + 1 {
        let mut found: Vec<String> = Vec::new();
        loop {
            let page = list(all, found.last().map(String::as_str), limit).await;
            assert!(page.len() <= limit, "a page must keep to its limit");
            let last = page.len() < limit;
            found.extend(page);
            if last {
                break;
            }
        }
        assert_eq!(found, names, "pages of {limit} must add up to the list");
    }
    // `after` need not name a blob, nor have the prefix.
    assert_eq!(
        list(all, Some("conformance/list/1/zzz"), 100).await,
        names[2..]
    );
    assert_eq!(list(all, Some("a"), 100).await, names);
    assert!(list(all, Some("d"), 100).await.is_empty());

    for name in names {
        assert!(ok(store.delete(name).await, "delete"));
    }
    assert!(list(all, None, 100).await.is_empty(), "all were deleted");
}
