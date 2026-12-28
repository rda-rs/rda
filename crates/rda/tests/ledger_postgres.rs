//! The consumable ledger on a Postgres store: the credit and its record
//! commit in one transaction. Runs only when `RDA_TEST_POSTGRES_URL` names
//! a Postgres database; each test works in a schema of its own.
#![cfg(all(feature = "gateway", feature = "postgres", not(target_arch = "wasm32")))]
// Unique schema names across runs need the system time, and the credits
// wait in real time.
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::time::Duration;

use rda::monetization::{ConsumableLedger, EntitlementEvents, LedgerStatus, Redemption};
use rda::postgres::PostgresStore;
use rda::store::Store;
use rda_base::time::Clock;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::json::FromJson as _;
use rda_model::monetization::Entitlement;
use rda_model::secret::Token;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const ID: u64 = 1_019_653_849_998_299_136;
const USER: u64 = 2;
const CONSUME: &str = "/applications/{application_id}/entitlements/{entitlement_id}/consume";
const GET: &str = "/applications/{application_id}/entitlements/{entitlement_id}";
const LIST: &str = "/applications/{application_id}/entitlements";

// discord: developers/resources/entitlement.mdx, "Entitlement Object"
fn coins(fields: &str) -> Entitlement {
    let mut json = format!(
        r#"{{"id": "{ID}", "sku_id": "9", "application_id": "7",
        "user_id": "{USER}", "type": 1, "deleted": false{fields}}}"#
    )
    .into_bytes();
    Entitlement::from_json(&mut json).unwrap()
}

struct Setup {
    url: String,
    schema: String,
    discord: MockDiscord,
    http: Http,
    clock: Arc<dyn Clock>,
}

/// A mock Discord and a fresh schema, or `None` without a test database.
fn setup(test: &str) -> Option<Setup> {
    let url = std::env::var("RDA_TEST_POSTGRES_URL").ok()?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let discord = MockDiscord::new();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&runtime, Arc::clone(&clock))
        .unwrap();
    Some(Setup {
        url,
        schema: format!("rda_test_cledger_{test}_{nanos}"),
        discord,
        http,
        clock,
    })
}

impl Setup {
    /// A ledger as a separate process would have it.
    async fn ledger(&self) -> ConsumableLedger {
        let store = PostgresStore::builder(&self.url)
            .schema(&self.schema)
            .connect()
            .await
            .unwrap();
        ConsumableLedger::new(Store::from_postgres(store))
    }

    /// Redeems by adding 100 coins in the ledger's transaction, after a
    /// pause in which another delivery can run into it.
    async fn redeem(
        &self,
        ledger: &ConsumableLedger,
        entitlement: &Entitlement,
    ) -> rda::Result<Redemption> {
        ledger
            .redeem_transactional(&self.http, entitlement, async |entitlement, credit| {
                credit.add_balance(USER, "coins", 100).await?;
                tokio::time::sleep(Duration::from_millis(30)).await;
                let _ = entitlement;
                Ok(())
            })
            .await
    }

    async fn balance(&self, ledger: &ConsumableLedger) -> i64 {
        ledger
            .postgres()
            .unwrap()
            .balance(USER, "coins")
            .await
            .unwrap()
    }

    fn consumes(&self) -> usize {
        self.discord.calls_to(Method::Post, CONSUME).len()
    }

    async fn drop_schema(&self) {
        let (client, connection) = tokio_postgres::connect(&self.url, tokio_postgres::NoTls)
            .await
            .unwrap();
        tokio::spawn(connection);
        client
            .batch_execute(&format!("DROP SCHEMA \"{}\" CASCADE", self.schema))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn two_workers_credit_a_purchase_once() {
    let Some(setup) = setup("race") else { return };
    setup
        .discord
        .respond_always(Method::Post, CONSUME, MockResponse::no_content());
    let (one, two) = (setup.ledger().await, setup.ledger().await);
    let purchase = coins("");
    let (a, b) = tokio::join!(setup.redeem(&one, &purchase), setup.redeem(&two, &purchase));
    let mut outcomes = [a.unwrap(), b.unwrap()];
    outcomes.sort_by_key(|outcome| *outcome != Redemption::Credited);
    assert_eq!(outcomes[0], Redemption::Credited, "{outcomes:?}");
    assert!(
        matches!(
            outcomes[1],
            Redemption::InProgress | Redemption::AlreadyCredited
        ),
        "{outcomes:?}"
    );
    // Every later sighting, by either worker, credits nothing.
    for ledger in [&one, &two] {
        assert_eq!(
            setup.redeem(ledger, &purchase).await.unwrap(),
            Redemption::AlreadyCredited
        );
    }
    assert_eq!(setup.balance(&one).await, 100);
    assert_eq!(setup.consumes(), 1);
    assert_eq!(
        two.status(purchase.id).await.unwrap(),
        Some(LedgerStatus::Consumed)
    );
    setup.drop_schema().await;
}

#[tokio::test]
async fn a_crash_between_the_steps_never_credits_twice() {
    let Some(setup) = setup("crash") else { return };
    let ledger = setup.ledger().await;
    let purchase = coins("");

    // The process stops in the middle of the credit: the redeem future is
    // dropped after the balance was added, before the commit.
    let cut = tokio::time::timeout(
        Duration::from_millis(200),
        ledger.redeem_transactional(&setup.http, &purchase, async |_, credit| {
            credit.add_balance(USER, "coins", 100).await?;
            std::future::pending::<()>().await;
            Ok(())
        }),
    )
    .await;
    assert!(cut.is_err());
    assert_eq!(ledger.status(purchase.id).await.unwrap(), None);
    assert_eq!(setup.balance(&ledger).await, 0);
    assert_eq!(setup.consumes(), 0, "never consumed before the commit");

    // The next process credits; it stops after the commit, before the
    // consume went through.
    setup.discord.respond(
        Method::Post,
        CONSUME,
        MockResponse::error(403, 50001, "Missing Access"),
    );
    let restarted = setup.ledger().await;
    let mut outcome = setup.redeem(&restarted, &purchase).await;
    // The lock of the dropped connection may outlive it by a moment.
    for _ in 0..100 {
        if !matches!(outcome, Ok(Redemption::InProgress)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        outcome = setup.redeem(&restarted, &purchase).await;
    }
    assert!(outcome.is_err(), "{outcome:?}");
    assert_eq!(
        restarted.status(purchase.id).await.unwrap(),
        Some(LedgerStatus::Credited)
    );
    assert_eq!(setup.balance(&restarted).await, 100);

    // Reconciliation finishes it: Discord still lists it unconsumed.
    let listed = format!(
        r#"{{"id": "{ID}", "sku_id": "9", "application_id": "7", "user_id": "{USER}",
        "type": 1, "deleted": false, "consumed": false}}"#
    );
    setup.discord.respond_always(
        Method::Get,
        LIST,
        MockResponse::json(200, format!("[{listed}]")),
    );
    setup
        .discord
        .respond_always(Method::Get, GET, MockResponse::json(200, listed));
    setup
        .discord
        .respond_always(Method::Post, CONSUME, MockResponse::no_content());
    let events = EntitlementEvents::new(Store::in_memory_with_clock(Arc::clone(&setup.clock)))
        .http(setup.http.clone())
        .finish_ledger(restarted.clone());
    let application = rda_model::id::ApplicationId::new(7).unwrap();
    let finished = events.reconcile(application).await.unwrap().ledger;
    assert_eq!(
        (finished.checked, finished.finished, finished.failed),
        (1, 1, 0)
    );
    assert_eq!(
        restarted.status(purchase.id).await.unwrap(),
        Some(LedgerStatus::Consumed)
    );
    let again = restarted.finish_pending(&setup.http).await.unwrap();
    assert_eq!(again.checked, 0);

    // Every later sighting credits nothing.
    assert_eq!(
        setup.redeem(&ledger, &purchase).await.unwrap(),
        Redemption::AlreadyCredited
    );
    assert_eq!(setup.balance(&ledger).await, 100);
    setup.drop_schema().await;
}

#[tokio::test]
async fn refunds_and_foreign_consumes_are_not_credited() {
    let Some(setup) = setup("skip") else { return };
    let ledger = setup.ledger().await;
    let mut refunded = coins("");
    refunded.deleted = true;
    assert_eq!(
        setup.redeem(&ledger, &refunded).await.unwrap(),
        Redemption::Deleted
    );
    assert_eq!(
        setup
            .redeem(&ledger, &coins(r#","consumed": true"#))
            .await
            .unwrap(),
        Redemption::ConsumedElsewhere
    );
    assert_eq!(ledger.status(refunded.id).await.unwrap(), None);
    assert_eq!(setup.balance(&ledger).await, 0);

    // A credit that fails rolls back; the plain `redeem` works too.
    let failed = ledger
        .redeem_transactional(&setup.http, &coins(""), async |_, credit| {
            credit.add_balance(USER, "coins", 100).await?;
            Err(rda::Error::internal("refused"))
        })
        .await;
    assert!(failed.is_err());
    assert_eq!(setup.balance(&ledger).await, 0);
    setup
        .discord
        .respond_always(Method::Post, CONSUME, MockResponse::no_content());
    let plain = ledger
        .redeem(&setup.http, &coins(""), async |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(plain, Redemption::Credited);

    // A ledger on another store has no transactional variant.
    let memory = ConsumableLedger::new(Store::in_memory_with_clock(Arc::clone(&setup.clock)));
    assert!(memory.postgres().is_none());
    assert!(
        memory
            .redeem_transactional(&setup.http, &coins(""), async |_, _| Ok(()))
            .await
            .is_err()
    );
    let events = EntitlementEvents::new(Store::in_memory_with_clock(Arc::clone(&setup.clock)))
        .finish_ledger(memory.clone());
    let _ = events;
    assert_eq!(
        memory.finish_pending(&setup.http).await.unwrap(),
        Default::default()
    );
    setup.drop_schema().await;
}
