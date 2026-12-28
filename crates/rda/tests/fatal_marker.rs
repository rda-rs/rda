//! Crash-loop protection: a run stopped by a rejected token or by
//! privileged intents the application may not use makes the next start
//! with the same token and settings wait before contacting Discord, while
//! a start with other intents goes ahead at once.
#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
// The test waits in real time for the client it runs.
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda::health::{HealthState, ProbeStatus};
use rda::store::Store;
use rda_base::time::Clock;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::gateway::Intents;
use rda_model::secret::Token;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(20);

/// Runs a client with `store` and `intents` against `discord` until
/// `stop` fires (or it stops by itself).
fn start(
    discord: &MockDiscord,
    store: &Store,
    intents: Intents,
) -> (
    Client,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<rda::Result>,
) {
    let token = Token::new("abc.def").unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let client = Client::builder(token.clone())
        .clock(Arc::clone(&clock))
        .intents(intents)
        .store(store.clone())
        .build()
        .unwrap();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _limiter): (Http, _) = Http::builder(token)
        .transport(discord.transport())
        .build(&runtime, clock)
        .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .run_with_http(http, async {
                    let _ = stopped.await;
                })
                .await
        }
    });
    (client, stop, running)
}

#[tokio::test]
async fn a_rejected_token_delays_the_next_start_with_the_same_settings() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::error(401, 0, "401: Unauthorized"),
    );
    let store = Store::in_memory_with_clock(Arc::new(RealClock::new()));
    let applications = || discord.calls_to(Method::Get, "/applications/@me").len();

    let (_client, _stop, running) = start(&discord, &store, Intents::GUILDS);
    let error = timeout(LIMIT, running).await.unwrap().unwrap().unwrap_err();
    assert_eq!(error.culprit(), rda::error::Culprit::Config, "{error}");
    let contacted = applications();
    assert!(contacted >= 1);

    // Same token and intents: waits, shown as fatal but live.
    let (client, stop, running) = start(&discord, &store, Intents::GUILDS);
    timeout(LIMIT, async {
        while !matches!(client.health().state(), HealthState::Fatal(_)) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the client shows the earlier fatal error while it waits");
    let health = client.health();
    assert_eq!(health.liveness(), ProbeStatus::Degraded);
    assert_eq!(health.readiness(), ProbeStatus::Unhealthy);
    assert!(health.state().to_string().contains("connecting again in"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        applications(),
        contacted,
        "Discord is not contacted while waiting"
    );
    stop.send(()).unwrap();
    timeout(LIMIT, running).await.unwrap().unwrap().unwrap();

    // Other intents: a configuration change, so no wait.
    let (_client, _stop, running) = start(&discord, &store, Intents::GUILD_MESSAGES);
    timeout(LIMIT, running).await.unwrap().unwrap().unwrap_err();
    assert!(applications() > contacted);
}

/// An application without any privileged intent enabled.
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 0, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": []}"#;

#[tokio::test]
async fn missing_privileged_intents_delay_the_next_start_like_close_4014() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    let store = Store::in_memory_with_clock(Arc::new(RealClock::new()));
    let applications = || discord.calls_to(Method::Get, "/applications/@me").len();

    let (_client, _stop, running) = start(&discord, &store, Intents::GUILD_MEMBERS);
    let error = timeout(LIMIT, running).await.unwrap().unwrap().unwrap_err();
    assert_eq!(error.culprit(), rda::error::Culprit::Config, "{error}");
    assert!(
        error.to_string().contains("GUILD_MEMBERS (`intents(..)`)"),
        "names who asked for it: {error}"
    );
    assert!(
        discord.calls_to(Method::Get, "/gateway/bot").is_empty(),
        "no shard is planned"
    );
    let contacted = applications();

    let (client, stop, running) = start(&discord, &store, Intents::GUILD_MEMBERS);
    timeout(LIMIT, async {
        while !matches!(client.health().state(), HealthState::Fatal(_)) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the client waits after the configuration error");
    assert_eq!(applications(), contacted);
    stop.send(()).unwrap();
    timeout(LIMIT, running).await.unwrap().unwrap().unwrap();
}
