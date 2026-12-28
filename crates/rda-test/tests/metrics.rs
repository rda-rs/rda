//! The bot's own metrics end to end: a client against a mock Discord and
//! a fake gateway receives events, answers commands, makes REST calls and
//! runs a job, and its health server's `/metrics` endpoint shows all of
//! it in the Prometheus text format.

#![cfg(feature = "gateway")]

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda::interaction::ctx::Ctx;
use rda::jobs::{Job, JobCtx, Jobs};
use rda::store::Store;
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::FakeGateway;
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 9,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;
const COMMANDS: &str = "/applications/{application_id}/commands";
const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";

/// Checks that the bot is alive
#[rda::command]
async fn ping(ctx: Ctx) -> rda::Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

/// Always fails
#[rda::command]
async fn broken(_ctx: Ctx) -> rda::Result {
    Err(rda::Error::internal("the command is broken"))
}

/// For the staff
#[rda::group(subcommands(broken))]
struct staff;

/// A job that succeeds.
#[rda::job]
async fn probe(_ctx: JobCtx, Job(_note): Job<String>) -> rda::Result {
    Ok(())
}

/// Sends `GET path` to `address` and returns the whole response.
async fn get(address: SocketAddr, path: &str) -> io::Result<String> {
    let stream = TcpStream::connect(address).await?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n");
    let mut written = 0;
    while written < request.len() {
        stream.writable().await?;
        match stream.try_write(&request.as_bytes()[written..]) {
            Ok(count) => written += count,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
    let mut response = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        stream.readable().await?;
        match stream.try_read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => response.extend_from_slice(&buffer[..read]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
    Ok(String::from_utf8(response).unwrap())
}

/// Waits until `check` holds.
async fn until(what: &str, mut check: impl FnMut() -> bool) {
    let clock = RealClock::new();
    let waited = timeout(LIMIT, async {
        while !check() {
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "{what}");
}

/// The value of the sample `series` (name and labels, exactly as
/// rendered) in `text`.
fn sample(text: &str, series: &str) -> Option<f64> {
    text.lines()
        .filter(|line| !line.starts_with('#'))
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' ')?.parse().ok())
}

#[tokio::test]
async fn metrics_show_what_the_bot_did() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond_always(Method::Get, COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(Method::Put, COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let bot_gateway = format!(
        r#"{{"url": "{}", "shards": 1, "session_start_limit":
            {{"total": 1000, "remaining": 997, "reset_after": 0, "max_concurrency": 1}}}}"#,
        gateway.url()
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, bot_gateway),
    );

    let store = Store::in_memory_with_clock(Arc::new(RealClock::new()));
    let jobs = Jobs::new(store.clone()).register(probe);
    jobs.enqueue(probe, "now".to_owned()).await.unwrap();
    let client = Client::builder(Token::new("test.token").unwrap())
        .commands(ping)
        .commands(staff)
        .store(store)
        .jobs(jobs.clone())
        .health_server(([127, 0, 0, 1], 0))
        .build()
        .unwrap();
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
    let subcommand = r#"[{"name": "broken", "type": 1, "options": []}]"#;
    for (id, name, options) in [("50", "ping", "[]"), ("51", "staff", subcommand)] {
        let interaction = format!(
            r#"{{"id": "{id}", "application_id": "3", "type": 2, "token": "tok{id}",
                "version": 1, "user": {{"id": "7", "username": "tester", "discriminator": "0"}},
                "data": {{"id": "1{id}", "name": "{name}", "type": 1,
                "options": {options}}}}}"#
        );
        connection
            .dispatch("INTERACTION_CREATE", &interaction)
            .await
            .unwrap();
    }
    until("both commands are answered", || {
        discord.calls_to(Method::Post, CALLBACK).len() == 2
    })
    .await;
    until("the job ran", || jobs.counters().done == 1).await;

    // A reconnect Discord asks for is resumed. The new connection beats
    // every second; the fake gateway acknowledges heartbeats while it
    // reads, so it keeps reading until the scrape is done, and the
    // acknowledged heartbeat measures the latency.
    connection.request_reconnect().await.unwrap();
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(1_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    connection.set_seq(4);
    connection.dispatch("RESUMED", "{}").await.unwrap();
    // A channel of a type this version does not know.
    connection
        .dispatch(
            "CHANNEL_CREATE",
            r#"{"id": "60", "guild_id": "1", "type": 99}"#,
        )
        .await
        .unwrap();
    let address = client.health_address().expect("the health server runs");
    let scrape = async {
        until("the unknown channel is counted", || {
            client
                .metrics()
                .value(
                    rda::metrics::MODEL_ELEMENTS_DEGRADED_TOTAL,
                    &["Channel", "unknown_variant"],
                )
                .is_some()
        })
        .await;
        until("the shard is ready again", || {
            client.health().state() == &rda::health::HealthState::Ready
        })
        .await;
        until("the latency is measured", || {
            client
                .metrics()
                .value(rda::metrics::GATEWAY_LATENCY_SECONDS, &["0"])
                .is_some()
        })
        .await;
        timeout(LIMIT, get(address, "/metrics"))
            .await
            .unwrap()
            .unwrap()
    };
    let response = tokio::select! {
        received = connection.recv() => panic!("unexpected: {received:?}"),
        response = scrape => response,
    };
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(
        response.contains("\r\nContent-Type: text/plain; version=0.0.4; charset=utf-8\r\n"),
        "{response}"
    );
    let text = response.split_once("\r\n\r\n").unwrap().1;
    let expect = |series: &str, value: f64| {
        assert_eq!(sample(text, series), Some(value), "{series} in\n{text}");
    };
    // Gateway and process.
    expect(r#"rda_gateway_shard_status{shard="0",state="ready"}"#, 1.0);
    expect(
        r#"rda_gateway_shard_status{shard="0",state="resuming"}"#,
        0.0,
    );
    // 997 from GET /gateway/bot, less the one IDENTIFY.
    expect("rda_gateway_session_starts_remaining", 996.0);
    expect(r#"rda_gateway_events_total{event="READY"}"#, 1.0);
    expect(
        r#"rda_gateway_events_total{event="INTERACTION_CREATE"}"#,
        2.0,
    );
    expect(r#"rda_gateway_events_total{event="RESUMED"}"#, 1.0);
    expect(r#"rda_gateway_latency_seconds_count{shard="0"}"#, 1.0);
    expect(
        r#"rda_gateway_reconnects_total{shard="0",code="none",kind="resume"}"#,
        1.0,
    );
    expect("rda_gateway_identify_queue_wait_seconds_count", 1.0);
    expect("rda_collectors_active", 0.0);
    expect("rda_collectors_rejected_total", 0.0);
    expect("rda_views_active", 0.0);
    expect(r#"rda_degraded_mode{mode="shards_not_ready"}"#, 0.0);
    expect(
        r#"rda_degraded_mode{mode="reconnect_budget_exhausted"}"#,
        0.0,
    );
    expect(
        r#"rda_gateway_shard_status{shard="0",state="backing_off"}"#,
        0.0,
    );
    assert!(text.contains("\nrda_build_info{version=\""), "{text}");
    // What parsing tolerated: an unknown shape over the gateway, an
    // unknown enum value in a REST response.
    expect(
        r#"rda_model_elements_degraded_total{type="Channel",reason="unknown_variant"}"#,
        1.0,
    );
    let unknown_filter = sample(
        text,
        r#"rda_model_elements_degraded_total{type="ApplicationExplicitContentFilterType",reason="unknown_value"}"#,
    );
    assert!(unknown_filter >= Some(1.0), "{text}");
    // REST, by route template.
    expect(
        r#"rda_rest_requests_total{route="/gateway/bot",method="GET",status="200"}"#,
        1.0,
    );
    expect(
        r#"rda_rest_requests_total{route="/interactions/{interaction_id}/{interaction_token}/callback",method="POST",status="204"}"#,
        2.0,
    );
    expect("rda_rest_invalid_requests_window", 0.0);
    // Interactions and handlers.
    expect(
        r#"rda_interaction_ack_latency_seconds_count{kind="command"}"#,
        2.0,
    );
    expect(
        r#"rda_interaction_ack_latency_seconds_bucket{kind="command",le="+Inf"}"#,
        2.0,
    );
    expect(r#"rda_handler_duration_seconds_count{handler="ping"}"#, 1.0);
    expect(
        r#"rda_handler_errors_total{handler="staff broken",kind="internal"}"#,
        1.0,
    );
    // Jobs.
    expect(
        r#"rda_jobs_finished_total{kind="probe",outcome="done"}"#,
        1.0,
    );
    expect(r#"rda_jobs_claimed_total{queue="default"}"#, 1.0);
    expect(r#"rda_job_duration_seconds_count{kind="probe"}"#, 1.0);
    expect(
        r#"rda_job_schedule_lag_seconds_count{queue="default"}"#,
        1.0,
    );
    expect(r#"rda_job_attempts_sum{kind="probe"}"#, 1.0);
    expect(r#"rda_jobs_due{queue="default"}"#, 0.0);
    expect(r#"rda_jobs_dead{queue="default"}"#, 0.0);
    // Cache.
    expect(r#"rda_cache_entities{resource="guild"}"#, 0.0);
    // Every family is declared before its samples, with help text.
    for line in text.lines().filter(|line| line.starts_with("# TYPE ")) {
        let name = line.split(' ').nth(2).unwrap();
        assert!(
            text.contains(&format!("# HELP {name} ")),
            "{name} has no help"
        );
    }

    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}
