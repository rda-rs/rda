//! `rda_http::webhook::WebhookHttp` against the mock Discord.

use std::sync::Arc;

use rda_base::time::Wall;
use rda_http::api::UpdateWebhookByTokenRequest;
use rda_http::builders::Reply;
use rda_http::builders::component::{Button, Component};
use rda_http::client::Http;
use rda_http::error::{HttpError, InvalidBodySource};
use rda_http::route::Method;
use rda_http::webhook::{WebhookCredentials, WebhookHttp};
use rda_model::id::{ChannelId, MessageId, TagId, WebhookId};
use rda_model::secret::Token;
use rda_model::webhook::Webhook;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const MESSAGE: &str = r#"{"id": "5", "channel_id": "10", "author": {"id": "2", "username": "CI",
    "discriminator": "0000"}, "content": "Build passed", "timestamp": "2026-01-01T00:00:00Z",
    "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
    "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0,
    "webhook_id": "1"}"#;

const TOKEN: &str = "secret-webhook-token_1.2";
const EXECUTE: &str = "/webhooks/{webhook_id}/{webhook_token}";
const MESSAGE_ROUTE: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}";

fn clock() -> Arc<TestClock> {
    Arc::new(TestClock::new(Wall::from_unix_millis(0)))
}

fn webhook(discord: &MockDiscord) -> WebhookHttp {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let url = format!("https://discord.com/api/webhooks/1/{TOKEN}");
    let (webhook, _task) = WebhookHttp::from_url(&url)
        .unwrap()
        .transport(discord.transport())
        .build(&runtime, clock())
        .unwrap();
    webhook
}

fn text(body: &[u8]) -> &str {
    std::str::from_utf8(body).unwrap()
}

#[tokio::test(start_paused = true)]
async fn send_without_wait_returns_nothing_and_sends_no_authorization() {
    let discord = MockDiscord::new();
    discord.respond(Method::Post, EXECUTE, MockResponse::no_content());
    let webhook = webhook(&discord);

    webhook
        .send("Build passed")
        .username("CI")
        .avatar_url("https://example.com/ci.png")
        .await
        .unwrap();

    let calls = discord.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].path_and_query,
        format!("/api/v10/webhooks/1/{TOKEN}")
    );
    assert!(!calls[0].headers.contains_key("authorization"));
    let body = text(&calls[0].body);
    assert!(body.contains(r#""content":"Build passed""#), "{body}");
    assert!(body.contains(r#""username":"CI""#), "{body}");
    assert!(
        body.contains(r#""avatar_url":"https://example.com/ci.png""#),
        "{body}"
    );
    assert!(
        body.contains(r#""allowed_mentions":{"parse":[]}"#),
        "{body}"
    );
}

#[tokio::test(start_paused = true)]
async fn wait_returns_the_message_and_thread_goes_in_the_query() {
    let discord = MockDiscord::new();
    discord.respond(Method::Post, EXECUTE, MockResponse::json(200, MESSAGE));
    let webhook = webhook(&discord);

    let message = webhook
        .send("Build passed")
        .thread(ChannelId::new(9).unwrap())
        .wait()
        .await
        .unwrap();

    assert_eq!(message.id, MessageId::new(5).unwrap());
    assert_eq!(
        discord.calls()[0].path_and_query,
        format!("/api/v10/webhooks/1/{TOKEN}?wait=true&thread_id=9")
    );
}

#[tokio::test(start_paused = true)]
async fn forum_posts_components_and_flags() {
    let discord = MockDiscord::new();
    discord.respond(Method::Post, EXECUTE, MockResponse::no_content());
    let webhook = webhook(&discord);

    let reply = Reply::new()
        .content("Release notes")
        .component(Component::row([Button::link(
            "Changelog",
            "https://example.com/changelog",
        )]))
        .ephemeral();
    webhook
        .send(reply)
        .thread_name("v1.2.0")
        .applied_tags([TagId::new(4).unwrap()])
        .await
        .unwrap();

    let call = &discord.calls()[0];
    assert!(call.path_and_query.ends_with("?with_components=true"));
    let body = text(&call.body);
    assert!(body.contains(r#""thread_name":"v1.2.0""#), "{body}");
    assert!(body.contains(r#""applied_tags":["4"]"#), "{body}");
    // Webhook messages cannot be ephemeral: the flag is dropped.
    assert!(!body.contains(r#""flags":64"#), "{body}");
}

#[tokio::test(start_paused = true)]
async fn get_edit_and_delete_a_message_in_a_thread() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, MESSAGE_ROUTE, MockResponse::json(200, MESSAGE));
    discord.respond(
        Method::Patch,
        MESSAGE_ROUTE,
        MockResponse::json(200, MESSAGE),
    );
    discord.respond(Method::Delete, MESSAGE_ROUTE, MockResponse::no_content());
    let webhook = webhook(&discord);
    let (message, thread) = (MessageId::new(5).unwrap(), ChannelId::new(9).unwrap());

    let fetched = webhook.get_message(message).thread(thread).await.unwrap();
    assert_eq!(fetched.id, message);
    let edited = webhook
        .edit(message, Reply::new().content("Deployed").clear_embeds())
        .thread(thread)
        .await
        .unwrap();
    assert_eq!(edited.id, message);
    webhook.delete(message).await.unwrap();

    let calls = discord.calls();
    let paths: Vec<_> = calls.iter().map(|c| c.path_and_query.as_str()).collect();
    let base = format!("/api/v10/webhooks/1/{TOKEN}/messages/5");
    assert_eq!(
        paths,
        [
            format!("{base}?thread_id=9"),
            format!("{base}?thread_id=9"),
            base.clone()
        ]
    );
    assert_eq!(
        text(&calls[1].body),
        r#"{"allowed_mentions":{"parse":[]},"content":"Deployed","embeds":[]}"#
    );
    assert!(
        calls
            .iter()
            .all(|call| !call.headers.contains_key("authorization"))
    );
}

#[tokio::test(start_paused = true)]
async fn a_deleted_webhook_is_not_used_again() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        EXECUTE,
        MockResponse::error(404, 10015, "Unknown Webhook"),
    );
    let webhook = webhook(&discord);

    let first = webhook.send("one").await.unwrap_err();
    assert_eq!(first.code(), Some(10015));
    assert!(webhook.is_gone());
    let second = webhook.send("two").await.unwrap_err();
    assert!(matches!(second, HttpError::WebhookGone { .. }), "{second}");
    assert!(webhook.clone().is_gone());
    assert_eq!(discord.calls().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_unknown_message_does_not_retire_the_webhook() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Delete,
        MESSAGE_ROUTE,
        MockResponse::error(404, 10008, "Unknown Message"),
    );
    let webhook = webhook(&discord);

    let error = webhook
        .delete(MessageId::new(5).unwrap())
        .await
        .unwrap_err();
    assert_eq!(error.code(), Some(10008));
    assert!(!webhook.is_gone());
}

#[tokio::test(start_paused = true)]
async fn invalid_messages_are_not_sent() {
    let discord = MockDiscord::new();
    let webhook = webhook(&discord);

    let error = webhook
        .send("hi")
        .username("x".repeat(81))
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::InvalidBody { .. }), "{error}");
    let error = webhook.send("x".repeat(2001)).await.unwrap_err();
    let HttpError::InvalidBody {
        source: Some(InvalidBodySource::Message(source)),
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert!(source.to_string().contains("2000"), "{source}");
    assert_eq!(
        error.route(),
        "POST /webhooks/{webhook_id}/{webhook_token}",
        "{error}"
    );
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_bot_client_can_be_shared_without_sending_its_token() {
    let discord = MockDiscord::new();
    discord.respond(Method::Post, EXECUTE, MockResponse::no_content());
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&runtime, clock())
        .unwrap();
    let credentials = WebhookCredentials::new(WebhookId::new(1).unwrap(), TOKEN);
    let webhook = WebhookHttp::with_http(&http, credentials);

    webhook.send("hi").await.unwrap();

    assert!(!discord.calls()[0].headers.contains_key("authorization"));
}

#[tokio::test(start_paused = true)]
async fn the_token_never_shows_in_debug_or_errors() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        EXECUTE,
        MockResponse::error(401, 50027, "Invalid Webhook Token"),
    );
    let webhook = webhook(&discord);

    let error = webhook.send("hi").await.unwrap_err();
    let request = webhook.delete(MessageId::new(5).unwrap());
    for shown in [
        format!("{webhook:?}"),
        format!("{error}"),
        format!("{error:?}"),
        format!("{request:?}"),
    ] {
        assert!(!shown.contains(TOKEN), "{shown}");
    }
    assert!(webhook.is_gone());
}

#[tokio::test(start_paused = true)]
async fn the_bots_own_webhook_token_routes_send_no_bot_token() {
    let discord = MockDiscord::new();
    discord.respond(Method::Delete, MESSAGE_ROUTE, MockResponse::no_content());
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&runtime, clock())
        .unwrap();
    http.api()
        .delete_webhook_message(
            WebhookId::new(1).unwrap(),
            TOKEN,
            MessageId::new(5).unwrap(),
        )
        .await
        .unwrap();
    let calls = discord.calls_to(Method::Delete, MESSAGE_ROUTE);
    assert!(
        !calls[0].headers.contains_key("authorization"),
        "the token in the path authorizes it"
    );
}

#[tokio::test(start_paused = true)]
async fn a_created_webhook_can_be_used_at_once() {
    use rda_model::webhook::GuildIncomingWebhook;

    let discord = MockDiscord::new();
    discord.respond(Method::Post, EXECUTE, MockResponse::no_content());
    let created = format!(
        r#"{{"id": "1", "type": 1, "channel_id": "9", "name": "Relay", "avatar": null,
        "application_id": "3", "token": "{TOKEN}"}}"#
    );
    let parsed: GuildIncomingWebhook = serde_json::from_str(&created).unwrap();
    let credentials = WebhookCredentials::try_from(&parsed).unwrap();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&runtime, clock())
        .unwrap();
    let relay = WebhookHttp::with_http(&http, credentials);
    relay.send("Hello").await.unwrap();
    assert_eq!(
        discord.calls()[0].path_and_query,
        format!("/api/v10/webhooks/1/{TOKEN}")
    );

    let fetched: Webhook = serde_json::from_str(&created).unwrap();
    assert!(WebhookCredentials::try_from(&fetched).is_ok());
    let hidden = created.replace(&format!(r#", "token": "{TOKEN}""#), "");
    let hidden: GuildIncomingWebhook = serde_json::from_str(&hidden).unwrap();
    let error = WebhookCredentials::try_from(&hidden).unwrap_err();
    assert!(error.to_string().contains("no token"), "{error}");
}

#[tokio::test(start_paused = true)]
async fn the_webhook_itself_is_read_edited_and_deleted_with_its_token() {
    const WEBHOOK: &str = r#"{"id": "1", "type": 1, "channel_id": "9", "guild_id": "8",
        "name": "News", "avatar": null, "application_id": null, "token": "t"}"#;
    let discord = MockDiscord::new();
    discord.respond(Method::Get, EXECUTE, MockResponse::json(200, WEBHOOK));
    discord.respond(Method::Patch, EXECUTE, MockResponse::json(200, WEBHOOK));
    discord.respond(Method::Delete, EXECUTE, MockResponse::no_content());
    let webhook = webhook(&discord);

    let Webhook::GuildIncoming(info) = webhook.fetch_webhook().await.unwrap() else {
        panic!("not an incoming webhook");
    };
    assert_eq!(info.channel_id, ChannelId::new(9));
    let change = UpdateWebhookByTokenRequest::new().name("News");
    webhook.edit_webhook(change).await.unwrap();
    assert!(!webhook.is_gone());
    webhook.delete_webhook().await.unwrap();

    let calls = discord.calls();
    assert_eq!(calls.len(), 3);
    for call in &calls {
        assert_eq!(call.path_and_query, format!("/api/v10/webhooks/1/{TOKEN}"));
        assert!(!call.headers.contains_key("authorization"));
    }
    assert_eq!(text(&calls[1].body), r#"{"name":"News"}"#);

    // Nothing more is sent through a webhook that was deleted here.
    assert!(webhook.is_gone());
    let error = webhook.send("Hello").await.unwrap_err();
    assert!(matches!(error, HttpError::WebhookGone { .. }), "{error}");
    assert_eq!(discord.calls().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_failed_delete_keeps_the_webhook_in_use() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Delete,
        EXECUTE,
        MockResponse::json(403, r#"{"message": "Missing Access", "code": 50001}"#),
    );
    let webhook = webhook(&discord);
    webhook.delete_webhook().await.unwrap_err();
    assert!(!webhook.is_gone());
}
