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

async fn drop_schema(url: &str, schema: &str) {
    let (client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    client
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
async fn passes_the_kv_conformance_suite() {
    let Some(url) = url() else { return };
    let schema = schema("kv");
    let (store, clock) = frozen_store(&url, &schema).await;
    conformance::kv(&store, |by| {
        clock.advance(by);
        std::future::ready(())
    })
    .await;
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn passes_the_lease_conformance_suite() {
    let Some(url) = url() else { return };
    let schema = schema("lease");
    let (store, clock) = frozen_store(&url, &schema).await;
    conformance::lease(&store, |by| {
        clock.advance(by);
        std::future::ready(())
    })
    .await;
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
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn migrations_run_once_and_can_be_required() {
    let Some(url) = url() else { return };
    let schema = schema("migrate");
    // Missing tables are an error when the store may not create them.
    let error = PostgresStore::builder(&url)
        .schema(&schema)
        .migrate(false)
        .connect()
        .await
        .unwrap_err();
    assert!(error.to_string().contains("migrations enabled"), "{error}");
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
        .migrate(false)
        .connect()
        .await
        .unwrap();
    assert_eq!(checked.schema(), schema);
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
    assert_eq!(error.kind(), StoreErrorKind::Corrupt, "{error}");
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
    assert_eq!(error.kind(), StoreErrorKind::Unavailable);
    assert!(!error.to_string().contains("hunter2"), "{error}");
}
