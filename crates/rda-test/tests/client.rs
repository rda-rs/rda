//! `rda::client::Client` end to end: a mock Discord for REST and a fake
//! gateway, from startup to a slash command answer and shutdown.

#![cfg(feature = "gateway")]

use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda::interaction::ctx::Ctx;
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::GuildId;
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
const GUILD_COMMANDS: &str = "/applications/{application_id}/guilds/{guild_id}/commands";
const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";

/// Checks that the bot is alive
#[rda::command]
async fn ping(ctx: Ctx) -> rda::Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

#[tokio::test]
async fn a_client_syncs_connects_answers_and_shuts_down() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond_always(Method::Get, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(
        Method::Put,
        GUILD_COMMANDS,
        MockResponse::json(200, r#"[{"id": "11", "type": 1, "name": "ping", "description": "Checks that the bot is alive"}]"#),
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
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());

    let client = Client::builder(Token::new("test.token").unwrap())
        .commands(ping)
        .dev_guild(GuildId::new(5).unwrap())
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
            client
                .serve(http, tracker, async {
                    let _ = stopped.await;
                })
                .await
        }
    });

    let mut running = running;
    let mut connection = tokio::select! {
        accepted = timeout(LIMIT, gateway.accept()) => accepted.unwrap().unwrap(),
        result = &mut running => panic!(
            "the client stopped before connecting: {:?}",
            result.unwrap().err().map(|error| error.to_string())
        ),
    };
    connection.hello(45_000).await.unwrap();
    let identify = timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    assert!(identify.contains("test.token"));
    connection.ready("session-1", gateway.url()).await.unwrap();
    let put = discord.calls_to(Method::Put, GUILD_COMMANDS);
    assert_eq!(put.len(), 1, "synced to the dev guild in a debug build");

    let interaction = r#"{"id": "50", "application_id": "3", "type": 2, "token": "tok",
        "version": 1, "user": {"id": "7", "username": "tester", "discriminator": "0"},
        "data": {"id": "11", "name": "ping", "type": 1}}"#;
    connection
        .dispatch("INTERACTION_CREATE", interaction)
        .await
        .unwrap();
    let clock = RealClock::new();
    timeout(LIMIT, async {
        while discord.calls_to(Method::Post, CALLBACK).is_empty() {
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the command is answered");
    let callback = &discord.calls_to(Method::Post, CALLBACK)[0];
    assert!(String::from_utf8_lossy(&callback.body).contains("Pong!"));

    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}
