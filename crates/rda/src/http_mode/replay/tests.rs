use std::sync::Arc;

use rda_base::time::{Wall, secs};
use rda_rt::test::TestClock;

use super::*;

fn id(n: u64) -> InteractionId {
    InteractionId::new(n).unwrap()
}

/// An ID no earlier test run used, for stores that outlive the test.
#[cfg(all(
    any(feature = "redis", feature = "postgres"),
    not(target_arch = "wasm32")
))]
fn fresh_id() -> InteractionId {
    use rda_base::time::Clock as _;
    let now = rda_rt::tokio::RealClock::new().wall().as_unix_millis();
    id(u64::try_from(now).unwrap() << 22 | u64::from(std::process::id() & 0x3f_ffff))
}

#[test]
fn an_interaction_keeps_its_key() {
    // As in RDA 0.1.1: during a rolling update, two versions behind one
    // address see each other's records only under the same key.
    assert_eq!(key(id(7)), "rda:interaction:7");
}

#[tokio::test(start_paused = true)]
async fn the_memory_store_remembers_ids_for_the_window() {
    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let store = Store::memory(Arc::new(clock.clone()));
    let (a, b) = (id(1), id(2));
    let window = secs(30);
    assert!(store.first_time(a, window).await.unwrap());
    assert!(!store.first_time(a, window).await.unwrap());
    assert!(store.first_time(b, window).await.unwrap());
    clock.advance(secs(31)).await;
    assert!(
        store.first_time(a, window).await.unwrap(),
        "an expired record no longer counts"
    );
    assert!(!store.first_time(a, window).await.unwrap());
}

#[cfg(all(feature = "redis", not(target_arch = "wasm32")))]
#[tokio::test]
async fn a_redis_store_is_shared_by_replicas() {
    let Some(url) = crate::test_redis::url() else {
        return;
    };
    let clock: Arc<dyn rda_base::time::Clock> = Arc::new(rda_rt::tokio::RealClock::new());
    let prefix = crate::test_redis::prefix("replay");
    let connect = || async {
        let store = rda_redis::RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        Store::from_redis(store, Arc::clone(&clock))
    };
    let (first, second) = (connect().await, connect().await);
    let fresh = fresh_id();
    assert!(first.first_time(fresh, secs(30)).await.unwrap());
    assert!(!second.first_time(fresh, secs(30)).await.unwrap());
    crate::test_redis::delete_keys(&url, &prefix).await;
}

#[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
#[tokio::test]
async fn a_postgres_store_is_shared_by_replicas() {
    let Ok(url) = std::env::var("RDA_TEST_POSTGRES_URL") else {
        return;
    };
    let clock: Arc<dyn rda_base::time::Clock> = Arc::new(rda_rt::tokio::RealClock::new());
    let connect = || async {
        let store = rda_postgres::PostgresStore::builder(&url)
            .schema("rda_test_replay")
            .connect()
            .await
            .unwrap();
        Store::from_postgres(store, Arc::clone(&clock))
    };
    let (first, second) = (connect().await, connect().await);
    let fresh = fresh_id();
    assert!(first.first_time(fresh, secs(30)).await.unwrap());
    assert!(!second.first_time(fresh, secs(30)).await.unwrap());
}

#[test]
fn d1_results_are_read() {
    assert!(d1::is_new(Some(1)).unwrap());
    assert!(!d1::is_new(Some(0)).unwrap());
    // Without a count nothing is known: the store is unavailable, so the
    // request is handled after the local check, not dropped as a replay.
    let error = d1::is_new(None).unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Unavailable, "{error}");
    assert!(d1::is_missing_table(
        "D1_ERROR: no such table: rda_interactions: SQLITE_ERROR"
    ));
    assert!(!d1::is_missing_table("D1_ERROR: database is locked"));
    let purged = (0..1600u64).filter(|n| d1::purges(n << 22)).count();
    assert_eq!(purged, 100, "one in 16");
}

/// The D1 statements are plain SQL that PostgreSQL also runs (with `$n`
/// parameters and a 64-bit integer type), so their logic is checked on a
/// real database.
#[cfg(all(feature = "tokio-postgres-07", not(target_arch = "wasm32")))]
#[tokio::test]
async fn the_d1_statements_record_each_id_once() {
    let Ok(url) = std::env::var("RDA_TEST_POSTGRES_URL") else {
        return;
    };
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let schema = format!("rda_test_d1_{}", std::process::id());
    client
        .batch_execute(&format!(
            "DROP SCHEMA IF EXISTS {schema} CASCADE; CREATE SCHEMA {schema}; SET search_path TO {schema};"
        ))
        .await
        .unwrap();
    client
        .batch_execute(
            &d1::SCHEMA
                .replace(" WITHOUT ROWID", "")
                .replace("INTEGER", "BIGINT"),
        )
        .await
        .unwrap();
    let record = d1::RECORD
        .replace("?1", "$1")
        .replace("?2", "$2")
        .replace("?3", "$3");
    let is_new = async |id: &str, expires: i64, now: i64| {
        let changed = client
            .execute(&record, &[&id, &expires, &now])
            .await
            .unwrap();
        d1::is_new(usize::try_from(changed).ok()).unwrap()
    };
    assert!(is_new("1", 1_030, 1_000).await);
    assert!(!is_new("1", 1_031, 1_001).await, "a live record stays");
    assert!(is_new("2", 1_030, 1_000).await);
    assert!(
        is_new("1", 2_030, 2_000).await,
        "an expired record is taken over"
    );
    assert!(!is_new("1", 2_031, 2_001).await);

    let purged = client
        .execute(&d1::PURGE.replace("?1", "$1"), &[&2_000i64])
        .await
        .unwrap();
    assert_eq!(purged, 1, "only the expired row of ID 2");
    client
        .batch_execute(&format!("DROP SCHEMA {schema} CASCADE"))
        .await
        .unwrap();
}
