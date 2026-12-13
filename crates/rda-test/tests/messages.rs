//! Message operations of `rda::ext` against a mock Discord.

use std::sync::Arc;

use rda::ext::MessageExt as _;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::ChannelId;
use rda_model::json::FromJson as _;
use rda_model::message::Message;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const MESSAGES: &str = "/channels/{channel_id}/messages";

/// A message `id` in channel `channel` with `content`.
fn message_json(id: u64, channel: u64, content: &str) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "{channel}", "author": {{"id": "2", "username": "a",
        "discriminator": "0"}}, "content": "{content}", "timestamp": "2026-01-01T00:00:00Z",
        "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
        "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0}}"#
    )
}

fn message(id: u64, channel: u64, content: &str) -> Message {
    let mut json = message_json(id, channel, content).into_bytes();
    Message::from_json(&mut json).unwrap()
}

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

#[tokio::test(start_paused = true)]
async fn forwarding_sends_a_forward_reference_and_no_content() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message_json(30, 20, "")),
    );
    let http = client(&discord);
    let original = message(5, 10, "release notes");

    let sent = original
        .forward(&http, ChannelId::new(20).unwrap())
        .await
        .unwrap();
    assert_eq!(sent.channel_id.get(), 20);

    let calls = discord.calls_to(Method::Post, MESSAGES);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].path_and_query, "/api/v10/channels/20/messages");
    let body: serde_json::Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "message_reference": {"type": 1, "message_id": "5", "channel_id": "10"}
        })
    );
}

#[tokio::test(start_paused = true)]
async fn forwarding_an_unreadable_message_is_a_user_error() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        MESSAGES,
        MockResponse::error(
            403,
            160014,
            "You cannot forward a message whose content you cannot read",
        ),
    );
    let http = client(&discord);

    let error = message(5, 10, "")
        .forward(&http, ChannelId::new(20).unwrap())
        .await
        .unwrap_err();
    assert!(error.is_user());
    assert!(
        error
            .user_message()
            .unwrap()
            .contains("not allowed to read its content")
    );
}
