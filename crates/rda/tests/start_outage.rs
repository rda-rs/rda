//! Starting a client while Discord cannot be reached: it waits for the end
//! of the outage instead of failing at the first unanswered request.

#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]

use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda::error::Culprit;
use rda_base::time::{Clock, Wall, mins, secs};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_http::transport::TransportErrorKind;
use rda_model::gateway::Intents;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const APPLICATION: &str = "/applications/@me";
const GATEWAY: &str = "/gateway/bot";

/// An application without any privileged intent enabled.
const APPLICATION_BODY: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 0, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": []}"#;

fn application() -> MockResponse {
    MockResponse::json(200, APPLICATION_BODY)
}

fn refused() -> MockResponse {
    MockResponse::transport_error(TransportErrorKind::Connect)
}

struct Setup {
    clock: TestClock,
    discord: MockDiscord,
    stop: tokio::sync::oneshot::Sender<()>,
    running: tokio::task::JoinHandle<rda::Result>,
}

/// Runs a client against a Discord that `prepare` sets up.
fn start(intents: Intents, limit: Option<Duration>, prepare: impl FnOnce(&MockDiscord)) -> Setup {
    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let shared: Arc<dyn Clock> = Arc::new(clock.clone());
    let discord = MockDiscord::new();
    prepare(&discord);
    let token = Token::new("abc.def").unwrap();
    let mut builder = Client::builder(token.clone())
        .clock(Arc::clone(&shared))
        .intents(intents);
    if let Some(limit) = limit {
        builder = builder.start_retry_limit(limit);
    }
    let client = builder.build().unwrap();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _limiter) = Http::builder(token)
        .transport(discord.transport())
        .build(&runtime, shared)
        .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn(async move {
        client
            .run_with_http(http, async {
                let _ = stopped.await;
            })
            .await
    });
    Setup {
        clock,
        discord,
        stop,
        running,
    }
}

#[tokio::test(start_paused = true)]
async fn a_start_waits_for_the_connection_to_come_back() {
    let s = start(Intents::GUILD_MEMBERS, None, |discord| {
        discord.respond_always(Method::Get, APPLICATION, refused());
    });
    s.clock.sleep(mins(5)).await;
    assert!(!s.running.is_finished(), "still waiting");
    s.discord
        .respond_always(Method::Get, APPLICATION, application());
    s.clock.sleep(mins(2)).await;
    // The application was read: the start went on to the next check.
    let error = s.running.await.unwrap().unwrap_err();
    assert_eq!(error.culprit(), Culprit::Config, "{error}");
    drop(s.stop);
}

#[tokio::test(start_paused = true)]
async fn a_server_error_for_the_gateway_url_is_waited_out_up_to_the_limit() {
    let s = start(Intents::GUILDS, Some(mins(3)), |discord| {
        discord.respond_always(Method::Get, APPLICATION, application());
        discord.respond_always(Method::Get, GATEWAY, MockResponse::error(503, 0, "down"));
    });
    s.clock.sleep(mins(1)).await;
    assert!(!s.running.is_finished(), "still waiting");
    s.clock.sleep(mins(3)).await;
    // It gave up: only the end of its threads is left to wait for.
    let asked = s.discord.calls_to(Method::Get, GATEWAY).len();
    let error = s.running.await.unwrap().unwrap_err();
    assert_eq!(s.discord.calls_to(Method::Get, GATEWAY).len(), asked);
    let status = error.http_error().and_then(|error| error.status());
    assert_eq!(status, Some(503), "{error}");
    drop(s.stop);
}

#[tokio::test(start_paused = true)]
async fn a_start_without_a_limit_fails_at_once() {
    let s = start(Intents::GUILDS, Some(Duration::ZERO), |discord| {
        discord.respond_always(Method::Get, APPLICATION, refused());
    });
    s.clock.sleep(secs(10)).await;
    assert!(s.discord.calls_to(Method::Get, APPLICATION).len() <= 3);
    s.running.await.unwrap().unwrap_err();
    drop(s.stop);
}

#[tokio::test(start_paused = true)]
async fn a_stop_signal_ends_the_wait() {
    let s = start(Intents::GUILDS, None, |discord| {
        discord.respond_always(Method::Get, APPLICATION, refused());
    });
    s.clock.sleep(mins(1)).await;
    let asked = s.discord.calls_to(Method::Get, APPLICATION).len();
    s.stop.send(()).unwrap();
    s.running.await.unwrap().unwrap();
    let after = s.discord.calls_to(Method::Get, APPLICATION).len();
    assert_eq!(after, asked, "it did not ask again");
}
