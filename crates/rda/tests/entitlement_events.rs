//! The entitlement stream: changes from the gateway, webhook events and
//! reconciliation reach the handlers once.
#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]

use std::sync::{Arc, Mutex};

use rda::monetization::{DELIVERY_CLAIM, EntitlementChange, EntitlementEvents, EntitlementSource};
use rda::store::Store;
use rda_base::metrics::{self, Registry};
use rda_base::time::{Clock as _, Wall};
use rda_http::client::Http;
use rda_model::json::FromJson as _;
use rda_model::monetization::Entitlement;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

use EntitlementChange::{Created, Deleted, Updated};
use EntitlementSource::{Gateway, Webhook};

type Log = Arc<Mutex<Vec<(EntitlementChange, EntitlementSource)>>>;

fn http(clock: &TestClock, discord: &MockDiscord) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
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
    discord: MockDiscord,
    clock: TestClock,
    store: Store,
    http: Http,
    log: Log,
    fail: Arc<Mutex<bool>>,
}

fn setup() -> Setup {
    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let discord = MockDiscord::new();
    Setup {
        store: Store::in_memory_with_clock(Arc::new(clock.clone())),
        http: http(&clock, &discord),
        discord,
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
    let registry = Arc::new(Registry::new());
    assert!(setup.http.attach_metrics(registry.clone()));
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
    assert_eq!(
        registry.value(metrics::ENTITLEMENT_DUPLICATES_TOTAL, &[]),
        Some(2.0)
    );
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

const LIST: &str = "/applications/{application_id}/entitlements";

fn application() -> rda_model::id::ApplicationId {
    rda_model::id::ApplicationId::new(7).unwrap()
}

/// Discord's listing: `known` as the gateway delivered it, `renewed`
/// with a new end date no event reported, `bought` while the bot was
/// offline and `refunded` before the bot saw it.
fn listing() -> String {
    let entry = |id: u64, fields: &str| {
        format!(
            r#"{{"id": "{id}", "sku_id": "9", "application_id": "7", "user_id": "2",
            "type": 8, "starts_at": "2026-12-01T00:00:00+00:00"{fields}}}"#
        )
    };
    format!(
        "[{}, {}, {}, {}]",
        entry(1_019_653_849_998_299_136, r#","deleted": false"#),
        entry(
            1_019_653_849_998_299_137,
            r#","deleted": false, "ends_at": "2027-02-01T00:00:00+00:00""#
        ),
        entry(1_019_653_849_998_299_138, r#","deleted": false"#),
        entry(1_019_653_849_998_299_139, r#","deleted": true"#),
    )
}

#[tokio::test(start_paused = true)]
async fn reconciliation_delivers_only_what_no_event_reported() {
    let setup = setup();
    let registry = Arc::new(Registry::new());
    assert!(setup.http.attach_metrics(registry.clone()));
    let events = setup.stream();
    let mut earlier = subscription("");
    earlier.id = rda_model::id::EntitlementId::new(1_019_653_849_998_299_137).unwrap();
    assert!(
        events
            .deliver(Created, subscription(""), Gateway)
            .await
            .unwrap()
    );
    assert!(events.deliver(Created, earlier, Gateway).await.unwrap());
    setup.discord.respond_always(
        rda_http::route::Method::Get,
        LIST,
        MockResponse::json(200, listing()),
    );

    let report = events.reconcile(application()).await.unwrap();
    assert_eq!((report.listed, report.delivered, report.failed), (4, 2, 0));
    use EntitlementSource::Reconciliation;
    assert_eq!(
        setup.log(),
        [
            (Created, Gateway),
            (Created, Gateway),
            (Updated, Reconciliation),
            (Created, Reconciliation)
        ]
    );
    let call = &setup.discord.calls_to(rda_http::route::Method::Get, LIST)[0];
    assert!(
        call.path_and_query.contains("exclude_ended=true"),
        "{}",
        call.path_and_query
    );
    assert!(
        call.path_and_query.contains("exclude_deleted=false"),
        "{}",
        call.path_and_query
    );
    // A second pass finds nothing new and counts no duplicates.
    let again = events.reconcile(application()).await.unwrap();
    assert_eq!(again.delivered, 0);
    assert_eq!((events.reconciled(), events.duplicates()), (2, 0));
    assert_eq!(
        registry.value(metrics::ENTITLEMENT_RECONCILED_TOTAL, &[]),
        Some(2.0)
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_reconciled_change_is_tried_again_by_the_next_pass() {
    let setup = setup();
    let events = setup.stream();
    setup.discord.respond_always(
        rda_http::route::Method::Get,
        LIST,
        MockResponse::json(200, listing()),
    );
    *setup.fail.lock().unwrap() = true;
    let failed = events.reconcile(application()).await.unwrap();
    assert_eq!((failed.delivered, failed.failed), (0, 3));
    *setup.fail.lock().unwrap() = false;
    let report = events.reconcile(application()).await.unwrap();
    assert_eq!(report.delivered, 3);
}

/// Stores the claim that a process left when it stopped while the handlers
/// ran for `state`, after the lines `before`.
async fn leave_claim(setup: &Setup, before: &str, state: &str) {
    let claimed_at = setup.clock.wall().as_unix_millis();
    let states = format!("{before}{state} {claimed_at}\n");
    let key = "rda:entitlement:1019653849998299136";
    let kv = setup.store.kv();
    kv.put(key, states.into_bytes(), None, rda_store::Expect::Any)
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_purchase_whose_delivery_crashed_is_reconciled_as_created() {
    use rda_http::route::Method::Get;
    // Also when it changed since.
    for fields in ["", CANCELLED] {
        let setup = setup();
        let events = setup.stream();
        leave_claim(&setup, "", "1796083200000/-/--").await;
        setup
            .discord
            .respond_always(Get, LIST, MockResponse::json(200, "[]"));
        let list_it = || {
            let page = format!("[{}]", entry("1019653849998299136", fields));
            setup
                .discord
                .respond(Get, LIST, MockResponse::json(200, page));
        };
        // The other process may still be at it.
        list_it();
        let early = events.reconcile(application()).await.unwrap();
        assert_eq!((early.listed, early.delivered), (1, 0), "{fields}");
        setup.clock.advance(DELIVERY_CLAIM).await;
        list_it();
        let late = events.reconcile(application()).await.unwrap();
        assert_eq!((late.listed, late.delivered), (1, 1), "{fields}");
        // Handlers that credit a purchase look for this change only.
        assert_eq!(
            setup.log(),
            [(Created, EntitlementSource::Reconciliation)],
            "{fields}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn an_end_that_another_delivery_holds_is_looked_at_again() {
    use rda_http::route::Method::Get;
    let setup = setup();
    let events = setup.stream();
    let page = format!("[{}]", entry("1019653849998299136", ""));
    setup
        .discord
        .respond_always(Get, LIST, MockResponse::json(200, "[]"));
    setup
        .discord
        .respond(Get, LIST, MockResponse::json(200, page));
    setup.discord.respond_always(
        Get,
        GET,
        MockResponse::json(200, entry("1019653849998299136", CANCELLED)),
    );
    assert_eq!(events.reconcile(application()).await.unwrap().delivered, 1);
    // The event of the end arrived, and its process stopped meanwhile.
    leave_claim(
        &setup,
        "1796083200000/-/-- done\n",
        "1796083200000/1798761600000/--",
    )
    .await;
    let early = events.reconcile(application()).await.unwrap();
    assert_eq!((early.vanished, early.delivered), (1, 0));
    setup.clock.advance(DELIVERY_CLAIM).await;
    let late = events.reconcile(application()).await.unwrap();
    assert_eq!((late.vanished, late.delivered), (1, 1));
    let after = events.reconcile(application()).await.unwrap();
    assert_eq!(after.vanished, 0, "delivered, so not looked at again");
    use EntitlementSource::Reconciliation;
    assert_eq!(
        setup.log(),
        [(Created, Reconciliation), (Updated, Reconciliation)]
    );
}

/// The entitlement `id` as Discord lists it.
fn entry(id: &str, fields: &str) -> String {
    format!(
        r#"{{"id": "{id}", "sku_id": "9", "application_id": "7", "user_id": "2", "type": 8,
        "deleted": false, "starts_at": "2026-12-01T00:00:00+00:00"{fields}}}"#
    )
}

#[tokio::test(start_paused = true)]
async fn processes_sharing_a_store_take_turns_to_reconcile() {
    let setup = setup();
    setup.discord.respond_always(
        rda_http::route::Method::Get,
        LIST,
        MockResponse::json(200, "[]"),
    );
    let hour = rda::monetization::DEFAULT_RECONCILE_INTERVAL;
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let mut tasks = Vec::new();
    for _ in 0..2 {
        let events = setup.stream();
        let mut stopped = stopped.clone();
        tasks.push(tokio::spawn(async move {
            events
                .run_reconciliation(application(), hour, async move {
                    let _ = stopped.wait_for(|stop| *stop).await;
                })
                .await;
        }));
    }
    let passes = || {
        setup
            .discord
            .calls_to(rda_http::route::Method::Get, LIST)
            .len()
    };
    setup.discord.wait_for_calls(1).await;
    setup.clock.advance(hour / 2).await;
    assert_eq!(passes(), 1, "one process ran the first pass");
    setup.clock.advance(hour / 2).await;
    setup.discord.wait_for_calls(2).await;
    setup.clock.advance(hour / 4).await;
    assert_eq!(passes(), 2);
    stop.send(true).unwrap();
    for task in tasks {
        task.await.unwrap();
    }
}

/// The data of the docs' webhook event examples: no `starts_at` or
/// `ends_at`.
// discord: developers/events/webhook-events.mdx, "Entitlement Create
// Example" and "Entitlement Update Example".
fn webhook_payload() -> Entitlement {
    let mut json = br#"{"application_id": "1234560123453231555", "consumed": false,
        "deleted": false, "gift_code_flags": 0, "id": "1234505980407808808",
        "promotion_id": null, "sku_id": "123489045643835123", "type": 4,
        "user_id": "111178765189277770"}"#
        .to_vec();
    Entitlement::from_json(&mut json).unwrap()
}

/// The same entitlement as the gateway reports it, with its times.
fn gateway_payload(fields: &str) -> Entitlement {
    let mut json = format!(
        r#"{{"application_id": "1234560123453231555", "consumed": false,
        "deleted": false, "id": "1234505980407808808", "sku_id": "123489045643835123",
        "type": 4, "user_id": "111178765189277770",
        "starts_at": "2024-10-18T18:41:21.109604+00:00"{fields}}}"#
    )
    .into_bytes();
    Entitlement::from_json(&mut json).unwrap()
}

const ENDED: &str = r#","ends_at": "2024-11-18T18:41:21.109604+00:00""#;

#[tokio::test(start_paused = true)]
async fn webhook_copies_without_times_are_duplicates_in_either_order() {
    let setup = setup();
    let events = setup.stream();
    // The gateway first.
    assert!(
        events
            .deliver(Created, gateway_payload(""), Gateway)
            .await
            .unwrap()
    );
    assert!(
        !events
            .deliver(Created, webhook_payload(), Webhook)
            .await
            .unwrap()
    );
    // The subscription ends: the webhook's update may come before or
    // after the gateway's.
    assert!(
        !events
            .deliver(Updated, webhook_payload(), Webhook)
            .await
            .unwrap()
    );
    assert!(
        events
            .deliver(Updated, gateway_payload(ENDED), Gateway)
            .await
            .unwrap()
    );
    assert!(
        !events
            .deliver(Updated, webhook_payload(), Webhook)
            .await
            .unwrap()
    );
    assert_eq!(setup.log(), [(Created, Gateway), (Updated, Gateway)]);

    // The webhook first, on another entitlement's store.
    let setup = self::setup();
    let events = setup.stream();
    assert!(
        events
            .deliver(Created, webhook_payload(), Webhook)
            .await
            .unwrap()
    );
    assert!(
        !events
            .deliver(Created, gateway_payload(""), Gateway)
            .await
            .unwrap()
    );
    assert!(
        events
            .deliver(Updated, gateway_payload(ENDED), Gateway)
            .await
            .unwrap()
    );
    assert_eq!(setup.log(), [(Created, Webhook), (Updated, Gateway)]);
}

#[tokio::test(start_paused = true)]
async fn a_delivery_that_outlived_its_claim_leaves_the_new_claim_alone() {
    let setup = setup();
    let key = "rda:entitlement:1019653849998299136";
    let (store, clock) = (setup.store.clone(), setup.clock.clone());
    // The handler runs past the claim; meanwhile another delivery takes
    // the change over (its claim is written as it would write it), and
    // then this handler fails.
    let events = EntitlementEvents::new(setup.store.clone())
        .http(setup.http.clone())
        .on(move |_event| {
            let (store, clock) = (store.clone(), clock.clone());
            async move {
                clock.advance(DELIVERY_CLAIM).await;
                let taken = format!("1796083200000/-/-- {}\n", clock.wall().as_unix_millis());
                let kv = store.kv();
                kv.put(key, taken.into_bytes(), None, rda_store::Expect::Any)
                    .await
                    .unwrap();
                Err(rda::Error::internal("handler down"))
            }
        });
    assert!(
        events
            .deliver(Created, subscription(""), Gateway)
            .await
            .is_err()
    );
    let left = setup.store.kv().get(key).await.unwrap().unwrap();
    let text = String::from_utf8(left.value).unwrap();
    assert!(
        text.starts_with("1796083200000/-/-- ") && !text.contains("done"),
        "the other delivery's claim stays: {text}"
    );
}

const GET: &str = "/applications/{application_id}/entitlements/{entitlement_id}";

#[tokio::test(start_paused = true)]
async fn a_subscription_end_no_event_reported_is_found_by_its_absence() {
    let setup = setup();
    let events = setup.stream();
    let listed = |fields: &str| {
        format!(
            r#"[{{"id": "1019653849998299136", "sku_id": "9", "application_id": "7",
            "user_id": "2", "type": 8, "deleted": false,
            "starts_at": "2026-12-01T00:00:00+00:00"{fields}}}]"#
        )
    };
    use rda_http::route::Method::Get;
    // The pager reads until an empty page.
    setup
        .discord
        .respond_always(Get, LIST, MockResponse::json(200, "[]"));
    setup
        .discord
        .respond(Get, LIST, MockResponse::json(200, listed("")));
    let first = events.reconcile(application()).await.unwrap();
    assert_eq!((first.delivered, first.vanished), (1, 0));
    // The subscription ended; its ENTITLEMENT_UPDATE was missed, and the
    // listing (without ended entitlements) no longer has it.
    let ended = listed(CANCELLED);
    setup.discord.respond(
        Get,
        GET,
        MockResponse::json(200, ended[1..ended.len() - 1].to_owned()),
    );
    let second = events.reconcile(application()).await.unwrap();
    assert_eq!((second.delivered, second.vanished), (1, 1));
    use EntitlementSource::Reconciliation;
    assert_eq!(
        setup.log(),
        [(Created, Reconciliation), (Updated, Reconciliation)]
    );
    // Reported once: the next pass no longer looks for it.
    let third = events.reconcile(application()).await.unwrap();
    assert_eq!((third.delivered, third.vanished), (0, 0));
    assert_eq!(setup.discord.calls_to(Get, GET).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn reconciliation_is_on_by_default() {
    let setup = setup();
    let events = EntitlementEvents::new(setup.store.clone());
    assert_eq!(
        events.reconcile_interval(),
        Some(rda::monetization::DEFAULT_RECONCILE_INTERVAL)
    );
    let minute = std::time::Duration::from_secs(60);
    let events = events.reconcile_every(minute);
    assert_eq!(events.reconcile_interval(), Some(minute));
    let events = events.reconcile_every(std::time::Duration::ZERO);
    let second = std::time::Duration::from_secs(1);
    assert_eq!(events.reconcile_interval(), Some(second), "not without end");
    assert_eq!(events.no_reconciliation().reconcile_interval(), None);
}

#[tokio::test(start_paused = true)]
async fn a_delivery_before_the_rest_client_waits_for_it() {
    let setup = setup();
    let log = Arc::clone(&setup.log);
    let events = EntitlementEvents::new(setup.store.clone()).on(move |event| {
        let log = Arc::clone(&log);
        async move {
            log.lock().unwrap().push((event.change, event.source));
            Ok(())
        }
    });
    let early = events.clone();
    let delivery =
        tokio::spawn(async move { early.deliver(Created, subscription(""), Webhook).await });
    setup
        .clock
        .advance(std::time::Duration::from_secs(30))
        .await;
    assert!(!delivery.is_finished());
    let _attached = events.http(setup.http.clone());
    assert!(delivery.await.unwrap().unwrap());
    assert_eq!(setup.log(), [(Created, Webhook)]);
}
