//! The interaction-token endpoints of `rda_http::interaction`.

use std::sync::Arc;

use rda_base::time::Wall;
use rda_http::api::{CreateMessageInteractionCallbackRequest, IncomingWebhookRequestPartial};
use rda_http::client::Http;
use rda_http::interaction::InteractionResponse;
use rda_http::route::Method;
use rda_model::id::{ApplicationId, InteractionId, MessageId};
use rda_model::interaction::InteractionCallbackType;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const MESSAGE: &str = r#"{"id": "5", "channel_id": "10", "author": {"id": "2", "username": "a",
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

#[tokio::test(start_paused = true)]
async fn interaction_requests_use_the_token_and_no_bot_authorization() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        "/interactions/{interaction_id}/{interaction_token}/callback",
        MockResponse::no_content(),
    );
    discord.respond(
        Method::Post,
        "/webhooks/{webhook_id}/{webhook_token}",
        MockResponse::json(200, MESSAGE),
    );
    discord.respond(
        Method::Delete,
        "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}",
        MockResponse::no_content(),
    );
    let http = client(&discord);
    let (interaction, application) = (
        InteractionId::new(7).unwrap(),
        ApplicationId::new(3).unwrap(),
    );

    let defer = InteractionResponse::from(CreateMessageInteractionCallbackRequest::new(
        InteractionCallbackType::DeferredChannelMessageWithSource,
    ));
    http.api()
        .create_interaction_response(interaction, "tok", &defer)
        .await
        .unwrap();
    let message = http
        .api()
        .create_followup_message(
            application,
            "tok",
            &IncomingWebhookRequestPartial::new().content("done"),
        )
        .await
        .unwrap();
    assert_eq!(message.id, MessageId::new(5).unwrap());
    http.api()
        .delete_followup_message(application, "tok", message.id)
        .await
        .unwrap();

    let calls = discord.calls();
    let paths: Vec<_> = calls
        .iter()
        .map(|call| call.path_and_query.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "/api/v10/interactions/7/tok/callback",
            "/api/v10/webhooks/3/tok",
            "/api/v10/webhooks/3/tok/messages/5"
        ]
    );
    assert!(
        calls
            .iter()
            .all(|call| !call.headers.contains_key("authorization"))
    );
    assert_eq!(&calls[0].body[..], br#"{"type":5}"#);
    assert_eq!(&calls[1].body[..], br#"{"content":"done"}"#);
}

#[tokio::test(start_paused = true)]
async fn with_response_returns_the_created_message() {
    let discord = MockDiscord::new();
    let body = format!(
        r#"{{"interaction": {{"id": "7", "type": 2, "activity_instance_id": null, "response_message_id": "5",
        "response_message_loading": false, "response_message_ephemeral": false}},
        "resource": {{"type": 4, "message": {MESSAGE}}}}}"#
    );
    discord.respond(
        Method::Post,
        "/interactions/{interaction_id}/{interaction_token}/callback",
        MockResponse::json(200, body),
    );
    let http = client(&discord);
    let reply = InteractionResponse::from(CreateMessageInteractionCallbackRequest::new(
        InteractionCallbackType::ChannelMessageWithSource,
    ));
    let callback = http
        .api()
        .create_interaction_response_with_callback(InteractionId::new(7).unwrap(), "tok", &reply)
        .await
        .unwrap();
    assert!(callback.resource.is_some());
    assert_eq!(
        discord.calls()[0].path_and_query,
        "/api/v10/interactions/7/tok/callback?with_response=true"
    );
}
