//! The client's own lifecycle events: `Reload` on request and `Shutdown`
//! when a running client stops.

#![cfg(feature = "gateway")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rda::client::{Client, Stopped};
use rda::event::{Reload, Shutdown};
use rda::interaction::ctx::State;
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::FakeGateway;
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::sync::oneshot;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;

/// Waits until `counter` reaches `value`.
async fn reaches(counter: &AtomicUsize, value: usize) {
    let clock = RealClock::new();
    timeout(LIMIT, async {
        while counter.load(Ordering::SeqCst) < value {
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the counter reaches {value}"));
}

/// How often each event arrived.
#[derive(Clone, Default)]
struct Counters {
    reloads: Arc<AtomicUsize>,
    shutdowns: Arc<AtomicUsize>,
    /// What `on_stopped` saw of `shutdowns`.
    saved: Arc<AtomicUsize>,
}

#[tokio::test]
async fn reload_and_shutdown_reach_their_handlers() {
    let counters = Counters::default();
    let reloads = Arc::clone(&counters.reloads);
    let shutdowns = Arc::clone(&counters.shutdowns);
    let saved = Arc::clone(&counters.saved);
    let client = Client::builder(Token::new("test.token").unwrap())
        .state(counters)
        .on_stopped(async |_: Stopped| panic!("the next one still runs"))
        .on_stopped(async |stopped: Stopped| {
            let counters = stopped.state::<Counters>()?;
            let shutdowns = counters.shutdowns.load(Ordering::SeqCst);
            counters.saved.store(shutdowns, Ordering::SeqCst);
            Ok(())
        })
        .on(async |_: Reload, State(counters): State<Counters>| {
            counters.reloads.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .on(async |_: Shutdown| -> rda::Result { panic!("the next one still runs") })
        .on(async |_: Shutdown, State(counters): State<Counters>| {
            RealClock::new().sleep(Duration::from_millis(100)).await;
            counters.shutdowns.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
        .build()
        .unwrap();
    // Not running: nothing happens, and nothing is kept for later.
    client.reload();

    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    let bot_gateway = format!(
        r#"{{"url": "{}", "shards": 1, "session_start_limit":
            {{"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 1}}}}"#,
        gateway.url()
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, bot_gateway),
    );
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("test.token").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn({
        let client = client.clone();
        async move {
            rda::__private::serve_client(&client, http, tracker, async {
                let _ = stopped.await;
            })
            .await
        }
    });
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();

    client.reload();
    reaches(&reloads, 1).await;
    client.reload();
    reaches(&reloads, 2).await;
    assert_eq!(shutdowns.load(Ordering::SeqCst), 0);

    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(result.is_ok(), "{:?}", result.err().map(|e| e.to_string()));
    assert_eq!(shutdowns.load(Ordering::SeqCst), 1, "shutdown waits for it");
    assert_eq!(saved.load(Ordering::SeqCst), 1, "after the last handler");
    assert_eq!(reloads.load(Ordering::SeqCst), 2);
}
