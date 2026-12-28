//! What interaction replies send to Discord.

#![cfg(feature = "gateway")]

use bytes::Bytes;
use rda::Result;
use rda::interaction::IncomingInteraction;
use rda_http::builders::Reply;
use rda_http::builders::upload::Upload;
use rda_http::route::Method;
use rda_model::interaction::InteractionCallbackType;
use rda_test::bot::TestBot;
use rda_test::mock::MockResponse;

const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";

async fn close_vote(interaction: IncomingInteraction) -> Result {
    interaction
        .responder
        .update(
            Reply::new()
                .content("The vote has ended.")
                .clear_components(),
        )
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_update_can_remove_every_component() {
    let bot = TestBot::new(|router| router.component("vote:", close_vote));
    let out = bot.click("vote:close", 77).send().await;
    let update = out.reply().unwrap();
    assert_eq!(
        update.callback_type(),
        Some(InteractionCallbackType::UpdateMessage)
    );
    assert_eq!(
        update.message().unwrap()["components"],
        serde_json::json!([])
    );
    assert!(
        update.message().unwrap().get("embeds").is_none(),
        "embeds are left alone"
    );
}

async fn chart(interaction: IncomingInteraction) -> Result {
    let file = || Upload::bytes("chart.png", "png bytes");
    let responder = &interaction.responder;
    responder
        .reply(Reply::new().content("Here is the chart.").file(file()))
        .await?;
    responder
        .followup(
            Reply::new()
                .content("And the raw data.")
                .file(Upload::bytes("data.csv", "a,b")),
        )
        .await?;
    Ok(())
}

async fn slow_chart(interaction: IncomingInteraction) -> Result {
    interaction.responder.defer(false).await?;
    interaction
        .responder
        .reply(Reply::new().file(Upload::bytes("chart.png", "png bytes")))
        .await?;
    Ok(())
}

async fn refresh(interaction: IncomingInteraction) -> Result {
    interaction
        .responder
        .update(Reply::new().file(Upload::bytes("new.png", "new")))
        .await?;
    Ok(())
}

/// The attachment list of a response: `(id, filename)`.
fn attachments(message: &serde_json::Value) -> Vec<(u64, String)> {
    message["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|attachment| {
            (
                attachment["id"].as_u64().unwrap(),
                attachment["filename"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn replies_and_followups_send_their_files() {
    let bot = TestBot::new(|router| router.command("chart", chart));
    let out = bot.slash("chart").send().await;
    let responses = out.responses();
    assert_eq!(responses.len(), 2);

    let initial = &responses[0];
    assert_eq!(
        initial.callback_type(),
        Some(InteractionCallbackType::ChannelMessageWithSource)
    );
    assert!(
        initial.body.get("attachments").is_none(),
        "a callback's attachments go inside its data"
    );
    let data = initial.message().unwrap();
    assert_eq!(data["content"], "Here is the chart.");
    assert_eq!(attachments(data), [(0, "chart.png".to_owned())]);
    assert_eq!(
        initial.files,
        [("chart.png".to_owned(), Bytes::from_static(b"png bytes"))]
    );

    let followup = &responses[1];
    assert_eq!(attachments(&followup.body), [(0, "data.csv".to_owned())]);
    assert_eq!(followup.files[0].0, "data.csv");
}

#[tokio::test(start_paused = true)]
async fn filling_a_deferred_placeholder_sends_the_files() {
    let bot = TestBot::new(|router| router.command("chart", slow_chart));
    let out = bot.slash("chart").send().await;
    assert!(out.deferred());
    let fill = out.reply().unwrap();
    assert_eq!(fill.method, Method::Patch);
    assert_eq!(attachments(&fill.body), [(0, "chart.png".to_owned())]);
    assert_eq!(fill.files.len(), 1);
}

/// Defers in public and answers in private, whatever comes of it.
async fn whispers(interaction: IncomingInteraction) -> Result {
    interaction.responder.defer(false).await?;
    let secret = Reply::new().content("psst").ephemeral();
    let _ = interaction.responder.reply(secret).await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_answer_lost_after_the_placeholder_leaves_the_user_a_note() {
    const FOLLOWUP: &str = "/webhooks/{webhook_id}/{webhook_token}";
    let bot = TestBot::new(|router| router.command("whisper", whispers));
    bot.discord().respond(
        Method::Post,
        FOLLOWUP,
        MockResponse::error(400, 50035, "Invalid Form Body"),
    );
    bot.slash("whisper").send().await;
    let sent = bot.discord().calls_to(Method::Post, FOLLOWUP);
    assert_eq!(sent.len(), 2, "the lost answer and the note");
    // The placeholder is gone: it is deleted once and never filled in.
    let discord = bot.discord();
    assert_eq!(discord.calls_to(Method::Delete, ORIGINAL).len(), 1);
    assert!(discord.calls_to(Method::Patch, ORIGINAL).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_component_update_sends_its_files_inside_the_callback_data() {
    let bot = TestBot::new(|router| router.component("refresh", refresh));
    let out = bot.click("refresh", 77).send().await;
    let update = out.reply().unwrap();
    assert_eq!(
        update.callback_type(),
        Some(InteractionCallbackType::UpdateMessage)
    );
    assert_eq!(
        attachments(update.message().unwrap()),
        [(0, "new.png".to_owned())]
    );
    assert_eq!(update.files[0].1, Bytes::from_static(b"new"));
}

#[tokio::test(start_paused = true)]
async fn an_initial_response_retried_after_a_server_error_resends_the_files() {
    let bot = TestBot::new(|router| router.command("chart", chart));
    bot.discord().respond(
        Method::Post,
        CALLBACK,
        MockResponse::error(500, 0, "Internal Server Error"),
    );
    let out = bot.slash("chart").send().await;
    let callbacks: Vec<_> = out
        .responses()
        .iter()
        .filter(|response| response.template == CALLBACK)
        .collect();
    assert_eq!(callbacks.len(), 2, "sent once more after the 500");
    assert_eq!(callbacks[0].body, callbacks[1].body);
    assert_eq!(callbacks[0].files, callbacks[1].files);
    assert_eq!(callbacks[1].files[0].0, "chart.png");
    let raw = bot.discord().calls_to(Method::Post, CALLBACK);
    assert_eq!(raw[0].body, raw[1].body, "the same bytes both times");
}

const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";

async fn retried_fill(interaction: IncomingInteraction) -> Result {
    interaction.responder.defer(false).await?;
    let first = interaction
        .responder
        .reply(Reply::new().content("first try"))
        .await;
    assert!(first.is_err(), "the mock refuses the first fill");
    interaction
        .responder
        .reply(Reply::new().content("second try"))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_failed_fill_leaves_the_placeholder_waiting() {
    let bot = TestBot::new(|router| router.command("retry", retried_fill));
    bot.discord().respond(
        Method::Patch,
        ORIGINAL,
        MockResponse::json(400, r#"{"code": 50035, "message": "Invalid Form Body"}"#),
    );
    let out = bot.slash("retry").send().await;
    let patches: Vec<_> = out
        .responses()
        .iter()
        .filter(|response| response.method == Method::Patch)
        .collect();
    assert_eq!(
        patches.len(),
        2,
        "the second reply fills the placeholder again"
    );
    assert!(
        !out.responses()
            .iter()
            .any(|r| r.method == Method::Post && r.callback_type().is_none()),
        "no followup was sent instead"
    );
}
