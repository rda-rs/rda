//! Dry runs: reads go out, changes do not, and the mode is impossible to
//! miss.
#![cfg(feature = "gateway")]

use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda::config::{Config, Mode};
use rda::event::{EventCtx, MessageCreate};
use rda::health::{DegradedReasons, HealthState};
use rda::interaction::ctx::Ctx;
use rda_base::metrics::{self, Registry};
use rda_base::time::{Clock as _, Wall};
use rda_http::api::MessageCreateRequest;
use rda_http::client::Http;
use rda_http::dry_run::DryRun;
use rda_http::error::HttpError;
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::FakeGateway;
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::sync::mpsc;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);
const CHANNEL: &str = r#"{"id": "10", "type": 0, "guild_id": "1", "name": "general"}"#;
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;
const GUILD_COMMANDS: &str = "/applications/{application_id}/guilds/{guild_id}/commands";
const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
const MESSAGES: &str = "/channels/{channel_id}/messages";

fn http(discord: &MockDiscord, dry_run: Option<DryRun>) -> (Http, Arc<Registry>) {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let registry = Arc::new(Registry::new());
    let mut builder = Http::builder(Token::new("test.token").unwrap())
        .transport(discord.transport())
        .metrics(registry.clone());
    if let Some(dry_run) = dry_run {
        builder = builder.dry_run(dry_run);
    }
    let (http, _task) = builder
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    (http, registry)
}

#[tokio::test]
async fn a_dry_run_client_reads_but_does_not_change() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/channels/{channel_id}",
        MockResponse::json(200, CHANNEL),
    );
    let (http, registry) = http(&discord, Some(DryRun::new()));
    assert_eq!(http.dry_run(), Some(DryRun::new()));
    let channel = ChannelId::new(10).unwrap();
    http.api().get_channel(channel).await.expect("reads go out");

    let error = http
        .api()
        .create_message(channel, MessageCreateRequest::new().content("hi"))
        .await
        .unwrap_err();
    assert!(matches!(&error, HttpError::DryRun { route, .. } if route.contains(MESSAGES)));
    assert!(error.to_string().contains("dry run"), "{error}");
    assert_eq!(discord.calls().len(), 1, "the change was not sent");
    assert_eq!(
        registry.value(metrics::REST_DRY_RUN_BLOCKED_TOTAL, &["POST"]),
        Some(1.0)
    );
}

#[test]
fn the_mode_comes_from_the_configuration_and_ambiguity_is_refused() {
    let config = |mode: &str| {
        Config::loader()
            .without_file()
            .env([("RDA_TOKEN", "test.token"), ("RDA_MODE", mode)])
            .args(Vec::<String>::new())
            .load()
    };
    assert_eq!(config("dry-run").unwrap().mode(), Some(Mode::DryRun));
    assert_eq!(config("LIVE").unwrap().mode(), Some(Mode::Live));
    let error = config("maybe").unwrap_err();
    assert!(error.to_string().contains("`live` or `dry-run`"), "{error}");

    let error = Client::builder(Token::new("test.token").unwrap())
        .config(config("live").unwrap())
        .dry_run(DryRun::new())
        .build()
        .unwrap_err();
    assert!(
        error.to_string().contains("unambiguous"),
        "code and configuration disagree: {error}"
    );
    Client::builder(Token::new("test.token").unwrap())
        .config(config("dry-run").unwrap())
        .dry_run(DryRun::new().block_interaction_responses())
        .build()
        .expect("agreeing settings build");
}

/// Checks that the bot is alive
#[rda::command]
async fn ping(ctx: Ctx) -> rda::Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

#[tokio::test]
async fn a_dry_run_bot_runs_on_the_real_gateway_without_changing_anything() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond_always(Method::Get, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(
            200,
            format!(
                r#"{{"url": "{}", "shards": 1, "session_start_limit":
                {{"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 1}}}}"#,
                gateway.url()
            ),
        ),
    );
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let (sent, mut outcomes) = mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .commands(ping)
        .dev_guild(GuildId::new(5).unwrap())
        .dry_run(DryRun::new())
        .on(move |message: MessageCreate, ctx: EventCtx| {
            let sent = sent.clone();
            async move {
                let outcome = ctx
                    .http()
                    .api()
                    .create_message(
                        message.channel_id,
                        MessageCreateRequest::new().content("echo"),
                    )
                    .await;
                let _ = sent.send(format!("{:?}", outcome.err()));
                Ok(())
            }
        })
        .build()
        .unwrap();

    // A REST client that is not a dry run is refused.
    let (live, _) = http(&discord, None);
    let error =
        rda::__private::serve_client(&client, live, TaskTracker::new(), std::future::pending())
            .await
            .unwrap_err();
    assert!(
        error.to_string().contains("disagree on the dry run"),
        "{error}"
    );

    let (http, _) = http(&discord, Some(DryRun::new()));
    let stop = rda_rt::tokio::Cancellation::new();
    let mut running = tokio::spawn({
        let (client, stop) = (client.clone(), stop.clone());
        async move {
            rda::__private::serve_client(&client, http, TaskTracker::new(), stop.cancelled()).await
        }
    });
    let mut connection = tokio::select! {
        accepted = timeout(LIMIT, gateway.accept()) => accepted.unwrap().unwrap(),
        result = &mut running => panic!(
            "the client stopped before connecting: {:?}",
            result.unwrap().err().map(|error| error.to_string())
        ),
    };
    assert!(
        discord.calls_to(Method::Put, GUILD_COMMANDS).is_empty(),
        "the command sync only compared"
    );
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    let message = r#"{"id": "100", "channel_id": "20", "guild_id": "30", "type": 0,
        "content": "hello", "author": {"id": "40", "username": "a", "discriminator": "0"},
        "mentions": [], "mention_roles": [], "attachments": [], "embeds": [], "pinned": false,
        "mention_everyone": false, "tts": false, "timestamp": "2026-01-02T03:04:05.678+00:00",
        "edited_timestamp": null}"#;
    connection
        .dispatch("MESSAGE_CREATE", message)
        .await
        .unwrap();
    let outcome = timeout(LIMIT, outcomes.recv()).await.unwrap().unwrap();
    assert!(outcome.contains("DryRun"), "{outcome}");
    assert!(discord.calls_to(Method::Post, MESSAGES).is_empty());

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
    .expect("interaction responses are still sent");

    let health = client.health();
    assert!(
        matches!(health.state(), HealthState::Degraded(reasons) if reasons.contains(DegradedReasons::READ_ONLY)),
        "{:?}",
        health.state()
    );
    let text = client.metrics_text().await;
    assert!(text.contains("\nrda_dry_run 1"), "{text}");
    assert!(
        text.contains(r#"rda_degraded_mode{mode="read_only"} 1"#),
        "{text}"
    );
    stop.cancel();
    timeout(LIMIT, running).await.unwrap().unwrap().unwrap();
}
