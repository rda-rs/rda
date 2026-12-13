//! The health of `rda::client::Client`, driven by a mock Discord and a fake
//! gateway.

#![cfg(feature = "gateway")]

use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda::health::{DegradedReasons, HealthState, ProbeStatus, ShardReadiness};
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::{Connection, FakeGateway};
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;
const COMMANDS: &str = "/applications/{application_id}/commands";

/// A running client: its task, its stop switch and the fakes it talks to.
struct Running {
    task: JoinHandle<rda::Result>,
    stop: oneshot::Sender<()>,
    gateway: FakeGateway,
    _discord: MockDiscord,
}

/// Starts `client` against a mock Discord and a fake gateway.
async fn start(client: &Client) -> Running {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond_always(Method::Get, COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(Method::Put, COMMANDS, MockResponse::json(200, "[]"));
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
    let task = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .serve(http, tracker, async {
                    let _ = stopped.await;
                })
                .await
        }
    });
    Running {
        task,
        stop,
        gateway,
        _discord: discord,
    }
}

/// Accepts the shard's connection and answers HELLO; returns once the
/// shard identified.
async fn connect(gateway: &FakeGateway) -> Connection {
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection
}

/// Waits until `check` holds for the client's health.
async fn until(client: &Client, what: &str, check: impl Fn(&rda::health::Health) -> bool) {
    let clock = RealClock::new();
    let waited = timeout(LIMIT, async {
        while !check(&client.health()) {
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "{what}; health: {:?}", client.health());
}

#[tokio::test]
async fn health_follows_the_shard_from_start_to_stop() {
    let client = Client::builder(Token::new("test.token").unwrap())
        .build()
        .unwrap();
    assert_eq!(client.health().state(), &HealthState::Stopped);

    let running = start(&client).await;
    let mut connection = connect(&running.gateway).await;
    let health = client.health();
    assert_eq!(health.state(), &HealthState::Starting);
    assert_eq!(health.shards(), &[ShardReadiness::Connecting]);
    assert_eq!(health.readiness(), ProbeStatus::Unhealthy);
    assert_eq!(health.liveness(), ProbeStatus::Degraded);

    // READY lists one guild; the shard waits for it.
    let ready = format!(
        r#"{{"v":10,"session_id":"session-1","resume_gateway_url":"{}","guilds":[{{"id":"30","unavailable":true}}],"user":{{"id":"1","username":"bot","discriminator":"0","global_name":null,"avatar":null}},"application":{{"id":"3","flags":0}},"shard":[0,1]}}"#,
        running.gateway.url()
    );
    connection.dispatch("READY", &ready).await.unwrap();
    until(&client, "the shard loads its guild", |health| {
        health.shards() == [ShardReadiness::Loading { pending_guilds: 1 }]
    })
    .await;
    connection
        .dispatch("GUILD_CREATE", r#"{"id":"30","unavailable":true}"#)
        .await
        .unwrap();
    until(&client, "the client is ready", |health| {
        health.state() == &HealthState::Ready
    })
    .await;
    assert_eq!(client.health().readiness(), ProbeStatus::Ok);

    // Discord asks for a reconnect: degraded, but still ready for now.
    connection.request_reconnect().await.unwrap();
    until(&client, "the client is degraded", |health| {
        health.state() == &HealthState::Degraded(DegradedReasons::SHARDS_NOT_READY)
    })
    .await;
    let health = client.health();
    assert_eq!(health.shards(), &[ShardReadiness::Resuming]);
    assert_eq!(health.readiness(), ProbeStatus::Degraded);

    let mut connection = timeout(LIMIT, running.gateway.accept())
        .await
        .unwrap()
        .unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    connection.set_seq(2);
    connection.dispatch("RESUMED", "{}").await.unwrap();
    until(&client, "the client is ready again", |health| {
        health.state() == &HealthState::Ready
    })
    .await;

    running.stop.send(()).unwrap();
    let result = timeout(LIMIT, running.task).await.unwrap().unwrap();
    assert!(result.is_ok(), "{:?}", result.err().map(|e| e.to_string()));
    let health = client.health();
    assert_eq!(health.state(), &HealthState::Stopped);
    assert_eq!(health.liveness(), ProbeStatus::Unhealthy);
}

#[tokio::test]
async fn a_fatal_close_code_makes_the_client_fatal() {
    let client = Client::builder(Token::new("test.token").unwrap())
        .build()
        .unwrap();
    let running = start(&client).await;
    let mut connection = connect(&running.gateway).await;
    connection
        .ready("session-1", running.gateway.url())
        .await
        .unwrap();
    until(&client, "the client is ready", |health| {
        health.state() == &HealthState::Ready
    })
    .await;
    // discord: topics/opcodes-and-status-codes.mdx, "Gateway Close Event
    // Codes": 4004 means the token is invalid; do not reconnect.
    connection
        .close(4004, "Authentication failed")
        .await
        .unwrap();
    let result = timeout(LIMIT, running.task).await.unwrap().unwrap();
    assert!(result.is_err());
    let health = client.health();
    let HealthState::Fatal(reason) = health.state() else {
        panic!("not fatal: {health:?}");
    };
    assert!(reason.starts_with("a shard stopped for good"), "{reason}");
    assert_eq!(health.liveness(), ProbeStatus::Unhealthy);
    assert_eq!(health.readiness(), ProbeStatus::Unhealthy);
    let _ = running.stop;
}
