//! The consumable ledger: one credit per entitlement across deliveries,
//! failures and restarts.
#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rda::monetization::{ConsumableLedger, LedgerStatus, Redemption};
use rda::store::Store;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::json::FromJson as _;
use rda_model::monetization::Entitlement;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_store::Expect;
use rda_test::mock::{MockDiscord, MockResponse};

const ID: u64 = 1_019_653_849_998_299_136;
const OTHER: u64 = 1_019_653_849_998_299_137;
const CONSUME: &str = "/applications/{application_id}/entitlements/{entitlement_id}/consume";

struct Setup {
    discord: MockDiscord,
    http: Http,
    store: Store,
    clock: TestClock,
    credits: Arc<AtomicU32>,
}

fn setup() -> Setup {
    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let discord = MockDiscord::new();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    Setup {
        discord,
        http,
        store: Store::memory(Arc::new(clock.clone())),
        clock,
        credits: Arc::default(),
    }
}

// discord: developers/resources/entitlement.mdx, "Entitlement Object"
fn coins(id: u64, fields: &str) -> Entitlement {
    let mut json = format!(
        r#"{{"id": "{id}", "sku_id": "9", "application_id": "7",
        "user_id": "2", "type": 1, "deleted": false{fields}}}"#
    )
    .into_bytes();
    Entitlement::from_json(&mut json).unwrap()
}

impl Setup {
    async fn redeem(
        &self,
        ledger: &ConsumableLedger,
        entitlement: &Entitlement,
    ) -> rda::Result<Redemption> {
        let credits = Arc::clone(&self.credits);
        ledger
            .redeem(&self.http, entitlement, async move |_| {
                credits.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await
    }

    fn credits(&self) -> u32 {
        self.credits.load(Ordering::SeqCst)
    }

    fn consumes(&self) -> usize {
        self.discord.calls_to(Method::Post, CONSUME).len()
    }
}

#[tokio::test(start_paused = true)]
async fn a_purchase_seen_three_times_and_after_a_restart_is_credited_once() {
    let setup = setup();
    setup
        .discord
        .respond_always(Method::Post, CONSUME, MockResponse::no_content());
    let ledger = ConsumableLedger::new(setup.store.clone());
    // The gateway event, the webhook event and a REST listing.
    let purchase = coins(ID, "");
    assert_eq!(
        setup.redeem(&ledger, &purchase).await.unwrap(),
        Redemption::Credited
    );
    assert_eq!(
        setup.redeem(&ledger, &purchase).await.unwrap(),
        Redemption::AlreadyCredited
    );
    let listed = coins(ID, r#","consumed": true"#);
    assert_eq!(
        setup.redeem(&ledger, &listed).await.unwrap(),
        Redemption::AlreadyCredited
    );
    // A new process on the same store.
    let restarted = ConsumableLedger::new(setup.store.clone());
    assert_eq!(
        setup.redeem(&restarted, &purchase).await.unwrap(),
        Redemption::AlreadyCredited
    );
    assert_eq!((setup.credits(), setup.consumes()), (1, 1));
    assert_eq!(
        ledger.status(purchase.id).await.unwrap(),
        Some(LedgerStatus::Consumed)
    );
}

#[tokio::test(start_paused = true)]
async fn concurrent_deliveries_credit_once() {
    let setup = setup();
    setup
        .discord
        .respond_always(Method::Post, CONSUME, MockResponse::no_content());
    let ledger = ConsumableLedger::new(setup.store.clone());
    let purchase = coins(ID, "");
    let (a, b) = tokio::join!(
        setup.redeem(&ledger, &purchase),
        setup.redeem(&ledger, &purchase)
    );
    let outcomes = [a.unwrap(), b.unwrap()];
    // The loser sees the claim (in progress) or the finished credit,
    // depending on how the two interleave.
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == Redemption::Credited)
            .count(),
        1,
        "{outcomes:?}"
    );
    assert_eq!(setup.credits(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_failed_credit_is_retried_by_the_next_delivery() {
    let setup = setup();
    setup
        .discord
        .respond_always(Method::Post, CONSUME, MockResponse::no_content());
    let ledger = ConsumableLedger::new(setup.store.clone());
    let purchase = coins(ID, "");
    let failed = ledger
        .redeem(&setup.http, &purchase, async |_| {
            Err(rda::Error::internal("database down"))
        })
        .await;
    assert!(failed.is_err());
    assert_eq!(ledger.status(purchase.id).await.unwrap(), None);
    assert_eq!(setup.consumes(), 0, "never consumed before the credit");
    assert_eq!(
        setup.redeem(&ledger, &purchase).await.unwrap(),
        Redemption::Credited
    );
    assert_eq!(setup.credits(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_claim_left_by_a_crash_lapses_and_the_purchase_is_credited() {
    let setup = setup();
    setup
        .discord
        .respond_always(Method::Post, CONSUME, MockResponse::no_content());
    let ledger = ConsumableLedger::new(setup.store.clone()).claim_ttl(Duration::from_secs(60));
    let purchase = coins(ID, "");
    // A process claimed the purchase and stopped before crediting it.
    let key = format!("rda:ledger:{}", purchase.id.get());
    let claim = b"crediting".to_vec();
    let ttl = Some(Duration::from_secs(60));
    setup
        .store
        .kv()
        .put(&key, claim, ttl, Expect::Absent)
        .await
        .unwrap();
    assert_eq!(
        setup.redeem(&ledger, &purchase).await.unwrap(),
        Redemption::InProgress
    );
    setup.clock.advance(Duration::from_secs(61)).await;
    assert_eq!(
        setup.redeem(&ledger, &purchase).await.unwrap(),
        Redemption::Credited
    );
    assert_eq!(setup.credits(), 1);
}

#[tokio::test(start_paused = true)]
async fn credited_but_not_consumed_is_finished_without_a_second_credit() {
    let setup = setup();
    let ledger = ConsumableLedger::new(setup.store.clone());
    let purchase = coins(ID, "");
    // Consuming fails once: the credit is kept and not repeated.
    setup.discord.respond(
        Method::Post,
        CONSUME,
        MockResponse::error(403, 50001, "Missing Access"),
    );
    assert!(setup.redeem(&ledger, &purchase).await.is_err());
    assert_eq!(
        ledger.status(purchase.id).await.unwrap(),
        Some(LedgerStatus::Credited)
    );
    setup
        .discord
        .respond(Method::Post, CONSUME, MockResponse::no_content());
    assert_eq!(
        setup.redeem(&ledger, &purchase).await.unwrap(),
        Redemption::AlreadyCredited
    );
    assert_eq!((setup.credits(), setup.consumes()), (1, 2));
    assert_eq!(
        ledger.status(purchase.id).await.unwrap(),
        Some(LedgerStatus::Consumed)
    );
    // Consumed on Discord but not recorded: recorded without a request.
    let other = coins(OTHER, "");
    let key = format!("rda:ledger:{}", other.id.get());
    setup
        .store
        .kv()
        .put(&key, b"credited".to_vec(), None, Expect::Absent)
        .await
        .unwrap();
    let consumed = coins(OTHER, r#","consumed": true"#);
    assert_eq!(
        setup.redeem(&ledger, &consumed).await.unwrap(),
        Redemption::AlreadyCredited
    );
    assert_eq!(setup.consumes(), 2);
    assert_eq!(
        ledger.status(other.id).await.unwrap(),
        Some(LedgerStatus::Consumed)
    );
}

#[tokio::test(start_paused = true)]
async fn deleted_or_foreign_consumed_entitlements_are_not_credited() {
    let setup = setup();
    let ledger = ConsumableLedger::new(setup.store.clone());
    let mut refunded = coins(ID, "");
    refunded.deleted = true;
    assert_eq!(
        setup.redeem(&ledger, &refunded).await.unwrap(),
        Redemption::Deleted
    );
    let consumed = coins(ID, r#","consumed": true"#);
    assert_eq!(
        setup.redeem(&ledger, &consumed).await.unwrap(),
        Redemption::ConsumedElsewhere
    );
    assert_eq!((setup.credits(), setup.consumes()), (0, 0));
}

#[tokio::test(start_paused = true)]
async fn a_purchase_refunded_after_its_credit_is_not_consumed_again_and_again() {
    let setup = setup();
    let ledger = ConsumableLedger::new(setup.store.clone());
    let purchase = coins(ID, "");
    // Credited; consuming failed, then Discord deleted the entitlement.
    setup.discord.respond(
        Method::Post,
        CONSUME,
        MockResponse::error(403, 50001, "Missing Access"),
    );
    assert!(setup.redeem(&ledger, &purchase).await.is_err());
    let mut refunded = purchase.clone();
    refunded.deleted = true;
    assert_eq!(
        setup.redeem(&ledger, &refunded).await.unwrap(),
        Redemption::AlreadyCredited
    );
    assert_eq!((setup.credits(), setup.consumes()), (1, 1));
    assert_eq!(
        ledger.status(purchase.id).await.unwrap(),
        Some(LedgerStatus::Consumed)
    );
    // An older payload that does not say deleted: Discord answers
    // Unknown Entitlement (10029), which finishes the purchase as well.
    let other = coins(OTHER, "");
    let key = format!("rda:ledger:{}", other.id.get());
    setup
        .store
        .kv()
        .put(&key, b"credited".to_vec(), None, Expect::Absent)
        .await
        .unwrap();
    setup.discord.respond(
        Method::Post,
        CONSUME,
        MockResponse::error(404, 10029, "Unknown Entitlement"),
    );
    assert_eq!(
        setup.redeem(&ledger, &other).await.unwrap(),
        Redemption::AlreadyCredited
    );
    assert_eq!(
        ledger.status(other.id).await.unwrap(),
        Some(LedgerStatus::Consumed)
    );
    assert_eq!(
        setup.redeem(&ledger, &other).await.unwrap(),
        Redemption::AlreadyCredited
    );
    assert_eq!(setup.consumes(), 2, "no request once recorded");
}

#[tokio::test(start_paused = true)]
async fn a_stream_change_met_by_a_running_credit_stays_undelivered() {
    use rda::monetization::{EntitlementChange, EntitlementEvents, EntitlementSource};

    let setup = setup();
    setup
        .discord
        .respond_always(Method::Post, CONSUME, MockResponse::no_content());
    let ledger = ConsumableLedger::new(setup.store.clone());
    let credits = Arc::clone(&setup.credits);
    let events = EntitlementEvents::new(setup.store.clone())
        .http(setup.http.clone())
        .on(move |event| {
            let (ledger, credits) = (ledger.clone(), Arc::clone(&credits));
            async move {
                ledger
                    .redeem_event(&event, async |_| {
                        credits.fetch_add(1, Ordering::SeqCst);
                        Ok(())
                    })
                    .await
                    .map(drop)
            }
        });
    let purchase = coins(ID, "");
    // An interaction carrying the same purchase holds the claim.
    let key = format!("rda:ledger:{}", purchase.id.get());
    let kv = setup.store.kv();
    let ttl = Some(Duration::from_secs(60));
    kv.put(&key, b"crediting".to_vec(), ttl, Expect::Absent)
        .await
        .unwrap();
    let created = EntitlementChange::Created;
    let error = events
        .deliver(created, purchase.clone(), EntitlementSource::Gateway)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("another delivery"), "{error}");
    // Its credit failed: the claim is gone. The change was not marked
    // delivered, so the next copy (here a webhook event; reconciliation
    // in general) credits the purchase.
    kv.delete(&key, Expect::Any).await.unwrap();
    assert!(
        events
            .deliver(created, purchase.clone(), EntitlementSource::Webhook)
            .await
            .unwrap()
    );
    assert_eq!((setup.credits(), setup.consumes()), (1, 1));
}

/// Two processes on one Postgres database: concurrent deliveries of a
/// purchase credit it once. Runs only when `RDA_TEST_POSTGRES_URL` names
/// a Postgres database.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn processes_sharing_postgres_credit_a_purchase_once() {
    let Ok(url) = std::env::var("RDA_TEST_POSTGRES_URL") else {
        return;
    };
    let setup = setup();
    setup
        .discord
        .respond_always(Method::Post, CONSUME, MockResponse::no_content());
    let clock: Arc<dyn rda_base::time::Clock> = Arc::new(rda_rt::tokio::RealClock::new());
    let connect = || async {
        let store = rda_postgres::PostgresStore::builder(&url)
            .schema("rda_test_ledger")
            .connect()
            .await
            .unwrap();
        Store::from_postgres(store, Arc::clone(&clock))
    };
    let (one, two) = (
        ConsumableLedger::new(connect().await),
        ConsumableLedger::new(connect().await),
    );
    // A new purchase on every run, so earlier runs do not interfere.
    let id = ID + u64::try_from(clock.wall().as_unix_millis()).unwrap() % 1_000_000_000;
    let purchase = coins(id, "");
    let (a, b) = tokio::join!(setup.redeem(&one, &purchase), setup.redeem(&two, &purchase));
    let outcomes = [a.unwrap(), b.unwrap()];
    assert_eq!(
        outcomes
            .iter()
            .filter(|outcome| **outcome == Redemption::Credited)
            .count(),
        1,
        "{outcomes:?}"
    );
    let restarted = ConsumableLedger::new(connect().await);
    assert_eq!(
        setup.redeem(&restarted, &purchase).await.unwrap(),
        Redemption::AlreadyCredited
    );
    assert_eq!(setup.credits(), 1);
    assert_eq!(
        two.status(purchase.id).await.unwrap(),
        Some(LedgerStatus::Consumed)
    );
}
