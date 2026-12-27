//! The transactional consumable ledger against a real Postgres server.
//! The tests run only when `RDA_TEST_POSTGRES_URL` is set and pass
//! trivially otherwise; each works in a schema of its own.

// Unique schema names across runs need the system time, and the tests
// wait in real time for the server.
#![allow(clippy::disallowed_methods)]

use std::time::Duration;

use rda_model::id::{ApplicationId, EntitlementId};
use rda_postgres::{ConsumeOutcome, CreditStart, PostgresLedger, PostgresStore};

const ENTITLEMENT: EntitlementId = EntitlementId::new(1_019_653_849_998_299_136).unwrap();
const APPLICATION: ApplicationId = ApplicationId::new(1_019_370_614_521_200_640).unwrap();
const USER: u64 = 771_129_655_544_643_584;

fn url() -> Option<String> {
    std::env::var("RDA_TEST_POSTGRES_URL").ok()
}

/// A store in a fresh schema of the test's own.
async fn store(url: &str, test: &str) -> (PostgresStore, String) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let schema = format!("rda_test_ledger_{test}_{nanos}");
    (connect(url, &schema).await, schema)
}

async fn connect(url: &str, schema: &str) -> PostgresStore {
    PostgresStore::builder(url)
        .schema(schema)
        .connect()
        .await
        .unwrap()
}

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

/// Credits 100 coins for `entitlement` unless it was credited, waiting
/// while another transaction holds it; returns whether this call credited.
async fn redeem(ledger: &PostgresLedger, entitlement: EntitlementId) -> bool {
    loop {
        match ledger.begin_credit(entitlement, APPLICATION).await.unwrap() {
            CreditStart::Open(mut credit) => {
                credit.add_balance(USER, "coins", 100).await.unwrap();
                // Long enough for the other worker to run into the lock.
                tokio::time::sleep(Duration::from_millis(30)).await;
                credit.commit().await.unwrap();
                return true;
            }
            CreditStart::Recorded(_) => return false,
            CreditStart::Busy => tokio::time::sleep(Duration::from_millis(5)).await,
            _ => unreachable!(),
        }
    }
}

/// Opens a credit, waiting for a lock another (closed) session may still
/// hold for a moment.
async fn open(ledger: &PostgresLedger, entitlement: EntitlementId) -> rda_postgres::LedgerCredit {
    for _ in 0..200 {
        match ledger.begin_credit(entitlement, APPLICATION).await.unwrap() {
            CreditStart::Open(credit) => return credit,
            CreditStart::Busy => tokio::time::sleep(Duration::from_millis(10)).await,
            other => panic!("the entitlement is recorded: {other:?}"),
        }
    }
    panic!("the entitlement stayed busy");
}

#[tokio::test]
async fn two_workers_credit_an_entitlement_once() {
    let Some(url) = url() else { return };
    let (one, schema) = store(&url, "race").await;
    let two = connect(&url, &schema).await;
    let (one, two) = (one.ledger(), two.ledger());
    for round in 0..10 {
        let entitlement = EntitlementId::new(ENTITLEMENT.get() + round).unwrap();
        let (a, b) = tokio::join!(redeem(&one, entitlement), redeem(&two, entitlement));
        assert!(a ^ b, "round {round}: credited by {a} and {b}");
    }
    assert_eq!(one.balance(USER, "coins").await.unwrap(), 1000);
    assert_eq!(one.unfinished(100).await.unwrap().len(), 10);
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn a_worker_that_stops_before_the_commit_leaves_nothing() {
    let Some(url) = url() else { return };
    let (store, schema) = store(&url, "crash").await;
    let ledger = store.ledger();

    // The future running the credit is dropped (the process stopped).
    let mut credit = open(&ledger, ENTITLEMENT).await;
    assert_eq!(credit.add_balance(USER, "coins", 100).await.unwrap(), 100);
    drop(credit);
    assert_eq!(ledger.entry(ENTITLEMENT).await.unwrap(), None);
    assert_eq!(ledger.balance(USER, "coins").await.unwrap(), 0);

    // The server ends the session mid-credit (a crash of the connection):
    // the commit fails and nothing is credited.
    let mut credit = open(&ledger, ENTITLEMENT).await;
    credit.add_balance(USER, "coins", 100).await.unwrap();
    // The session holding the entitlement's advisory lock (a 64-bit key
    // split into two OIDs).
    let lock_key = format!("rda-ledger:{schema}:{ENTITLEMENT}");
    let killed: i64 = client(&url)
        .await
        .query_one(
            "WITH k AS (SELECT hashtextextended($1, 0) AS h) \
             SELECT count(pg_terminate_backend(l.pid)) FROM pg_locks l, k \
             WHERE l.locktype = 'advisory' AND l.granted AND l.objsubid = 1 \
               AND l.classid = ((k.h >> 32) & 4294967295)::oid \
               AND l.objid = (k.h & 4294967295)::oid",
            &[&lock_key],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(killed, 1);
    assert!(credit.commit().await.is_err());
    assert_eq!(ledger.entry(ENTITLEMENT).await.unwrap(), None);

    // The next delivery credits, once.
    let mut credit = open(&ledger, ENTITLEMENT).await;
    credit.add_balance(USER, "coins", 100).await.unwrap();
    let entry = credit.commit().await.unwrap();
    assert_eq!(entry.finished, None);
    assert_eq!(ledger.balance(USER, "coins").await.unwrap(), 100);

    // Stopped after the commit, before the consume: listed until finished.
    let CreditStart::Recorded(recorded) =
        ledger.begin_credit(ENTITLEMENT, APPLICATION).await.unwrap()
    else {
        panic!("a committed credit is recorded");
    };
    assert_eq!(recorded, entry);
    assert_eq!(ledger.unfinished(10).await.unwrap(), [entry]);
    assert!(
        ledger
            .finish(ENTITLEMENT, ConsumeOutcome::Consumed)
            .await
            .unwrap()
    );
    assert!(
        !ledger
            .finish(ENTITLEMENT, ConsumeOutcome::Deleted)
            .await
            .unwrap()
    );
    let finished = ledger.entry(ENTITLEMENT).await.unwrap().unwrap();
    assert_eq!(finished.finished.unwrap().1, ConsumeOutcome::Consumed);
    assert!(ledger.unfinished(10).await.unwrap().is_empty());
    assert_eq!(ledger.balance(USER, "coins").await.unwrap(), 100);
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn failed_statements_and_idle_credits_commit_nothing() {
    let Some(url) = url() else { return };
    let (store, schema) = store(&url, "aborted").await;
    let ledger = store.ledger().idle_timeout(Duration::from_millis(300));

    // A statement the server rejects aborts the transaction.
    let mut credit = open(&ledger, ENTITLEMENT).await;
    assert!(credit.add_balance(USER, "co\0ins", 100).await.is_err());
    assert!(credit.commit().await.is_err());
    assert_eq!(ledger.entry(ENTITLEMENT).await.unwrap(), None);

    // A credit idle for longer than the timeout is ended by the server.
    let mut credit = open(&ledger, ENTITLEMENT).await;
    credit.add_balance(USER, "coins", 100).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(credit.commit().await.is_err());
    assert_eq!(ledger.entry(ENTITLEMENT).await.unwrap(), None);
    assert_eq!(ledger.balance(USER, "coins").await.unwrap(), 0);

    // A rollback keeps the entitlement uncredited.
    let credit = open(&ledger, ENTITLEMENT).await;
    credit.rollback().await.unwrap();
    open(&ledger, ENTITLEMENT).await.commit().await.unwrap();
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn balances_are_spent_only_when_they_hold_enough() {
    let Some(url) = url() else { return };
    let (store, schema) = store(&url, "spend").await;
    let ledger = store.ledger();
    assert_eq!(ledger.spend(USER, "coins", 1).await.unwrap(), None);
    let mut credit = open(&ledger, ENTITLEMENT).await;
    credit.add_balance(USER, "coins", 100).await.unwrap();
    credit.commit().await.unwrap();
    let spends = (0..5).map(|_| {
        let ledger = ledger.clone();
        tokio::spawn(async move { ledger.spend(USER, "coins", 30).await.unwrap() })
    });
    let mut left = Vec::new();
    for spend in spends.collect::<Vec<_>>() {
        left.extend(spend.await.unwrap());
    }
    left.sort_unstable();
    assert_eq!(left, [10, 40, 70]);
    assert_eq!(ledger.balance(USER, "coins").await.unwrap(), 10);
    assert_eq!(ledger.balance(USER, "gems").await.unwrap(), 0);
    assert!(ledger.spend(USER, "coins", u64::MAX).await.is_err());
    drop_schema(&url, &schema).await;
}

#[cfg(feature = "tokio-postgres-07")]
#[tokio::test]
async fn own_statements_commit_with_the_ledger_row() {
    let Some(url) = url() else { return };
    let (store, schema) = store(&url, "own").await;
    let ledger = store.ledger();
    let table = format!("\"{schema}\".purchases");
    client(&url)
        .await
        .batch_execute(&format!(
            "CREATE TABLE {table} (entitlement bigint PRIMARY KEY)"
        ))
        .await
        .unwrap();
    let insert = format!("INSERT INTO {table} VALUES ({ENTITLEMENT})");
    let credit = open(&ledger, ENTITLEMENT).await;
    credit.connection().batch_execute(&insert).await.unwrap();
    drop(credit);
    let credit = open(&ledger, ENTITLEMENT).await;
    credit.connection().batch_execute(&insert).await.unwrap();
    credit.commit().await.unwrap();
    let rows: i64 = client(&url)
        .await
        .query_one(&format!("SELECT count(*) FROM {table}"), &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(rows, 1);
    drop_schema(&url, &schema).await;
}
