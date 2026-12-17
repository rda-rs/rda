//! The resume check against `rda-test`'s mock Discord and fake gateway: a
//! resumed session passes, a session Discord invalidates fails with a
//! reason.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Clock;
use rda_contract_bot::checks::Target;
use rda_contract_bot::resume::{self, ResumeCheck};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId};
use rda_model::secret::Token;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::{Connection, FakeGateway};
use rda_test::mock::{MockDiscord, MockResponse};

const GUILD: u64 = 197_038_439_483_310_086;
const CHANNEL: u64 = 41_771_983_423_143_937;
const LIMIT: Duration = Duration::from_secs(30);
const MESSAGES: &str = "/channels/{channel_id}/messages";
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;

fn message(id: u64) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "{CHANNEL}", "guild_id": "{GUILD}", "author": {{"id": "3",
        "username": "bot", "discriminator": "0", "avatar": null, "global_name": null}},
        "content": "m", "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null,
        "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
        "attachments": [], "embeds": [], "pinned": false, "type": 0, "flags": 0,
        "components": []}}"#
    )
}

/// Mock Discord for two client starts and the check's two messages (501
/// before the restart, 502 while the bot is down).
fn discord(gateway_url: &str) -> MockDiscord {
    let discord = MockDiscord::new();
    let always = |method, template, response| discord.respond_always(method, template, response);
    always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(
            200,
            format!(
                r#"{{"url": "{gateway_url}", "shards": 1, "session_start_limit":
                {{"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 1}}}}"#
            ),
        ),
    );
    always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    always(
        Method::Get,
        "/applications/{application_id}/commands",
        MockResponse::json(200, "[]"),
    );
    always(
        Method::Delete,
        "/channels/{channel_id}/messages/{message_id}",
        MockResponse::no_content(),
    );
    for id in [501, 502] {
        discord.respond(Method::Post, MESSAGES, MockResponse::json(200, message(id)));
    }
    discord
}

/// The first process's connection: a new session and message 501 once the
/// check sent it; then the graceful close, which must keep the session.
async fn first_session(gateway: &FakeGateway, discord: &MockDiscord) -> Connection {
    let mut connection = tokio::time::timeout(LIMIT, gateway.accept())
        .await
        .expect("the first client connects")
        .unwrap();
    connection.hello(45_000).await.unwrap();
    connection.expect_op(2).await.unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    let clock = RealClock::new();
    while discord.calls_to(Method::Post, MESSAGES).is_empty() {
        clock.sleep(Duration::from_millis(10)).await;
    }
    connection
        .dispatch("MESSAGE_CREATE", &message(501))
        .await
        .unwrap();
    assert_eq!(connection.expect_close().await.unwrap(), Some(4000));
    connection
}

/// Runs the check with `driver` playing the gateway.
async fn check<F, D>(name: &str, driver: D) -> Result<(), String>
where
    D: FnOnce(FakeGateway, MockDiscord) -> F,
    F: Future<Output = ()> + Send + 'static,
{
    let gateway = FakeGateway::start().await.unwrap();
    let discord = discord(gateway.url());
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("test.token").unwrap())
        .transport(discord.transport())
        .build(&runtime, Arc::clone(&clock))
        .unwrap();
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "rda-contract-resume-{name}-{}-{}",
        std::process::id(),
        clock.wall().as_unix_millis()
    ));
    let check = ResumeCheck {
        token: Token::new("test.token").unwrap(),
        dir: dir.clone(),
    };
    let target = Target {
        guild: GuildId::new(GUILD).unwrap(),
        channel: ChannelId::new(CHANNEL).unwrap(),
    };
    let driving = tokio::spawn(driver(gateway, discord.clone()));
    let result = tokio::time::timeout(
        Duration::from_secs(90),
        resume::run(&check, &http, &*clock, target, LIMIT),
    )
    .await
    .expect("the check ends");
    if let Err(error) = driving.await {
        panic!("the gateway side failed: {error}; the check said {result:?}");
    }
    assert!(!dir.exists(), "the store is removed");
    assert_eq!(
        discord
            .calls_to(
                Method::Delete,
                "/channels/{channel_id}/messages/{message_id}"
            )
            .len(),
        2,
        "both messages are deleted"
    );
    result.map(|_| ())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resumed_session_passes() {
    let result = check(
        "resumed",
        |gateway: FakeGateway, discord: MockDiscord| async move {
            let first = first_session(&gateway, &discord).await;
            let watermark = first.seq();
            let mut second = tokio::time::timeout(LIMIT, gateway.accept())
                .await
                .expect("the second client connects")
                .unwrap();
            second.hello(45_000).await.unwrap();
            let resume = second.expect_op(6).await.unwrap();
            assert!(
                resume.contains(r#""session_id":"session-1""#)
                    && resume.contains(&format!(r#""seq":{watermark}"#)),
                "{resume}"
            );
            // discord: developers/events/gateway.mdx, "Resuming": the missed
            // events are replayed in order, then RESUMED.
            second.set_seq(watermark);
            second
                .dispatch("MESSAGE_CREATE", &message(502))
                .await
                .unwrap();
            second.dispatch("RESUMED", "{}").await.unwrap();
            let _ = second.expect_close().await;
        },
    )
    .await;
    assert_eq!(result, Ok(()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invalidated_session_fails_with_a_reason() {
    let result = check(
        "invalidated",
        |gateway: FakeGateway, discord: MockDiscord| async move {
            let _first = first_session(&gateway, &discord).await;
            let mut second = tokio::time::timeout(LIMIT, gateway.accept())
                .await
                .expect("the second client connects")
                .unwrap();
            second.hello(45_000).await.unwrap();
            second.expect_op(6).await.unwrap();
            second.invalid_session(false).await.unwrap();
            // The client identifies on a new connection.
            let mut third = tokio::time::timeout(LIMIT, gateway.accept())
                .await
                .expect("the client identifies again")
                .unwrap();
            third.hello(45_000).await.unwrap();
            third.expect_op(2).await.unwrap();
            third.ready("session-2", gateway.url()).await.unwrap();
            let _ = third.expect_close().await;
        },
    )
    .await;
    let error = result.unwrap_err();
    assert!(
        error.contains("instead of resuming") && error.contains("INVALID_SESSION"),
        "{error}"
    );
}
