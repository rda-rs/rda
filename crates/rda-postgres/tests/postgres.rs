//! Tests against a real Postgres server. They run only when
//! `RDA_TEST_POSTGRES_URL` is set (for example
//! `postgres://user:password@127.0.0.1:5432/database`) and pass trivially
//! otherwise. Every test works in a schema of its own and drops it at the
//! end.

// The tests compare the server's clock with the local one and need unique
// schema names across runs: they read the system time directly.
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use rda_base::time::{Boot, Clock, ClockEpoch, ClockJumps, Mono, Sleep, Wall, secs};
use rda_postgres::PostgresStore;
use rda_rt::test::TestClock;
use rda_store::queue::{Enqueued, JobId, NewJob, QueueStore};
use rda_store::{Expect, Kv, LeaseStore, StoreErrorKind, conformance};

/// A clock whose wall time stands still unless moved, so store times in
/// the conformance suite are exact while the runtime keeps real time.
struct Frozen {
    inner: TestClock,
    wall: AtomicI64,
}

impl Frozen {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: TestClock::new(Wall::from_unix_millis(0)),
            wall: AtomicI64::new(1_700_000_000_000),
        })
    }

    fn advance(&self, by: Duration) {
        let by = i64::try_from(by.as_millis()).unwrap();
        self.wall.fetch_add(by, Ordering::SeqCst);
    }
}

impl Clock for Frozen {
    fn mono(&self) -> Mono {
        self.inner.mono()
    }
    fn wall(&self) -> Wall {
        Wall::from_unix_millis(self.wall.load(Ordering::SeqCst))
    }
    fn boot(&self) -> Boot {
        self.inner.boot()
    }
    fn sleep_until(&self, deadline: Mono) -> Sleep {
        self.inner.sleep_until(deadline)
    }
    fn epoch(&self) -> ClockEpoch {
        self.inner.epoch()
    }
    fn subscribe_jumps(&self) -> ClockJumps {
        self.inner.subscribe_jumps()
    }
}

fn url() -> Option<String> {
    std::env::var("RDA_TEST_POSTGRES_URL").ok()
}

/// A unique schema name per test and run.
fn schema(test: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("rda_test_{test}_{nanos}")
}

/// A plain connection of the test's own.
async fn client(url: &str) -> tokio_postgres::Client {
    let (client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
}

async fn drop_schema(url: &str, schema: &str) {
    client(url)
        .await
        .batch_execute(&format!("DROP SCHEMA \"{schema}\" CASCADE"))
        .await
        .unwrap();
}

/// A store on a frozen clock in a fresh schema.
async fn frozen_store(url: &str, schema: &str) -> (PostgresStore, Arc<Frozen>) {
    let clock = Frozen::new();
    let store = PostgresStore::builder(url)
        .schema(schema)
        .clock(clock.clone())
        .connect()
        .await
        .unwrap();
    (store, clock)
}

#[tokio::test]
async fn passes_the_conformance_suite() {
    let Some(url) = url() else { return };
    let schema = schema("conformance");
    let (store, clock) = frozen_store(&url, &schema).await;
    conformance::all(&store, |by| {
        clock.advance(by);
        std::future::ready(())
    })
    .await;
    conformance::dead_checkpoints(&store).await;
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn one_of_several_processes_wins_a_lease() {
    let Some(url) = url() else { return };
    let schema = schema("lease_race");
    let mut stores = Vec::new();
    for _ in 0..4 {
        let store = PostgresStore::builder(&url)
            .schema(&schema)
            .connect()
            .await
            .unwrap();
        stores.push(store);
    }
    for round in 0..5 {
        let key = format!("race:{round}");
        let acquires = stores.iter().enumerate().map(|(n, store)| {
            let key = key.clone();
            let store = store.clone();
            tokio::spawn(async move { store.acquire(&key, &format!("p{n}"), secs(30)).await })
        });
        let mut winners = Vec::new();
        for acquire in acquires.collect::<Vec<_>>() {
            if let Some(lease) = acquire.await.unwrap().unwrap() {
                winners.push(lease);
            }
        }
        assert_eq!(winners.len(), 1, "round {round}: {winners:?}");
        assert_eq!(winners[0].fence, 1);
    }
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn uses_the_server_time() {
    let Some(url) = url() else { return };
    let schema = schema("server_time");
    let store = PostgresStore::builder(&url)
        .schema(&schema)
        .connect()
        .await
        .unwrap();
    let now = Kv::now(&store).await.unwrap();
    let local = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis();
    let local = i64::try_from(local).unwrap();
    assert!(
        now.as_unix_millis().abs_diff(local) < 60_000,
        "the server clock is far off: {now:?} vs {local}"
    );
    store
        .put("k", b"v".to_vec(), Some(secs(60)), Expect::Absent)
        .await
        .unwrap();
    let entry = store.get("k").await.unwrap().unwrap();
    assert!(entry.expires_at.unwrap() >= now.saturating_add(secs(60)));
    let lease = LeaseStore::acquire(&store, "l", "a", secs(15))
        .await
        .unwrap()
        .unwrap();
    assert!(lease.expires_at > now);
    LeaseStore::release(&store, &lease).await.unwrap();
    let id = store.enqueue("q", NewJob::new(vec![1])).await.unwrap().id();
    let jobs = store.claim("q", "w", 10, secs(10)).await.unwrap();
    assert_eq!(jobs.iter().map(|j| j.id).collect::<Vec<_>>(), [id]);
    assert!(jobs[0].due_at <= jobs[0].locked_until);
    store.complete(&jobs[0]).await.unwrap();
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn migrations_run_once_and_can_be_required() {
    let Some(url) = url() else { return };
    let schema = schema("migrate");
    // Missing tables are an error when the store may not create them.
    let error = PostgresStore::builder(&url)
        .schema(&schema)
        .without_migration()
        .connect()
        .await
        .unwrap_err();
    assert!(error.to_string().contains("migrations enabled"), "{error}");
    assert_eq!(error.kind(), StoreErrorKind::Invalid);
    // Processes that start together apply the migrations once.
    let connect = || PostgresStore::builder(&url).schema(&schema).connect();
    let (one, two) = tokio::join!(connect(), connect());
    let (one, two) = (one.unwrap(), two.unwrap());
    one.put("k", b"v".to_vec(), None, Expect::Any)
        .await
        .unwrap();
    assert_eq!(two.get("k").await.unwrap().unwrap().value, b"v");
    let checked = PostgresStore::builder(&url)
        .schema(&schema)
        .without_migration()
        .connect()
        .await
        .unwrap();
    assert_eq!(checked.schema(), schema);
    drop_schema(&url, &schema).await;
}

/// The migrations of 0.1.0 and 0.1.1, with the FNV-1a hash of each file. A
/// released migration never changes: a schema that has it does not run it
/// again, so a change belongs in a new one.
const RELEASED: [(u64, &str); 8] = [
    (
        0x64c8_43e7_23f8_981b,
        include_str!("../migrations/0001_kv.sql"),
    ),
    (
        0x4d96_92ba_3f6b_f984,
        include_str!("../migrations/0002_leases.sql"),
    ),
    (
        0x93a5_f98e_cbed_744f,
        include_str!("../migrations/0003_queues.sql"),
    ),
    (
        0x794f_1e76_f460_6202,
        include_str!("../migrations/0004_queue_signals.sql"),
    ),
    (
        0xa32a_aec6_4b82_4190,
        include_str!("../migrations/0005_identify.sql"),
    ),
    (
        0xd3af_9ca5_376c_e295,
        include_str!("../migrations/0006_claim_order_range.sql"),
    ),
    (
        0xe259_7977_38be_0661,
        include_str!("../migrations/0007_ledger.sql"),
    ),
    (
        0x180e_9027_21ab_75e0,
        include_str!("../migrations/0008_job_trace.sql"),
    ),
];

#[test]
fn released_migrations_are_unchanged() {
    for (version, (hash, sql)) in RELEASED.iter().enumerate() {
        let now = sql.bytes().fold(0xcbf2_9ce4_8422_2325, |hash: u64, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
        });
        assert_eq!(now, *hash, "migration {} was changed", version + 1);
    }
}

#[tokio::test]
async fn a_schema_of_the_first_releases_is_brought_up_to_date() {
    let Some(url) = url() else { return };
    let schema = schema("released");
    let client = client(&url).await;
    let quoted = format!("\"{schema}\"");
    client
        .batch_execute(&format!(
            "CREATE SCHEMA {quoted};
             CREATE TABLE {quoted}.migrations (
                 version    integer     PRIMARY KEY,
                 applied_at timestamptz NOT NULL DEFAULT now()
             );"
        ))
        .await
        .unwrap();
    for (version, (_, sql)) in (1..).zip(RELEASED) {
        let sql = sql.replace("{s}", &quoted).replace("{n}", &schema);
        client.batch_execute(&sql).await.unwrap();
        client
            .batch_execute(&format!(
                "INSERT INTO {quoted}.migrations (version) VALUES ({version})"
            ))
            .await
            .unwrap();
    }
    // Rows as those releases left them, at the time `Frozen` starts from.
    client
        .batch_execute(&format!(
            r#"INSERT INTO {quoted}.kv VALUES
                   ('guild:1', 'settings', nextval('{quoted}.kv_version'), NULL),
                   ('cooldown', '\x00ff', nextval('{quoted}.kv_version'), 1700000060000);
               INSERT INTO {quoted}.leases VALUES ('shard:0', 'process-a', 3, 1700000060000);
               INSERT INTO {quoted}.jobs
                   (id, queue, priority, payload, checkpoint, unique_key, attempt, run_at, due_at,
                    claim, worker, locked_until, errors, trace)
               VALUES
                   (nextval('{quoted}.job_ids'), 'work', 1, 'reminder', NULL, 'user:7', 1,
                    1700000090000, 1700000090000, NULL, NULL, NULL,
                    '[{{"attempt": 1, "at": 1700000000000, "message": "timed out"}}]', NULL),
                   (nextval('{quoted}.job_ids'), 'work', 0, 'export', 'page 3', NULL, 1,
                    1700000000000, 1700000060000, nextval('{quoted}.claims'), 'worker-a',
                    1700000060000, '[]',
                    '00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01');
               INSERT INTO {quoted}.dead_jobs VALUES
                   (nextval('{quoted}.job_ids'), 'work', 1, 'broken', NULL, NULL, 1,
                    '[{{"attempt": 1, "at": 1700000000000, "message": "unknown kind"}}]',
                    'no handler', 1700000000000, NULL);"#
        ))
        .await
        .unwrap();

    let (store, clock) = frozen_store(&url, &schema).await;
    let settings = store.get("guild:1").await.unwrap().unwrap();
    assert_eq!(settings.value, b"settings");
    assert_eq!(
        store.get("cooldown").await.unwrap().unwrap().value,
        [0, 255]
    );
    let lease = LeaseStore::current(&store, "shard:0")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((&*lease.owner, lease.fence), ("process-a", 3));
    let again = NewJob::new(b"again".to_vec()).unique("user:7");
    let queued = store.enqueue("work", again).await.unwrap();
    assert!(matches!(queued, Enqueued::Existing(_)), "{queued:?}");
    assert!(
        store
            .claim("work", "w", 9, secs(60))
            .await
            .unwrap()
            .is_empty()
    );
    clock.advance(secs(100));
    assert!(store.get("cooldown").await.unwrap().is_none(), "expired");
    let mut jobs = store.claim("work", "w", 9, secs(60)).await.unwrap();
    jobs.sort_by_key(|job| job.id);
    let [reminder, export] = &jobs[..] else {
        panic!("{jobs:?}");
    };
    assert_eq!(
        (&reminder.payload[..], reminder.attempt),
        (&b"reminder"[..], 2)
    );
    assert_eq!(
        reminder.last_error.as_ref().map(|error| &*error.message),
        Some("timed out")
    );
    assert_eq!((&export.payload[..], export.attempt), (&b"export"[..], 2));
    assert_eq!(export.checkpoint.as_deref(), Some(&b"page 3"[..]));
    assert!(export.trace.is_some());
    let dead = store.dead("work", 10).await.unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!(
        (&dead[0].payload[..], &*dead[0].reason),
        (&b"broken"[..], "no handler")
    );
    assert_eq!(&*dead[0].errors[0].message, "unknown kind");
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn purges_expired_entries_and_rejects_nul_keys() {
    let Some(url) = url() else { return };
    let schema = schema("purge");
    let (store, clock) = frozen_store(&url, &schema).await;
    store
        .put("short", vec![], Some(secs(1)), Expect::Any)
        .await
        .unwrap();
    store.put("long", vec![], None, Expect::Any).await.unwrap();
    clock.advance(secs(2));
    assert_eq!(store.purge_expired().await.unwrap(), 1);
    assert!(store.get("long").await.unwrap().is_some());
    let error = store.get("a\0b").await.unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Invalid, "{error}");
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn purges_go_on_until_nothing_expired_is_left() {
    let Some(url) = url() else { return };
    let schema = schema("purge_batches");
    let (store, _clock) = frozen_store(&url, &schema).await;
    let client = client(&url).await;
    // More than a purge deletes with one statement.
    client
        .batch_execute(&format!(
            r#"INSERT INTO "{schema}".kv
                   SELECT 'old:' || i, '', i, i FROM generate_series(1, 2500) AS i;
               INSERT INTO "{schema}".kv VALUES ('kept', '', 9999, NULL);
               INSERT INTO "{schema}".dead_jobs
                   (id, queue, priority, payload, attempt, errors, reason, died_at)
                   SELECT i, 'work', 1, '', 1, '[]', 'broken', i FROM generate_series(1, 2000) AS i"#
        ))
        .await
        .unwrap();
    assert_eq!(store.purge_expired().await.unwrap(), 2500);
    assert!(store.get("kept").await.unwrap().is_some());
    let before = Wall::from_unix_millis(1991);
    assert_eq!(store.purge_dead("work", before).await.unwrap(), 1990);
    assert_eq!(store.dead("work", 100).await.unwrap().len(), 10);
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn a_wrong_password_fails_without_showing_it() {
    let Some(url) = url() else { return };
    let Some((scheme, after)) = url.split_once("://") else {
        return;
    };
    let Some((credentials, rest)) = after.split_once('@') else {
        return;
    };
    let user = credentials.split(':').next().unwrap_or_default();
    let error = PostgresStore::connect(&format!("{scheme}://{user}:hunter2@{rest}"))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Invalid);
    assert!(!error.to_string().contains("hunter2"), "{error}");
}

#[tokio::test]
async fn workers_in_several_processes_claim_each_job_once() {
    let Some(url) = url() else { return };
    let schema = schema("claims");
    let mut stores = Vec::new();
    for _ in 0..4 {
        let store = PostgresStore::builder(&url)
            .schema(&schema)
            .connect()
            .await
            .unwrap();
        stores.push(store);
    }
    let mut ids = Vec::new();
    for n in 0..200u32 {
        let job = NewJob::new(n.to_be_bytes().to_vec());
        ids.push(stores[0].enqueue("work", job).await.unwrap().id());
    }
    let workers = stores.iter().enumerate().map(|(n, store)| {
        let store = store.clone();
        tokio::spawn(async move {
            let mut done = Vec::new();
            loop {
                let jobs = store
                    .claim("work", &format!("w{n}"), 7, secs(60))
                    .await
                    .unwrap();
                if jobs.is_empty() {
                    return done;
                }
                for job in jobs {
                    store.complete(&job).await.unwrap();
                    done.push(job.id);
                }
            }
        })
    });
    let mut done: Vec<JobId> = Vec::new();
    for worker in workers.collect::<Vec<_>>() {
        done.extend(worker.await.unwrap());
    }
    done.sort();
    assert_eq!(done, ids, "every job is claimed and completed exactly once");
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn enqueues_in_the_callers_transaction() {
    let Some(url) = url() else { return };
    let schema = schema("transactional");
    let store = PostgresStore::builder(&url)
        .schema(&schema)
        .connect()
        .await
        .unwrap();
    let statement = store.enqueue_statement();
    let mut client = client(&url).await;
    let enqueue = async |transaction: &tokio_postgres::Transaction<'_>, key: &str| {
        let row = transaction
            .query_one(
                &statement,
                &[&"mail", &b"hello".to_vec(), &None::<i64>, &Some(key), &1i16],
            )
            .await
            .unwrap();
        (row.get::<_, bool>(0), row.get::<_, i64>(1))
    };

    // Rolled back: the job never existed.
    let transaction = client.transaction().await.unwrap();
    let (created, _) = enqueue(&transaction, "a").await;
    assert!(created);
    transaction.rollback().await.unwrap();
    assert!(store.list("mail", 10).await.unwrap().is_empty());

    // Not visible to workers until the transaction commits.
    let transaction = client.transaction().await.unwrap();
    let (created, id) = enqueue(&transaction, "a").await;
    assert!(created);
    assert!(
        store
            .claim("mail", "w", 10, secs(10))
            .await
            .unwrap()
            .is_empty()
    );
    transaction.commit().await.unwrap();
    let duplicate = store
        .enqueue("mail", NewJob::new(vec![]).unique("a"))
        .await
        .unwrap();
    let id = JobId(u64::try_from(id).unwrap());
    assert_eq!(duplicate, Enqueued::Existing(id));
    let jobs = store.claim("mail", "w", 10, secs(10)).await.unwrap();
    assert_eq!(jobs.iter().map(|j| j.id).collect::<Vec<_>>(), [id]);
    assert_eq!(jobs[0].payload, b"hello");

    // A unique key the store holds is found from inside the transaction.
    let transaction = client.transaction().await.unwrap();
    assert_eq!(
        enqueue(&transaction, "a").await,
        (false, i64::try_from(id.0).unwrap())
    );
    transaction.commit().await.unwrap();
    drop_schema(&url, &schema).await;
}

/// Waits for `listener` up to `limit`; whether it was signalled.
async fn signalled(listener: &mut rda_store::queue::QueueListener, limit: Duration) -> bool {
    tokio::time::timeout(limit, listener.notified())
        .await
        .is_ok()
}

#[tokio::test]
async fn workers_hear_of_jobs_from_other_processes() {
    let Some(url) = url() else { return };
    let schema = schema("signals");
    let connect = || {
        PostgresStore::builder(&url)
            .schema(&schema)
            .connections(1)
            .connect()
    };
    let (worker, other) = (connect().await.unwrap(), connect().await.unwrap());
    let mut listener = worker.listen("mail").unwrap();
    // Woken once when the connection listens, for jobs it may have missed.
    assert!(signalled(&mut listener, secs(10)).await);

    // A job from another process, on commit of its statement.
    other.enqueue("mail", NewJob::new(vec![1])).await.unwrap();
    assert!(signalled(&mut listener, secs(5)).await);
    // Another queue's jobs do not wake this listener.
    other.enqueue("other", NewJob::new(vec![2])).await.unwrap();
    assert!(!signalled(&mut listener, Duration::from_millis(500)).await);

    // A job added in a transaction that rolls back wakes nobody; one that
    // commits does.
    let mut client = client(&url).await;
    let statement = other.enqueue_statement();
    for commit in [false, true] {
        let transaction = client.transaction().await.unwrap();
        transaction
            .query_one(
                &statement,
                &[&"mail", &b"x".to_vec(), &None::<i64>, &None::<&str>, &1i16],
            )
            .await
            .unwrap();
        if commit {
            transaction.commit().await.unwrap();
        } else {
            transaction.rollback().await.unwrap();
        }
        assert_eq!(signalled(&mut listener, secs(1)).await, commit);
    }

    // A job released to run now (a shutdown) wakes the others.
    let claimed = other.claim("mail", "w", 1, secs(30)).await.unwrap();
    assert_eq!(claimed.len(), 1);
    let now = claimed[0].due_at;
    QueueStore::release(
        &other,
        &claimed[0],
        rda_store::queue::Retry::at(now).refund(),
    )
    .await
    .unwrap();
    assert!(signalled(&mut listener, secs(5)).await);

    // The listening connection is lost: it reconnects and wakes the
    // listener once, then signals as before.
    client
        .batch_execute(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
             WHERE pid <> pg_backend_pid() AND query = 'LISTEN rda_queues'",
        )
        .await
        .unwrap();
    assert!(
        signalled(&mut listener, secs(10)).await,
        "woken after reconnecting"
    );
    other.enqueue("mail", NewJob::new(vec![3])).await.unwrap();
    assert!(signalled(&mut listener, secs(5)).await);

    drop((listener, worker, other));
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn identify_permits_are_paced_per_bucket_in_order() {
    use rda_postgres::PostgresIdentifyQueue;
    use rda_store::identify::{IdentifyQueue, IdentifyRequest};

    let Some(url) = url() else { return };
    let schema = schema("identify");
    let connect = || PostgresStore::builder(&url).schema(&schema).connect();
    // Two processes, two buckets.
    let one = PostgresIdentifyQueue::new(connect().await.unwrap());
    let two = PostgresIdentifyQueue::new(connect().await.unwrap());
    let start = tokio::time::Instant::now();
    // Shards 0 and 1 are in different buckets: both go at once.
    one.acquire(IdentifyRequest::new(0, 2)).await.unwrap();
    two.acquire(IdentifyRequest::new(1, 2)).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(2));
    // Shards 2 and 4 share bucket 0 with shard 0: they go five and ten
    // seconds later, in the order they asked.
    let first = async {
        two.acquire(IdentifyRequest::new(2, 2)).await.unwrap();
        start.elapsed()
    };
    let second = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        one.acquire(IdentifyRequest::new(4, 2)).await.unwrap();
        start.elapsed()
    };
    let (first, second) = tokio::join!(first, second);
    assert!(
        first >= Duration::from_millis(4500) && first < Duration::from_secs(8),
        "a bucket opens once per five seconds: {first:?}"
    );
    // Permits are scheduled on the server's clock (start + 5 s, start +
    // 10 s); a waiter may notice its permit late, so the second is measured
    // from the start rather than from when the first woke.
    assert!(
        second > first && second >= Duration::from_millis(9500) && second < secs(14),
        "the next waiter follows five seconds later: {first:?}, {second:?}"
    );
    drop((one, two));
    drop_schema(&url, &schema).await;
}

#[cfg(feature = "tokio-postgres-07")]
#[tokio::test]
async fn transactional_jobs_follow_the_transaction() {
    use rda_store::queue::JobPriority;

    let Some(url) = url() else { return };
    let schema = schema("transactional_job");
    let store = PostgresStore::builder(&url)
        .schema(&schema)
        .connect()
        .await
        .unwrap();
    let mut client = client(&url).await;
    let job = |key: &str| {
        store.transactional(
            "mail",
            NewJob::new(b"hello".to_vec())
                .unique(key)
                .priority(JobPriority::Low)
                .run_at(Wall::from_unix_millis(1_000)),
        )
    };
    let prepared = job("a");
    assert_eq!(prepared.queue(), "mail");
    assert_eq!(prepared.payload(), b"hello");
    assert_eq!(prepared.run_at_millis(), Some(1_000));
    assert_eq!(prepared.unique_key(), Some("a"));
    assert_eq!(prepared.priority_level(), 2);
    assert!(prepared.statement().contains(&schema));

    let transaction = client.transaction().await.unwrap();
    assert!(matches!(
        prepared.execute(&transaction).await.unwrap(),
        Enqueued::Created(_)
    ));
    transaction.rollback().await.unwrap();
    assert!(store.list("mail", 10).await.unwrap().is_empty());

    let transaction = client.transaction().await.unwrap();
    let created = job("a").execute(&transaction).await.unwrap();
    // The same unique key again in the same transaction: the job above.
    assert_eq!(
        job("a").execute(&transaction).await.unwrap(),
        Enqueued::Existing(created.id())
    );
    transaction.commit().await.unwrap();
    let saved = store.list("mail", 10).await.unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id, created.id());
    assert_eq!(saved[0].priority, JobPriority::Low);
    assert_eq!(saved[0].payload, b"hello");

    // Also on a plain client: its own one-statement transaction.
    assert!(matches!(
        job("b").execute(&client).await.unwrap(),
        Enqueued::Created(_)
    ));
    // A database without the store's schema: an error that trying again does
    // not change, nothing added.
    let missing = format!("{schema}_missing");
    let other = PostgresStore::builder(&url).schema(&missing);
    let other = other.connect().await.unwrap();
    drop_schema(&url, &missing).await;
    let error = other
        .transactional("mail", NewJob::new(vec![]))
        .execute(&client)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Invalid, "{error}");
    let error = other.get("k").await.unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Invalid, "{error}");
    assert!(job("c").outcome(true, -1).is_err());
    assert_eq!(
        job("c").outcome(false, 7).unwrap(),
        Enqueued::Existing(JobId(7))
    );
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn trace_contexts_are_optional_and_never_make_a_job_unreadable() {
    let Some(url) = url() else { return };
    let schema = schema("trace");
    let (store, _clock) = frozen_store(&url, &schema).await;
    let client = client(&url).await;
    let trace = rda_base::trace::TraceContext::from_traceparent(
        "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
    );
    // The enqueue statement of an older version (six arguments, no trace
    // context) still works and saves the job without one. Run times are
    // in the past: the store's clock is frozen.
    let old = format!(
        "SELECT created, id FROM \"{schema}\".enqueue('q', '\\x01'::bytea, 0, NULL, 1::smallint, NULL)"
    );
    client.execute(&old, &[]).await.unwrap();
    let claimed = store.claim("q", "w", 1, secs(30)).await.unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].trace, None);
    store.complete(&claimed[0]).await.unwrap();
    // A damaged value only loses the link.
    let id = store
        .enqueue("q", NewJob::new(vec![2]).trace(trace))
        .await
        .unwrap()
        .id();
    let edit = format!("UPDATE \"{schema}\".jobs SET trace = 'garbage' WHERE id = $1");
    client
        .execute(&edit, &[&i64::try_from(id.0).unwrap()])
        .await
        .unwrap();
    let claimed = store.claim("q", "w", 1, secs(30)).await.unwrap();
    assert_eq!(claimed.len(), 1, "the job is still claimed");
    assert_eq!(claimed[0].trace, None);
    store.complete(&claimed[0]).await.unwrap();
    // A job added in a transaction of the caller's own keeps it too.
    let job = store.transactional(
        "q",
        NewJob::new(vec![3])
            .trace(trace)
            .run_at(Wall::from_unix_millis(0)),
    );
    let row = client
        .query_one(
            job.statement(),
            &[
                &job.queue(),
                &job.payload(),
                &job.run_at_millis(),
                &job.unique_key(),
                &job.priority_level(),
            ],
        )
        .await
        .unwrap();
    job.outcome(row.get(0), row.get(1)).unwrap();
    let claimed = store.claim("q", "w", 1, secs(30)).await.unwrap();
    assert_eq!(claimed[0].trace, trace);
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn rows_edited_by_hand_do_not_break_listing() {
    let Some(url) = url() else { return };
    let schema = schema("edited_rows");
    let (store, _clock) = frozen_store(&url, &schema).await;
    let first = store.enqueue("q", NewJob::new(vec![1])).await.unwrap().id();
    let second = store.enqueue("q", NewJob::new(vec![2])).await.unwrap().id();
    let doomed = store.enqueue("q", NewJob::new(vec![3])).await.unwrap().id();
    let claimed = store.claim("q", "w", 3, secs(30)).await.unwrap();
    let doomed = claimed.iter().find(|job| job.id == doomed).unwrap();
    store.bury(doomed, "gave_up", None).await.unwrap();
    for job in claimed.iter().filter(|job| job.id != doomed.id) {
        let retry = rda_store::queue::Retry::at(Wall::from_unix_millis(0));
        QueueStore::release(&store, job, retry).await.unwrap();
    }
    // A negative attempt and errors entries in forms the store never
    // writes: a wrong type, a missing field, numbers out of range, a
    // fraction, an entry that is no object; and errors that are no array.
    let entries = r#"[
        {"attempt": "x", "at": 1, "message": "wrong type"},
        {"attempt": 1, "message": "no time"},
        {"attempt": 5000000000, "at": 1, "message": "attempt too large"},
        {"attempt": 1, "at": 1e30, "message": "time too large"},
        {"attempt": 1.5, "at": 1, "message": "fraction"},
        7,
        {"attempt": 2, "at": 5, "message": "kept"}
    ]"#;
    let client = client(&url).await;
    let edit = format!(
        "UPDATE \"{schema}\".jobs SET attempt = -3, errors = $1::text::jsonb WHERE id = $2"
    );
    client
        .execute(&edit, &[&entries, &i64::try_from(first.0).unwrap()])
        .await
        .unwrap();
    let edit =
        format!("UPDATE \"{schema}\".jobs SET errors = '{{\"no\": \"array\"}}' WHERE id = $1");
    client
        .execute(&edit, &[&i64::try_from(second.0).unwrap()])
        .await
        .unwrap();
    let edit = format!("UPDATE \"{schema}\".dead_jobs SET attempt = -1, errors = $1::text::jsonb");
    client.execute(&edit, &[&entries]).await.unwrap();

    let listed = store.list("q", 10).await.unwrap();
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert_eq!(listed[0].attempt, 0, "a negative attempt reads as 0");
    let messages: Vec<&str> = listed[0].errors.iter().map(|e| &*e.message).collect();
    assert_eq!(messages, ["kept"], "malformed entries are skipped");
    assert_eq!(listed[0].errors[0].attempt, 2);
    assert_eq!(listed[0].errors[0].at, Wall::from_unix_millis(5));
    assert!(listed[1].errors.is_empty(), "errors that are no array");
    let dead = store.dead("q", 10).await.unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].attempt, 0);
    assert_eq!(dead[0].errors.len(), 1);

    // The jobs still run: a claim counts the negative attempt on from 0,
    // and a failure appends to errors that were no array.
    let claimed = store.claim("q", "w", 2, secs(30)).await.unwrap();
    assert_eq!(claimed.len(), 2);
    let first = claimed.iter().find(|job| job.id == first).unwrap();
    assert_eq!(first.attempt, 1);
    let second = claimed.iter().find(|job| job.id == second).unwrap();
    store
        .fail(
            second,
            rda_store::queue::Retry::at(Wall::from_unix_millis(0)),
            "failed",
        )
        .await
        .unwrap();
    let listed = store.list("q", 10).await.unwrap();
    let messages: Vec<&str> = listed[1].errors.iter().map(|e| &*e.message).collect();
    assert_eq!(messages, ["failed"]);
    drop_schema(&url, &schema).await;
}
