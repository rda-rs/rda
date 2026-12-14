//! The entitlement stream: changes from the gateway, webhook events and
//! reconciliation reach the handlers once.
#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]

use std::sync::{Arc, Mutex};

use rda::monetization::{DELIVERY_CLAIM, EntitlementChange, EntitlementEvents, EntitlementSource};
use rda::store::Store;
use rda_base::time::{Clock as _, Wall};
use rda_http::client::Http;
use rda_model::json::FromJson as _;
use rda_model::monetization::Entitlement;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::MockDiscord;

use EntitlementChange::{Created, Deleted, Updated};
use EntitlementSource::{Gateway, Webhook};

type Log = Arc<Mutex<Vec<(EntitlementChange, EntitlementSource)>>>;

fn http(clock: &TestClock) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(MockDiscord::new().transport())
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    http
}

/// A stream on `store` recording what reaches its handler, failing while
/// `fail` is set.
fn stream(store: &Store, http: &Http, log: &Log, fail: Arc<Mutex<bool>>) -> EntitlementEvents {
    let log = Arc::clone(log);
    EntitlementEvents::new(store.clone())
        .http(http.clone())
        .on(move |event| {
            let (log, fail) = (Arc::clone(&log), Arc::clone(&fail));
            async move {
                if *fail.lock().unwrap() {
                    return Err(rda::Error::internal("handler down"));
                }
                log.lock().unwrap().push((event.change, event.source));
                Ok(())
            }
        })
}

// discord: developers/resources/entitlement.mdx, "Entitlement Object"
fn subscription(fields: &str) -> Entitlement {
    let mut json = format!(
        r#"{{"id": "1019653849998299136", "sku_id": "9", "application_id": "7",
        "user_id": "2", "type": 8, "deleted": false,
        "starts_at": "2026-12-01T00:00:00+00:00"{fields}}}"#
    )
    .into_bytes();
    Entitlement::from_json(&mut json).unwrap()
}

const CANCELLED: &str = r#","ends_at": "2027-01-01T00:00:00+00:00""#;

struct Setup {
    clock: TestClock,
    store: Store,
    http: Http,
    log: Log,
    fail: Arc<Mutex<bool>>,
}

fn setup() -> Setup {
    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    Setup {
        store: Store::memory(Arc::new(clock.clone())),
        http: http(&clock),
        clock,
        log: Log::default(),
        fail: Arc::default(),
    }
}

impl Setup {
    fn stream(&self) -> EntitlementEvents {
        stream(&self.store, &self.http, &self.log, Arc::clone(&self.fail))
    }

    fn log(&self) -> Vec<(EntitlementChange, EntitlementSource)> {
        self.log.lock().unwrap().clone()
    }
}

#[tokio::test(start_paused = true)]
async fn a_change_from_the_gateway_and_a_webhook_is_delivered_once() {
    let setup = setup();
    let events = setup.stream();
    assert!(
        events
            .deliver(Created, subscription(""), Gateway)
            .await
            .unwrap()
    );
    assert!(
        !events
            .deliver(Created, subscription(""), Webhook)
            .await
            .unwrap()
    );
    // A cancellation sets the end date: a new state.
    assert!(
        events
            .deliver(Updated, subscription(CANCELLED), Webhook)
            .await
            .unwrap()
    );
    assert!(
        !events
            .deliver(Updated, subscription(CANCELLED), Gateway)
            .await
            .unwrap()
    );
    assert_eq!(setup.log(), [(Created, Gateway), (Updated, Webhook)]);
    assert_eq!(events.duplicates(), 2);
    // Another process, or this one after a restart, sharing the store.
    let restarted = setup.stream();
    assert!(
        !restarted
            .deliver(Updated, subscription(CANCELLED), Gateway)
            .await
            .unwrap()
    );
}

#[tokio::test(start_paused = true)]
async fn changes_arriving_out_of_order_are_dropped_as_stale() {
    let setup = setup();
    let events = setup.stream();
    // The webhook's create arrives after the gateway's update.
    assert!(
        events
            .deliver(Updated, subscription(CANCELLED), Gateway)
            .await
            .unwrap()
    );
    assert!(
        !events
            .deliver(Created, subscription(""), Webhook)
            .await
            .unwrap()
    );
    // Nothing comes after a delete.
    assert!(
        events
            .deliver(Deleted, subscription(CANCELLED), Gateway)
            .await
            .unwrap()
    );
    assert!(
        !events
            .deliver(Updated, subscription(""), Webhook)
            .await
            .unwrap()
    );
    assert_eq!(setup.log(), [(Updated, Gateway), (Deleted, Gateway)]);
}

#[tokio::test(start_paused = true)]
async fn a_failed_delivery_is_delivered_again() {
    let setup = setup();
    let events = setup.stream();
    *setup.fail.lock().unwrap() = true;
    assert!(
        events
            .deliver(Created, subscription(""), Gateway)
            .await
            .is_err()
    );
    *setup.fail.lock().unwrap() = false;
    assert!(
        events
            .deliver(Created, subscription(""), Webhook)
            .await
            .unwrap()
    );
    assert_eq!(setup.log(), [(Created, Webhook)]);
}

#[tokio::test(start_paused = true)]
async fn a_delivery_interrupted_by_a_crash_is_delivered_again_after_the_claim() {
    let setup = setup();
    let events = setup.stream();
    // A process claimed the change and stopped while its handlers ran.
    let state = format!(
        "1796083200000/-/-- {}\n",
        setup.clock.wall().as_unix_millis()
    );
    let key = "rda:entitlement:1019653849998299136";
    let kv = setup.store.kv();
    kv.put(key, state.into_bytes(), None, rda_store::Expect::Absent)
        .await
        .unwrap();
    assert!(
        !events
            .deliver(Created, subscription(""), Webhook)
            .await
            .unwrap()
    );
    setup.clock.advance(DELIVERY_CLAIM).await;
    assert!(
        events
            .deliver(Created, subscription(""), Webhook)
            .await
            .unwrap()
    );
    assert_eq!(setup.log(), [(Created, Webhook)]);
}

#[tokio::test(start_paused = true)]
async fn a_stream_without_a_rest_client_says_how_to_give_it_one() {
    let setup = setup();
    let events = EntitlementEvents::new(setup.store.clone());
    let error = events
        .deliver(Created, subscription(""), Webhook)
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("EntitlementEvents::http"),
        "{error}"
    );
}
