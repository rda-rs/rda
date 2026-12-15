//! MockDiscord behind the real HTTP client.

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Wall;
use rda_http::api::MessageCreateRequest;
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::route::Method;
use rda_http::transport::TransportErrorKind;
use rda_model::id::ChannelId;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const MESSAGE: &str = r#"{"id": "1", "channel_id": "10", "author": {"id": "2", "username": "a",
    "discriminator": "0"}, "content": "hi", "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null,
    "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
    "embeds": [], "pinned": false, "type": 0}"#;

fn client(discord: &MockDiscord) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    http
}

fn channel() -> ChannelId {
    ChannelId::new(10).unwrap()
}

#[tokio::test(start_paused = true)]
async fn queued_responses_answer_matching_requests_and_calls_are_recorded() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        "/channels/{channel_id}/messages",
        MockResponse::json(200, MESSAGE),
    );
    let http = client(&discord);

    let message = http
        .api()
        .create_message(channel(), MessageCreateRequest::new().content("hi"))
        .await
        .unwrap();
    assert_eq!(&*message.content, "hi");

    let calls = discord.calls_to(Method::Post, "/channels/{channel_id}/messages");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].path_and_query, "/api/v10/channels/10/messages");
    assert_eq!(calls[0].body.as_ref(), br#"{"content":"hi"}"#);
    assert_eq!(calls[0].headers["authorization"], "Bot abc.def");
}

#[tokio::test(start_paused = true)]
async fn requests_without_a_response_get_a_discord_404() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let error = http.api().get_channel(channel()).await.unwrap_err();
    assert_eq!(error.status(), Some(404));
    assert_eq!(error.code(), Some(0));
    assert_eq!(discord.calls()[0].template, Some("/channels/{channel_id}"));
}

#[tokio::test(start_paused = true)]
async fn rate_limits_are_retried_and_queues_fall_back_to_always() {
    let discord = MockDiscord::new();
    let template = "/channels/{channel_id}/messages";
    discord.respond(
        Method::Post,
        template,
        MockResponse::rate_limited(Duration::from_millis(300), false),
    );
    discord.respond_always(Method::Post, template, MockResponse::json(200, MESSAGE));
    let http = client(&discord);

    for _ in 0..2 {
        http.api()
            .create_message(channel(), MessageCreateRequest::new().content("hi"))
            .await
            .unwrap();
    }
    assert_eq!(discord.calls_to(Method::Post, template).len(), 3);
}

#[tokio::test(start_paused = true)]
async fn transport_failures_surface_as_transport_errors() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        "/channels/{channel_id}/messages",
        MockResponse::transport_error(TransportErrorKind::Timeout),
    );
    let http = client(&discord);
    let error = http
        .api()
        .create_message(channel(), MessageCreateRequest::new().content("hi"))
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::Transport { .. }), "{error}");
    // A POST that may have been applied is not retried.
    assert_eq!(discord.calls().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn with_headers_returns_the_typed_body_with_status_and_headers() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        "/channels/{channel_id}/messages",
        MockResponse::json(200, MESSAGE).header("x-custom", "first"),
    );
    discord.respond(
        Method::Get,
        "/channels/{channel_id}/messages",
        MockResponse::json(200, format!("[{MESSAGE}]")).header("x-custom", "second"),
    );
    let http = client(&discord);

    // A plain request.
    let response = http
        .api()
        .create_message(channel(), MessageCreateRequest::new().content("hi"))
        .with_headers()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-custom"], "first");
    assert_eq!(&*response.body().content, "hi");

    // A request builder with optional parameters.
    let (status, headers, messages) = http
        .api()
        .list_messages(channel())
        .limit(1)
        .with_headers()
        .await
        .unwrap()
        .into_parts();
    assert_eq!(status, 200);
    assert_eq!(headers["x-custom"], "second");
    assert_eq!(messages.len(), 1);
}
