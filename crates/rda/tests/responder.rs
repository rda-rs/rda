//! `interaction::Responder` against a fake Discord REST API.

use std::sync::Arc;
use std::time::Duration;

use rda::interaction::{
    InteractionKind, InteractionTarget, Responder, ResponseError, ResponseState,
};
use rda_base::time::{Clock, Wall};
use rda_http::builders::Reply;
use rda_http::builders::poll::Poll;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_http::transport::TransportErrorKind;
use rda_model::id::{ApplicationId, InteractionId, MessageId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
const FOLLOWUP: &str = "/webhooks/{webhook_id}/{webhook_token}";
const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";

const MESSAGE: &str = r#"{"id": "5", "channel_id": "10", "author": {"id": "2", "username": "a",
    "discriminator": "0"}, "content": "hi", "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null,
    "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
    "embeds": [], "pinned": false, "type": 0}"#;

fn responder(discord: &MockDiscord, kind: InteractionKind, source: bool) -> Responder {
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let mut target = InteractionTarget::new(
        InteractionId::new(7).unwrap(),
        ApplicationId::new(3).unwrap(),
        "tok",
        kind,
        clock.mono(),
    );
    if source {
        target = target.source_message(MessageId::new(9).unwrap());
    }
    Responder::new(http, target, clock, tracker)
}

fn bodies(discord: &MockDiscord, method: Method, template: &str) -> Vec<String> {
    discord
        .calls_to(method, template)
        .iter()
        .map(|call| String::from_utf8(call.body.to_vec()).unwrap())
        .collect()
}

fn created(message: &str) -> MockResponse {
    MockResponse::json(
        200,
        format!(
            r#"{{"interaction": {{"id": "7", "type": 2, "activity_instance_id": null, "response_message_id": "5",
            "response_message_loading": false, "response_message_ephemeral": false}},
            "resource": {{"type": 4, "message": {message}}}}}"#
        ),
    )
}

#[tokio::test(start_paused = true)]
async fn the_first_reply_is_the_initial_response_and_later_ones_follow_up() {
    let discord = MockDiscord::new();
    discord.respond(Method::Post, CALLBACK, created(MESSAGE));
    discord.respond(Method::Post, FOLLOWUP, MockResponse::json(200, MESSAGE));
    let responder = responder(&discord, InteractionKind::Command, false);

    let first = responder.reply("one".into()).await.unwrap();
    assert!(
        first.cached_message().is_some(),
        "the initial response returns its message"
    );
    responder.reply("two".into()).await.unwrap();
    assert_eq!(
        responder.state().await,
        ResponseState::Replied { ephemeral: false }
    );
    assert_eq!(bodies(&discord, Method::Post, CALLBACK).len(), 1);
    assert_eq!(bodies(&discord, Method::Post, FOLLOWUP).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn launching_an_activity_can_return_its_instance() {
    let launched = MockResponse::json(
        200,
        r#"{"interaction": {"id": "7", "type": 2, "activity_instance_id": "i-1-gc-2-3",
            "response_message_id": null, "response_message_loading": false,
            "response_message_ephemeral": false},
            "resource": {"type": 12, "activity_instance": {"id": "i-1-gc-2-3"}}}"#,
    );
    let discord = MockDiscord::new();
    discord.respond(Method::Post, CALLBACK, launched);
    let first = responder(&discord, InteractionKind::Command, false);
    assert_eq!(
        first.launch_activity_instance().await.unwrap().as_deref(),
        Some("i-1-gc-2-3")
    );
    assert_eq!(first.state().await, ResponseState::ActivityLaunched);
    let error = first.launch_activity_instance().await.unwrap_err();
    assert!(
        matches!(error, ResponseError::InvalidResponse(_)),
        "{error}"
    );
    assert_eq!(bodies(&discord, Method::Post, CALLBACK), [r#"{"type":12}"#]);

    // Launched, but Discord did not say where.
    discord.respond(Method::Post, CALLBACK, MockResponse::no_content());
    let second = responder(&discord, InteractionKind::Command, false);
    assert_eq!(second.launch_activity_instance().await.unwrap(), None);
    assert_eq!(second.state().await, ResponseState::ActivityLaunched);
}

#[tokio::test(start_paused = true)]
async fn a_reply_after_a_defer_fills_or_replaces_the_placeholder() {
    // Same visibility: the placeholder is edited.
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    discord.respond(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
    let responder = responder(&discord, InteractionKind::Command, false);
    responder.defer(true).await.unwrap();
    responder
        .reply(Reply::new().content("x").ephemeral())
        .await
        .unwrap();
    assert_eq!(
        bodies(&discord, Method::Post, CALLBACK),
        [r#"{"data":{"flags":64},"type":5}"#]
    );
    assert_eq!(discord.calls_to(Method::Patch, ORIGINAL).len(), 1);

    // A private placeholder is filled by any reply, which stays private.
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    discord.respond(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
    let private = responder_for(&discord);
    private.defer(true).await.unwrap();
    let sent = private.reply("x".into()).await.unwrap();
    assert!(sent.is_ephemeral());
    assert_eq!(discord.calls_to(Method::Patch, ORIGINAL).len(), 1);
    assert!(discord.calls_to(Method::Post, FOLLOWUP).is_empty());

    // A public placeholder cannot become ephemeral: it is deleted and the
    // reply follows up with its own visibility.
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    discord.respond(Method::Delete, ORIGINAL, MockResponse::no_content());
    discord.respond(Method::Post, FOLLOWUP, MockResponse::json(200, MESSAGE));
    let public = responder_for(&discord);
    public.defer(false).await.unwrap();
    public
        .reply(Reply::new().content("x").ephemeral())
        .await
        .unwrap();
    assert_eq!(discord.calls_to(Method::Delete, ORIGINAL).len(), 1);
    assert!(bodies(&discord, Method::Post, FOLLOWUP)[0].contains(r#""flags":64"#));
}

#[tokio::test(start_paused = true)]
async fn auto_defer_fits_the_kind_and_a_modal_after_it_is_too_late() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    discord.respond(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
    let component = responder(&discord, InteractionKind::Component, true);
    component.arm_auto_defer(false);
    RealClock::new().sleep(Duration::from_secs(3)).await;
    assert_eq!(bodies(&discord, Method::Post, CALLBACK), [r#"{"type":6}"#]);
    assert_eq!(component.state().await, ResponseState::DeferredUpdate);
    component.update("new".into()).await.unwrap();
    assert_eq!(discord.calls_to(Method::Patch, ORIGINAL).len(), 1);
    let error = component
        .modal(rda_http::builders::modal::Form::new("id", "title").text("hi"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ResponseError::ModalTooLate { .. }),
        "{error}"
    );

    let command = responder(&discord, InteractionKind::Command, false);
    assert!(command.auto_defer(true).await.unwrap());
    assert!(!command.auto_defer(true).await.unwrap(), "only once");
    assert_eq!(
        command.state().await,
        ResponseState::Deferred {
            ephemeral: true,
            filled: false
        }
    );
}

#[tokio::test(start_paused = true)]
async fn already_acknowledged_is_success_and_unknown_interaction_expires() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        CALLBACK,
        MockResponse::error(400, 40060, "acked"),
    );
    discord.respond(Method::Post, FOLLOWUP, MockResponse::json(200, MESSAGE));
    let acked = responder(&discord, InteractionKind::Command, false);
    acked.reply("x".into()).await.unwrap();
    acked.reply("y".into()).await.unwrap();
    assert_eq!(discord.calls_to(Method::Post, FOLLOWUP).len(), 1);

    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        CALLBACK,
        MockResponse::error(404, 10062, "unknown"),
    );
    let expired = responder(&discord, InteractionKind::Command, false);
    assert!(matches!(
        expired.reply("x".into()).await,
        Err(ResponseError::Expired)
    ));
    assert!(matches!(
        expired.followup("x".into()).await,
        Err(ResponseError::Expired)
    ));
    assert_eq!(discord.calls().len(), 1, "nothing is sent once expired");
}

#[tokio::test(start_paused = true)]
async fn an_ambiguous_failure_is_sent_once_more_and_concurrent_calls_send_one_initial_response() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        CALLBACK,
        MockResponse::error(502, 0, "bad gateway"),
    );
    discord.respond(Method::Post, CALLBACK, MockResponse::no_content());
    let responder = responder(&discord, InteractionKind::Command, false);
    responder.defer(false).await.unwrap();
    assert_eq!(discord.calls_to(Method::Post, CALLBACK).len(), 2);

    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    discord.respond_always(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
    let racing = responder_for(&discord);
    let (a, b) = tokio::join!(racing.auto_defer(false), racing.reply("x".into()));
    a.unwrap();
    b.unwrap();
    assert_eq!(discord.calls_to(Method::Post, CALLBACK).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn filling_a_placeholder_is_tried_again_unless_it_has_a_poll() {
    let poll = Poll::new("Tea or coffee?").answer("Tea").answer("Coffee");
    for (reply, tries) in [(Reply::from("done"), 2), (Reply::new().poll(poll), 1)] {
        let discord = MockDiscord::new();
        discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
        discord.respond(
            Method::Patch,
            ORIGINAL,
            MockResponse::error(502, 0, "bad gateway"),
        );
        discord.respond_always(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
        let responder = responder(&discord, InteractionKind::Command, false);
        responder.defer(false).await.unwrap();
        assert_eq!(responder.reply(reply).await.is_ok(), tries == 2);
        assert_eq!(discord.calls_to(Method::Patch, ORIGINAL).len(), tries);
    }
}

#[tokio::test(start_paused = true)]
async fn an_ambiguous_failure_is_not_sent_again_when_the_interaction_arrived_old() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        CALLBACK,
        MockResponse::error(502, 0, "bad gateway"),
    );
    discord.respond(Method::Post, CALLBACK, MockResponse::no_content());
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    // Already 2.9 s old on arrival: past the budget for a second try.
    let target = InteractionTarget::new(
        InteractionId::new(7).unwrap(),
        ApplicationId::new(3).unwrap(),
        "tok",
        InteractionKind::Command,
        clock.mono(),
    )
    .age_at_receipt(Duration::from_millis(2900));
    let responder = Responder::new(http, target, clock, tracker);
    responder.defer(false).await.unwrap();
    assert_eq!(
        discord.calls_to(Method::Post, CALLBACK).len(),
        1,
        "taken as sent"
    );
}

#[tokio::test(start_paused = true)]
async fn a_response_that_never_left_is_not_taken_as_sent() {
    let refused = || MockResponse::transport_error(TransportErrorKind::Connect);
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, refused());
    let responder = responder_for(&discord);
    let error = responder.reply("x".into()).await.unwrap_err();
    assert!(matches!(error, ResponseError::Http(_)), "{error}");
    assert_eq!(
        responder.state().await,
        ResponseState::Pending,
        "nothing was answered"
    );

    // The connection comes back within the three seconds.
    let discord = MockDiscord::new();
    discord.respond(Method::Post, CALLBACK, refused());
    discord.respond(Method::Post, CALLBACK, refused());
    discord.respond(Method::Post, CALLBACK, MockResponse::no_content());
    let responder = responder_for(&discord);
    responder.defer(false).await.unwrap();
    assert_eq!(discord.calls_to(Method::Post, CALLBACK).len(), 3);
}

fn responder_for(discord: &MockDiscord) -> Responder {
    responder(discord, InteractionKind::Command, false)
}

const WEBHOOK_MESSAGE: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}";
const CHANNEL_MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";

#[tokio::test(start_paused = true)]
async fn a_reply_handle_edits_and_deletes_the_original_response() {
    let discord = MockDiscord::new();
    discord.respond(Method::Post, CALLBACK, created(MESSAGE));
    discord.respond(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
    discord.respond(Method::Delete, ORIGINAL, MockResponse::no_content());
    let responder = responder_for(&discord);

    let handle = responder.reply("one".into()).await.unwrap();
    assert!(handle.is_interaction());
    assert_eq!(handle.message_id(), MessageId::new(5));
    assert_eq!(handle.message().await.unwrap().id.get(), 5);
    assert!(
        discord.calls_to(Method::Get, ORIGINAL).is_empty(),
        "the callback returned the message, so nothing is fetched"
    );
    handle.edit("two").await.unwrap();
    assert!(bodies(&discord, Method::Patch, ORIGINAL)[0].contains(r#""content":"two""#));
    handle.delete().await.unwrap();
    assert_eq!(discord.calls_to(Method::Delete, ORIGINAL).len(), 1);
    assert!(handle.cached_message().is_none());
}

#[tokio::test(start_paused = true)]
async fn a_followup_handle_reaches_its_message_by_id_and_an_unknown_original_is_fetched() {
    let discord = MockDiscord::new();
    // A callback without a body: the message is not known.
    discord.respond(Method::Post, CALLBACK, MockResponse::no_content());
    discord.respond(Method::Get, ORIGINAL, MockResponse::json(200, MESSAGE));
    discord.respond(Method::Post, FOLLOWUP, MockResponse::json(200, MESSAGE));
    discord.respond(
        Method::Patch,
        WEBHOOK_MESSAGE,
        MockResponse::json(200, MESSAGE),
    );
    discord.respond(Method::Delete, WEBHOOK_MESSAGE, MockResponse::no_content());
    let responder = responder_for(&discord);

    let first = responder.reply("one".into()).await.unwrap();
    assert_eq!(first.message_id(), None);
    assert_eq!(first.message().await.unwrap().id.get(), 5);
    assert_eq!(first.message().await.unwrap().id.get(), 5);
    assert_eq!(
        discord.calls_to(Method::Get, ORIGINAL).len(),
        1,
        "fetched once, then kept"
    );

    let second = first.followup("two").ephemeral().await.unwrap();
    assert!(second.is_ephemeral());
    assert!(bodies(&discord, Method::Post, FOLLOWUP)[0].contains(r#""flags":64"#));
    second.edit("three").await.unwrap();
    second.delete().await.unwrap();
    let edits = discord.calls_to(Method::Patch, WEBHOOK_MESSAGE);
    assert!(edits[0].path_and_query.ends_with("/messages/5"));
    assert_eq!(discord.calls_to(Method::Delete, WEBHOOK_MESSAGE).len(), 1);
    assert!(discord.calls_to(Method::Patch, ORIGINAL).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_component_update_handle_edits_the_components_message() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    discord.respond_always(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
    let component = responder(&discord, InteractionKind::Component, true);
    let handle = component.update("voted".into()).await.unwrap();
    handle.edit("closed").await.unwrap();
    assert_eq!(bodies(&discord, Method::Post, CALLBACK).len(), 1);
    assert!(bodies(&discord, Method::Patch, ORIGINAL)[0].contains("closed"));
}

#[tokio::test(start_paused = true)]
async fn after_the_token_expired_a_public_reply_uses_the_bot_token_and_an_ephemeral_one_fails() {
    let clock = RealClock::new();

    let discord = MockDiscord::new();
    discord.respond(Method::Post, CALLBACK, created(MESSAGE));
    discord.respond(
        Method::Patch,
        CHANNEL_MESSAGE,
        MockResponse::json(200, MESSAGE),
    );
    discord.respond(Method::Delete, CHANNEL_MESSAGE, MockResponse::no_content());
    let public = responder_for(&discord).reply("x".into()).await.unwrap();
    clock.sleep(Duration::from_secs(15 * 60)).await;
    public.edit("later").await.unwrap();
    public.delete().await.unwrap();
    let edits = discord.calls_to(Method::Patch, CHANNEL_MESSAGE);
    assert!(edits[0].path_and_query.ends_with("/channels/10/messages/5"));
    assert_eq!(discord.calls_to(Method::Delete, CHANNEL_MESSAGE).len(), 1);
    assert!(discord.calls_to(Method::Patch, ORIGINAL).is_empty());

    let discord = MockDiscord::new();
    discord.respond(Method::Post, CALLBACK, created(MESSAGE));
    let ephemeral = responder_for(&discord)
        .reply(Reply::new().content("x").ephemeral())
        .await
        .unwrap();
    assert!(ephemeral.is_ephemeral());
    clock.sleep(Duration::from_secs(15 * 60)).await;
    let error = ephemeral.edit("later").await.unwrap_err();
    assert!(
        matches!(error.kind(), rda::ErrorKind::InteractionExpired),
        "{error:?}"
    );
    assert!(error.to_string().contains("15 minutes"), "{error}");
    assert!(ephemeral.delete().await.is_err());
    assert!(ephemeral.fetch().await.is_err());
    assert_eq!(discord.calls().len(), 1, "nothing is sent after expiry");

    // A public reply whose message was never returned cannot be reached
    // either.
    let discord = MockDiscord::new();
    discord.respond(Method::Post, CALLBACK, MockResponse::no_content());
    let unknown = responder_for(&discord).reply("x".into()).await.unwrap();
    clock.sleep(Duration::from_secs(15 * 60)).await;
    let error = unknown.delete().await.unwrap_err();
    assert!(matches!(error.kind(), rda::ErrorKind::InteractionExpired));
}

#[tokio::test(start_paused = true)]
async fn the_armed_defer_ends_once_the_interaction_is_answered() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &TokioRuntime::new(TaskTracker::new()),
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    // The responder's own tracker: it holds the armed defer and nothing
    // else of the REST client.
    let tracker = TaskTracker::new();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let target = InteractionTarget::new(
        InteractionId::new(7).unwrap(),
        ApplicationId::new(3).unwrap(),
        "tok",
        InteractionKind::Command,
        clock.mono(),
    );
    let responder = Responder::new(http, target, clock, tracker.clone());
    responder.arm_auto_defer(false);
    assert_eq!(tracker.len(), 1);

    responder.defer(false).await.unwrap();
    // No time passes: the armed defer must not wait for its deadline.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(tracker.len(), 0, "the armed defer is still waiting");
    assert_eq!(discord.calls_to(Method::Post, CALLBACK).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_click_answered_with_a_message_updates_the_clicked_one_only_after_it() {
    for slow in [false, true] {
        let discord = MockDiscord::new();
        discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
        discord.respond_always(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
        discord.respond_always(
            Method::Patch,
            WEBHOOK_MESSAGE,
            MockResponse::json(200, MESSAGE),
        );
        let responder = responder(&discord, InteractionKind::Component, true);
        responder.arm_auto_defer_reply(false);
        if slow {
            RealClock::new().sleep(Duration::from_secs(3)).await;
        }
        let error = responder.update("changed".into()).await.unwrap_err();
        assert!(error.to_string().contains("defer = reply"), "{error}");
        responder.reply("done".into()).await.unwrap();
        responder.update("changed".into()).await.unwrap();
        assert_eq!(
            bodies(&discord, Method::Patch, WEBHOOK_MESSAGE).len(),
            1,
            "slow: {slow}"
        );
    }
}
