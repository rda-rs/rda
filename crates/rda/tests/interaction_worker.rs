//! `interaction::InteractionWorker` with frames as a shard would send them.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rda::__private::{InteractionWorker, WorkerConfig};
use rda::interaction::IncomingInteraction;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};
use rda_gateway::shard::interaction::{InteractionFrame, channel};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::interaction::InteractionType;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";

fn frame(clock: &dyn Clock, data: &str) -> InteractionFrame {
    let frame = format!(r#"{{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{data}}}"#);
    InteractionFrame::new(0, Bytes::from(frame), clock.mono(), None)
}

fn worker(
    discord: &MockDiscord,
    handler: impl Fn(IncomingInteraction) -> BoxFuture<'static, ()> + Send + Sync + 'static,
) -> (InteractionWorker, Arc<dyn Clock>) {
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let worker = InteractionWorker::new(
        http,
        handler,
        Arc::clone(&clock),
        tracker,
        WorkerConfig::default(),
    );
    (worker, clock)
}

const COMMAND: &str = r#"{"id":"7","application_id":"3","type":2,"token":"tok","guild_id":"5",
    "channel_id":"6","data":{"id":"1","name":"ping","type":1},"version":1}"#;

#[tokio::test(start_paused = true)]
async fn a_command_reaches_the_handler_with_its_core_and_a_slow_one_is_deferred() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (worker, clock) = worker(&discord, {
        let seen = Arc::clone(&seen);
        move |interaction: IncomingInteraction| {
            seen.lock().unwrap().push(interaction.core.clone());
            Box::pin(async move {
                // Slow: the worker defers for it at 2.5 s.
                RealClock::new().sleep(Duration::from_secs(5)).await;
                drop(interaction);
            })
        }
    });
    let (sender, receiver) = channel(8);
    drop(sender);
    let cancel = rda_rt::tokio::Cancellation::new();
    let run = tokio::spawn({
        let worker = worker.clone();
        let cancel = cancel.clone();
        async move { worker.run(receiver, cancel).await }
    });
    worker.accept(frame(&*clock, COMMAND));
    RealClock::new().sleep(Duration::from_secs(3)).await;
    let core = seen.lock().unwrap()[0].clone();
    assert_eq!(core.kind, InteractionType::ApplicationCommand);
    assert_eq!(core.name.as_deref(), Some("ping"));
    assert_eq!(core.guild_id.map(|id| id.get()), Some(5));
    let calls = discord.calls_to(Method::Post, CALLBACK);
    assert_eq!(calls.len(), 1);
    assert_eq!(&calls[0].body[..], br#"{"type":5}"#);
    assert_eq!(worker.stats().handled, 1);
    cancel.cancel();
    run.await.unwrap();
}

// discord: developers/interactions/receiving-and-responding.mdx,
// "Interaction Structure" (a command used in a server by a guild install).
const DETAILED: &str = r#"{"id":"7","application_id":"3","type":2,"token":"tok","guild_id":"5",
    "channel_id":"6","data":{"id":"1","name":"ping","type":1},"version":1,
    "locale":"de","guild_locale":"en-US","app_permissions":"2048","context":0,
    "authorizing_integration_owners":{"0":"5"},"attachment_size_limit":10485760,
    "entitlements":[{"id":"20","sku_id":"21","application_id":"3","user_id":"42","type":8,
    "deleted":false,"starts_at":null,"ends_at":null,"consumed":false}]}"#;

/// Runs one interaction through a worker and returns it as the handler
/// saw it, with the worker's counters.
async fn received(payload: &str) -> (IncomingInteraction, rda::__private::WorkerStats) {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let seen = Arc::new(Mutex::new(None));
    let (worker, clock) = worker(&discord, {
        let seen = Arc::clone(&seen);
        move |interaction: IncomingInteraction| {
            *seen.lock().unwrap() = Some(interaction);
            Box::pin(async {})
        }
    });
    worker.accept(frame(&*clock, payload));
    RealClock::new().sleep(Duration::from_millis(10)).await;
    let interaction = seen.lock().unwrap().take().expect("the handler ran");
    (interaction, worker.stats())
}

#[tokio::test(start_paused = true)]
async fn top_level_fields_are_typed_in_the_second_stage() {
    use rda_model::interaction::{InteractionContextType, Parsed};
    use rda_model::permissions::Permissions;
    use rda_model::user::Locale;

    let (interaction, stats) = received(DETAILED).await;
    let details = interaction.details();
    assert_eq!(details.locale, Some(Locale::De));
    assert_eq!(details.guild_locale, Some(Locale::EnUs));
    assert_eq!(details.app_permissions, Some(Permissions::SEND_MESSAGES));
    assert_eq!(details.context, Some(InteractionContextType::Guild));
    let owners = &details.authorizing_integration_owners;
    assert_eq!(owners.guild_id.map(|id| id.get()), Some(5));
    assert_eq!(details.attachment_size_limit, Some(10_485_760));
    let [Parsed::Value(entitlement)] = interaction.entitlements() else {
        panic!("one readable entitlement: {:?}", interaction.entitlements());
    };
    assert_eq!(entitlement.sku_id.get(), 21);
    assert_eq!(stats.parse_partial, 0);
}

#[tokio::test(start_paused = true)]
async fn a_malformed_top_level_field_never_stops_the_command() {
    use rda_model::interaction::Parsed;

    let odd = DETAILED
        .replace(r#""app_permissions":"2048""#, r#""app_permissions":2048"#)
        .replace(r#""sku_id":"21""#, r#""sku_id":true"#);
    let (interaction, stats) = received(&odd).await;
    // The handler ran; the odd parts are `None` or unparsed, the rest is read.
    assert_eq!(interaction.details().app_permissions, None);
    assert_eq!(interaction.details().unparsed_fields(), 1);
    assert!(interaction.details().locale.is_some());
    assert!(matches!(interaction.entitlements(), [Parsed::Unparsed(_)]));
    assert_eq!(interaction.data().as_command().unwrap().name, "ping");
    assert_eq!((stats.handled, stats.parse_partial), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn what_the_second_stage_tolerated_reaches_the_drift_metrics() {
    use rda_base::metrics::Registry;

    let registry = Arc::new(Registry::new());
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .metrics(registry.clone())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let worker = InteractionWorker::new(
        http,
        |_| Box::pin(async {}),
        Arc::clone(&clock),
        tracker,
        WorkerConfig::default(),
    );
    let odd = DETAILED
        .replace(r#""name":"ping","#, "")
        .replace(r#""app_permissions":"2048""#, r#""app_permissions":2048"#)
        .replace(r#""sku_id":"21""#, r#""sku_id":true"#);
    worker.accept(frame(&*clock, &odd));
    RealClock::new().sleep(Duration::from_millis(10)).await;
    let text = registry.render();
    for line in [
        r#"rda_model_missing_field_total{type="CommandData",field="name"} 1"#,
        r#"rda_model_missing_field_total{type="InteractionDetails",field="app_permissions"} 1"#,
        r#"rda_model_elements_degraded_total{type="Entitlement",reason="dropped"} 1"#,
    ] {
        assert!(text.contains(line), "{line} missing from:\n{text}");
    }
    assert_eq!(worker.stats().parse_partial, 1);
}

#[tokio::test(start_paused = true)]
async fn malformed_and_unknown_interactions_are_counted_not_handled() {
    let discord = MockDiscord::new();
    let (worker, clock) = worker(&discord, |_| Box::pin(async {}));
    worker.accept(frame(&*clock, r#"{"id":"7","type":2}"#));
    worker.accept(frame(
        &*clock,
        r#"{"id":"7","application_id":"3","type":99,"token":"tok"}"#,
    ));
    let stats = worker.stats();
    assert_eq!(
        (stats.malformed, stats.unknown_kind, stats.handled),
        (1, 1, 0)
    );
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_panicking_handler_is_counted_and_the_user_gets_an_ephemeral_error() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let (worker, clock) = worker(&discord, |_| Box::pin(async { panic!("handler bug") }));
    worker.accept(frame(&*clock, COMMAND));
    RealClock::new().sleep(Duration::from_secs(3)).await;
    assert_eq!(worker.stats().panics, 1);
    let calls = discord.calls_to(Method::Post, CALLBACK);
    assert_eq!(calls.len(), 1, "one answer, not a defer as well");
    let body = String::from_utf8(calls[0].body.to_vec()).unwrap();
    assert!(
        body.contains(r#""flags":64"#) && body.contains(r#""type":4"#),
        "{body}"
    );
}

const CLICK: &str = r#"{"id":"8","application_id":"3","type":3,"token":"tok2","guild_id":"5",
    "channel_id":"6","member":{"user":{"id":"42","username":"u","discriminator":"0"}},
    "message":{"id":"9"},"data":{"custom_id":"yes","component_type":2},"version":1}"#;

#[tokio::test(start_paused = true)]
async fn a_collector_claims_a_click_before_the_handler_sees_it() {
    use rda::interaction::collect::{CollectorOptions, ComponentCollector, wait_for_component};
    use rda_gateway::waiter::Registry;
    use rda_model::id::{MessageId, UserId};

    let discord = MockDiscord::new();
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let waiters = Registry::new(Arc::clone(&clock));
    let handled = Arc::new(Mutex::new(0));
    let mut config = WorkerConfig::default();
    config.waiters = Some(waiters.clone());
    config.auto_defer = false;
    let worker = InteractionWorker::new(
        http,
        {
            let handled = Arc::clone(&handled);
            move |_: IncomingInteraction| {
                *handled.lock().unwrap() += 1;
                Box::pin(async {}) as BoxFuture<'static, ()>
            }
        },
        Arc::clone(&clock),
        tracker,
        config,
    );
    let message = MessageId::new(9).unwrap();

    // Someone else's click goes to the handler; the user's goes to the
    // collector.
    let collector = ComponentCollector::new(
        &waiters,
        message,
        CollectorOptions::new().user(UserId::new(7).unwrap()),
    )
    .unwrap();
    worker.accept(frame(&*clock, CLICK));
    tokio::task::yield_now().await;
    assert_eq!(*handled.lock().unwrap(), 1);
    assert!(collector.end_reason().is_none());

    let waiting = tokio::spawn({
        let waiters = waiters.clone();
        async move {
            wait_for_component(
                &waiters,
                message,
                Some(UserId::new(42).unwrap()),
                Duration::from_secs(60),
            )
            .await
            .unwrap()
        }
    });
    tokio::task::yield_now().await;
    worker.accept(frame(&*clock, CLICK));
    let click = waiting.await.unwrap().expect("the click");
    assert_eq!(click.core.custom_id.as_deref(), Some("yes"));
    assert_eq!(click.core.user_id, Some(UserId::new(42).unwrap()));
    assert_eq!(worker.stats().claimed, 1);
    assert_eq!(
        *handled.lock().unwrap(),
        1,
        "the claimed click skipped the handler"
    );

    // A collector that times out ends with `None`.
    let timed_out = wait_for_component(&waiters, message, None, Duration::from_secs(1)).await;
    assert!(timed_out.unwrap().is_none());
    drop(collector);
}

const AUTOCOMPLETE: &str = r#"{"id":"10","application_id":"3","type":4,"token":"tok3",
    "guild_id":"5","channel_id":"6","member":{"user":{"id":"42","username":"u",
    "discriminator":"0"}},"data":{"id":"1","name":"tag","type":1,
    "options":[{"name":"name","type":3,"value":"re","focused":true}]},"version":1}"#;

#[tokio::test(start_paused = true)]
async fn a_slow_autocomplete_handler_is_cancelled_at_its_deadline() {
    let discord = MockDiscord::new();
    let finished = Arc::new(Mutex::new(false));
    let (worker, clock) = worker(&discord, {
        let finished = Arc::clone(&finished);
        move |interaction: IncomingInteraction| {
            let finished = Arc::clone(&finished);
            Box::pin(async move {
                RealClock::new().sleep(Duration::from_secs(4)).await;
                *finished.lock().unwrap() = true;
                drop(interaction);
            })
        }
    });
    worker.accept(frame(&*clock, AUTOCOMPLETE));
    // Past the 2.5 s deadline but long before the 10 s grace other
    // handlers get for their error handlers.
    RealClock::new().sleep(Duration::from_secs(3)).await;
    assert_eq!(worker.stats().timeouts, 1, "cancelled at its deadline");
    RealClock::new().sleep(Duration::from_secs(5)).await;
    assert!(!*finished.lock().unwrap(), "the handler did not run on");
    assert!(
        discord.calls().is_empty(),
        "nothing is sent for an autocomplete request: {:?}",
        discord.calls()
    );
}
