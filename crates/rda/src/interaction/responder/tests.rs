use super::*;
use rda_base::time::Wall;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TokioRuntime};
use rda_test::mock::MockDiscord;

/// A responder for a slash command whose initial response travels in
/// an HTTP body.
fn http_body_responder(discord: &MockDiscord) -> (Responder, oneshot::Receiver<InitialResponse>) {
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
    let target = InteractionTarget::new(
        InteractionId::new(7).unwrap(),
        ApplicationId::new(3).unwrap(),
        "tok",
        InteractionKind::Command,
        clock.mono(),
    );
    let responder = Responder::new(http, target, clock, tracker);
    let receiver = responder.initial_in_http_body();
    (responder, receiver)
}

/// A responder for a click on message 9 whose client checks
/// accessibility strictly.
fn strict_click(discord: &MockDiscord) -> Responder {
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .strict_accessibility()
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let target = InteractionTarget::new(
        InteractionId::new(7).unwrap(),
        ApplicationId::new(3).unwrap(),
        "tok",
        InteractionKind::Component,
        clock.mono(),
    )
    .source_message(MessageId::new(9).unwrap());
    Responder::new(http, target, clock, tracker)
}

#[tokio::test(start_paused = true)]
async fn an_answer_of_stickers_alone_is_refused_before_it_is_sent() {
    let discord = MockDiscord::new();
    let responder = strict_click(&discord);
    let sticker = rda_model::id::StickerId::new(5).unwrap();
    let stickers = || Reply::new().sticker(sticker);
    for refused in [
        responder.reply(stickers()).await,
        responder.followup(stickers()).await,
    ] {
        let Err(ResponseError::Invalid(error)) = refused else {
            panic!("the stickers were accepted");
        };
        assert_eq!(error.path, "sticker_ids");
    }
    assert!(discord.calls().is_empty(), "nothing is sent");
}

#[tokio::test(start_paused = true)]
async fn an_update_with_an_accessibility_problem_is_refused_when_strict() {
    use rda_http::builders::component::{Button, Component};

    let discord = MockDiscord::new();
    let responder = strict_click(&discord);
    let row = Component::row([Button::primary("\u{1F44D}", "like")]);
    let refused = responder.update(Reply::new().component(row)).await;
    let Err(ResponseError::Invalid(error)) = refused else {
        panic!("the update was accepted");
    };
    assert!(error.accessibility.is_some(), "{error}");
    assert!(discord.calls().is_empty(), "nothing is sent");
}

/// A responder for interaction 7 of `kind`, with source message 9 when
/// `source`.
#[cfg(feature = "redis-broker")]
fn plain_responder(discord: &MockDiscord, kind: InteractionKind, source: bool) -> Responder {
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

/// [`plain_responder`] whose claim always goes to `holder` (to this
/// worker for `None`), with the count of claims asked for.
#[cfg(feature = "redis-broker")]
fn claimed_responder(
    discord: &MockDiscord,
    kind: InteractionKind,
    source: bool,
    holder: Option<ClaimedBy>,
) -> (Responder, Arc<std::sync::atomic::AtomicUsize>) {
    let found = holder.map_or(Claim::Won, Claim::Lost);
    scripted_responder(discord, kind, source, &[found])
}

/// [`plain_responder`] whose claims find `script` in turn (its last
/// entry from then on), with the count of claims asked for.
#[cfg(feature = "redis-broker")]
fn scripted_responder(
    discord: &MockDiscord,
    kind: InteractionKind,
    source: bool,
    script: &[Claim],
) -> (Responder, Arc<std::sync::atomic::AtomicUsize>) {
    let responder = plain_responder(discord, kind, source);
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&asked);
    let script = script.to_vec();
    responder.set_claim(Arc::new(move |id| {
        assert_eq!(id.get(), 7);
        let call = counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let found = script[call.min(script.len() - 1)];
        Box::pin(async move { found })
    }));
    (responder, asked)
}

#[cfg(feature = "redis-broker")]
const MESSAGE: &str = r#"{"id": "5", "channel_id": "10", "author": {"id": "2", "username": "a",
        "discriminator": "0"}, "content": "hi", "timestamp": "2026-01-01T00:00:00Z",
        "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
        "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0}"#;

#[cfg(feature = "redis-broker")]
#[tokio::test(start_paused = true)]
async fn a_worker_that_lost_the_claim_to_a_proxy_defer_fills_the_placeholder() {
    use rda_http::route::Method;
    use rda_test::mock::MockResponse;
    const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
    let holder = Some(ClaimedBy::Deferred { ephemeral: false });
    let (responder, asked) = claimed_responder(&discord, InteractionKind::Command, false, holder);
    responder.reply("done".into()).await.unwrap();
    assert_eq!(discord.routes(), [format!("PATCH {ORIGINAL}")]);
    assert_eq!(
        responder.state().await,
        ResponseState::Deferred {
            ephemeral: false,
            filled: true
        }
    );
    // The claim is taken once, and a modal is too late now.
    let modal = Form::new("form", "Form");
    let late = responder.modal(modal).await;
    assert!(
        matches!(
            late,
            Err(ResponseError::ModalTooLate { .. }) | Err(ResponseError::Invalid(_))
        ),
        "{late:?}"
    );
    assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 1);
}

#[cfg(feature = "redis-broker")]
#[tokio::test(start_paused = true)]
async fn a_component_whose_click_the_proxy_deferred_edits_its_message() {
    use rda_http::route::Method;
    use rda_test::mock::MockResponse;
    const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
    let holder = Some(ClaimedBy::DeferredUpdate);
    let (responder, _) = claimed_responder(&discord, InteractionKind::Component, true, holder);
    // The worker's own automatic defer finds nothing left to do.
    assert!(!responder.auto_defer(false).await.unwrap());
    responder.update("changed".into()).await.unwrap();
    assert_eq!(discord.routes(), [format!("PATCH {ORIGINAL}")]);
}

#[cfg(feature = "redis-broker")]
#[tokio::test(start_paused = true)]
async fn a_won_claim_and_autocomplete_answer_as_usual() {
    use rda_http::route::Method;
    use rda_test::mock::MockResponse;
    const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let (responder, asked) = claimed_responder(&discord, InteractionKind::Command, false, None);
    responder.defer(false).await.unwrap();
    assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert_eq!(discord.calls_to(Method::Post, CALLBACK).len(), 1);

    // Autocomplete is never claimed: the proxy never defers it.
    let lost = Some(ClaimedBy::Deferred { ephemeral: false });
    let (responder, asked) =
        claimed_responder(&discord, InteractionKind::Autocomplete, false, lost);
    let choices =
        AutocompleteInteractionCallbackRequest::new(rda_model::raw::RawValue::Object(Vec::new()));
    responder.autocomplete(choices).await.unwrap();
    assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[cfg(feature = "redis-broker")]
#[tokio::test(start_paused = true)]
async fn a_proxy_defer_that_failed_and_was_released_leaves_the_answer_to_the_worker() {
    use rda_http::route::Method;
    use rda_test::mock::MockResponse;
    const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::json(200, "{}"));
    // The proxy's defer is on its way, then fails: the proxy releases
    // the claim and the next look takes it.
    let sending = Claim::Sending(ClaimedBy::Deferred { ephemeral: false });
    let (responder, asked) = scripted_responder(
        &discord,
        InteractionKind::Command,
        false,
        &[sending, sending, Claim::Won],
    );
    responder.reply("done".into()).await.unwrap();
    assert_eq!(asked.load(std::sync::atomic::Ordering::Relaxed), 3);
    let calls = discord.calls_to(Method::Post, CALLBACK);
    assert_eq!(calls.len(), 1, "{:?}", discord.routes());
    assert_eq!(calls[0].json()["type"], 4, "an initial message response");
    assert_eq!(
        responder.state().await,
        ResponseState::Replied { ephemeral: false }
    );
}

#[cfg(feature = "redis-broker")]
#[tokio::test(start_paused = true)]
async fn a_proxy_defer_confirmed_while_the_worker_waited_is_filled_in() {
    use rda_http::route::Method;
    use rda_test::mock::MockResponse;
    const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
    let deferred = ClaimedBy::Deferred { ephemeral: true };
    let (responder, _) = scripted_responder(
        &discord,
        InteractionKind::Command,
        false,
        &[Claim::Sending(deferred), Claim::Lost(deferred)],
    );
    responder
        .reply(Reply::new().content("done").ephemeral())
        .await
        .unwrap();
    assert_eq!(discord.routes(), [format!("PATCH {ORIGINAL}")]);
}

#[cfg(feature = "redis-broker")]
#[tokio::test(start_paused = true)]
async fn a_proxy_defer_that_never_settles_is_taken_as_sent() {
    use rda_http::route::Method;
    use rda_test::mock::MockResponse;
    const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, ORIGINAL, MockResponse::json(200, MESSAGE));
    let sending = Claim::Sending(ClaimedBy::Deferred { ephemeral: false });
    let (responder, asked) =
        scripted_responder(&discord, InteractionKind::Command, false, &[sending]);
    let clock = RealClock::new();
    let started = clock.mono();
    responder.reply("done".into()).await.unwrap();
    let waited = clock.mono().saturating_duration_since(started);
    assert!(
        waited >= SENDING_WAIT && waited < SENDING_WAIT + Duration::from_millis(200),
        "{waited:?}"
    );
    assert!(asked.load(std::sync::atomic::Ordering::Relaxed) > 2);
    assert_eq!(discord.routes(), [format!("PATCH {ORIGINAL}")]);
}

#[cfg(feature = "redis-broker")]
#[tokio::test(start_paused = true)]
async fn a_claim_redis_does_not_answer_does_not_hold_up_the_response() {
    use rda_http::route::Method;
    use rda_test::mock::MockResponse;
    const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let responder = plain_responder(&discord, InteractionKind::Command, false);
    responder.set_claim(Arc::new(|_| Box::pin(std::future::pending())));
    responder.defer(false).await.unwrap();
    assert_eq!(discord.calls_to(Method::Post, CALLBACK).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn an_http_body_answer_the_endpoint_dropped_is_not_taken_as_sent() {
    let discord = MockDiscord::new();
    let (responder, mut receiver) = http_body_responder(&discord);
    let replying = tokio::spawn({
        let responder = responder.clone();
        async move { responder.reply("hi".into()).await }
    });
    // The endpoint could not turn it into a body (or its request went
    // away): Discord never gets this answer.
    drop((&mut receiver).await.unwrap());
    let result = replying.await.unwrap();
    assert!(matches!(result, Err(ResponseError::Expired)), "{result:?}");
    assert_eq!(responder.state().await, ResponseState::Expired);
    assert!(discord.calls().is_empty(), "nothing goes over REST");
}

#[tokio::test(start_paused = true)]
async fn an_http_body_answer_completes_once_the_endpoint_acknowledges_it() {
    let discord = MockDiscord::new();
    let (responder, mut receiver) = http_body_responder(&discord);
    let replying = tokio::spawn({
        let responder = responder.clone();
        async move { responder.reply("hi".into()).await }
    });
    let initial = (&mut receiver).await.unwrap();
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert!(!replying.is_finished(), "completed before the body existed");
    initial.ack.send(()).unwrap();
    let handle = replying.await.unwrap().unwrap();
    assert!(handle.cached_message().is_none());
    assert_eq!(
        responder.state().await,
        ResponseState::Replied { ephemeral: false }
    );
}
