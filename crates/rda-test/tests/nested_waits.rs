//! Handlers inside handlers: what a wait takes belongs to the handler that
//! waits, and what a handler leaves behind when it ends.

#![cfg(all(feature = "gateway", feature = "flows"))]

use rda_model::interaction::InteractionCallbackType;
use std::sync::Arc;

use rda::flow::Flow;
use rda::interaction::scope::Scope;
use rda::interaction::view::{Ui, View};
use rda::middleware::{self, Next, Timeout, point};
use rda::prelude::*;
use rda_base::time::Wall;
use rda_http::route::Method;
use rda_rt::crypto::{CustomIdSigner, SigningKey};
use rda_rt::test::TestClock;
use rda_test::bot::{TestBot, TestOutcome};
use rda_test::mock::MockCall;

/// Waits on the paused clock of the test.
async fn sleep(time: std::time::Duration) {
    use rda_base::time::Clock;
    rda_rt::tokio::RealClock::new().sleep(time).await;
}

const MESSAGE: u64 = 900;
const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
const FOLLOWUP: &str = "/webhooks/{webhook_id}/{webhook_token}";
const ALREADY_RUNNING: &str = "❌ This is already running here. Try again when it finishes.";

#[derive(rda::Modal)]
#[modal(title = "Note")]
struct Note {
    #[input(label = "Text")]
    text: String,
}

/// Writes a note
#[command(ephemeral)]
async fn note(ctx: Ctx) -> Result {
    let (form, sent) = ctx.modal::<Note>().await?;
    match form.text.as_str() {
        "bad" => return Err(Error::user("That is not a note.")),
        "elsewhere" => {
            ctx.followup("Saved.").await?;
        }
        "nothing" => {}
        _ => {
            sent.reply("Thank you.").await?;
        }
    }
    Ok(())
}

/// The custom ID of the form in `outcome`.
fn form_id(outcome: &TestOutcome) -> String {
    let form = outcome
        .modal()
        .unwrap_or_else(|| panic!("no form: {outcome:?}"));
    form["custom_id"].as_str().unwrap().to_owned()
}

/// The custom ID of the button labeled `label` in the last message.
fn button(outcome: &TestOutcome, label: &str) -> String {
    let message = outcome.last_reply().and_then(|reply| reply.sent()).unwrap();
    message.button(label).unwrap().custom_id.clone().unwrap()
}

/// The edits and deletions of the first answer to any interaction.
fn on_original(bot: &TestBot, method: Method) -> Vec<MockCall> {
    let calls = bot.discord().calls().into_iter();
    calls
        .filter(|call| call.method == method && call.path_and_query.contains("@original"))
        .collect()
}

fn body(call: &MockCall) -> serde_json::Value {
    serde_json::from_slice(&call.body).unwrap()
}

/// Opens the form of `note`, sends `text` and gives the first answer to it.
async fn send_note(bot: &TestBot, text: &str) -> TestOutcome {
    let form = bot.slash("note").answered().await;
    let id = form_id(&form);
    let sent = bot.submit(&id, &[("text", text)]).answered().await;
    // Long enough for an automatic defer.
    sleep(secs(10)).await;
    sent
}

#[tokio::test(start_paused = true)]
async fn a_form_is_answered_like_its_command() {
    let bot = TestBot::new(|router| router.register(note));
    let sent = send_note(&bot, "Water the plants").await;
    let reply = sent.reply().unwrap();
    assert_eq!(reply.content(), Some("Thank you."));
    assert!(reply.ephemeral(), "the command is ephemeral");
}

#[tokio::test(start_paused = true)]
async fn an_error_after_a_form_is_told_where_the_form_was_sent() {
    let bot = TestBot::new(|router| router.register(note));
    let sent = send_note(&bot, "bad").await;
    let reply = sent.reply().unwrap();
    assert_eq!(reply.content(), Some("❌ That is not a note."));
    assert!(reply.ephemeral());
    // The form, the submission's answer, and nothing else.
    assert_eq!(bot.discord().calls_to(Method::Post, CALLBACK).len(), 2);
    assert!(
        bot.discord().calls_to(Method::Post, FOLLOWUP).is_empty(),
        "told twice"
    );
}

#[tokio::test(start_paused = true)]
async fn an_error_nobody_tells_still_answers_the_form() {
    let bot = TestBot::new(|router| {
        router
            .register(note)
            .on_error(|_: rda::interaction::router::ErrorCtx| async { Ok(()) })
    });
    let sent = send_note(&bot, "bad").await;
    let reply = sent.reply().unwrap();
    assert_eq!(
        reply.content(),
        Some("Something went wrong while handling this.")
    );
    assert!(bot.discord().calls_to(Method::Post, FOLLOWUP).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_form_answered_elsewhere_leaves_no_placeholder() {
    let bot = TestBot::new(|router| router.register(note));
    let sent = send_note(&bot, "elsewhere").await;
    assert_eq!(
        sent.responses()[0].callback_type(),
        Some(InteractionCallbackType::DeferredChannelMessageWithSource)
    );
    assert!(sent.reply().is_none(), "{sent:?}");
    assert_eq!(on_original(&bot, Method::Delete).len(), 1);
    assert_eq!(bot.discord().calls_to(Method::Post, FOLLOWUP).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_form_nobody_answers_gets_the_usual_note() {
    let bot = TestBot::new(|router| router.register(note));
    let sent = send_note(&bot, "nothing").await;
    let reply = sent.reply().unwrap();
    assert_eq!(
        reply.content(),
        Some("Done, but there was nothing to show.")
    );
    assert!(reply.ephemeral());
}

/// Asks before it goes on
#[command]
async fn ask(ctx: Ctx) -> Result {
    if ctx.confirm("Sure?").await? {
        ctx.followup("Did it.").await?;
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn answers_to_what_a_wait_took_pass_the_outgoing_middleware() {
    let sign = Scope::new().middleware(middleware::outgoing(
        async |reply: Reply, next: Next<point::Outgoing>| {
            next.run(reply.embed(Embed::new().title("Signed"))).await
        },
    ));
    let bot =
        TestBot::new(|router| router.scoped(sign, |router| router.register(note).register(ask)));
    let sent = send_note(&bot, "Water the plants").await;
    let embeds = &sent.reply().unwrap().message().unwrap()["embeds"];
    assert_eq!(embeds[0]["title"], "Signed");

    let question = bot.slash("ask").answered().await;
    let yes = button(&question, "Yes");
    let clicked = bot.click(&yes, MESSAGE).answered().await;
    let embeds = &clicked.reply().unwrap().message().unwrap()["embeds"];
    assert_eq!(embeds[0]["title"], "Signed", "{clicked:?}");
}

struct Panel;

impl View for Panel {
    type Action = String;

    fn render(&self, ui: &mut Ui<Self>) {
        ui.content("Panel");
        ui.buttons([("Hello", "hello"), ("Tour", "tour")]);
    }

    async fn on_action(&mut self, ctx: ComponentCtx, action: String) -> Result {
        if action == "tour" {
            return ctx.start_flow(tour).await;
        }
        ctx.reply("Hello!").await?;
        Ok(())
    }
}

/// Asks one question and ends.
#[rda::flow(version = 1)]
async fn tour(flow: Flow) -> Result {
    let ready = flow.confirm("ready", "Ready?").await?;
    flow.finish(format!("Ready: {ready}")).await
}

/// Opens a panel
#[command]
async fn panel(ctx: Ctx) -> Result {
    ctx.reply(ctx.views()?.open(Panel, None)?).await?;
    Ok(())
}

/// Opens a panel only the user sees
#[command(ephemeral)]
async fn my_panel(ctx: Ctx) -> Result {
    ctx.reply(ctx.views()?.open(Panel, None)?).await?;
    Ok(())
}

fn panels() -> TestBot {
    TestBot::new(|router| {
        let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
        let signer = CustomIdSigner::new(
            SigningKey::new('A', &[7; 32]).unwrap(),
            Arc::new(clock.clone()),
        );
        router
            .state(signer)
            .state(rda::store::Store::in_memory_with_clock(Arc::new(clock)))
            .flows(tour)
            .register(panel)
            .register(my_panel)
    })
}

#[tokio::test(start_paused = true)]
async fn an_action_answers_like_the_command_that_opened_the_view() {
    for (command, ephemeral) in [("my_panel", true), ("panel", false)] {
        let bot = panels();
        let opened = bot.slash(command).send().await;
        let hello = button(&opened, "Hello");
        let clicked = bot.click(&hello, MESSAGE).send().await;
        let reply = clicked.reply().unwrap();
        assert_eq!(reply.content(), Some("Hello!"));
        assert_eq!(reply.ephemeral(), ephemeral, "{command}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_flow_started_in_a_view_has_a_message_of_its_own() {
    let bot = panels();
    let opened = bot.slash("panel").send().await;
    let started = bot.click(&button(&opened, "Tour"), MESSAGE).send().await;
    let prompt = started
        .replies()
        .find(|reply| reply.content() == Some("Ready?"))
        .unwrap_or_else(|| panic!("no prompt: {started:?}"));
    assert_eq!(
        prompt.callback_type(),
        Some(InteractionCallbackType::ChannelMessageWithSource),
        "a new message"
    );
    let yes = prompt
        .sent()
        .unwrap()
        .button("Yes")
        .unwrap()
        .custom_id
        .clone();

    // From then on it stays in that message.
    let answered = bot.click(&yes.unwrap(), 901).send().await;
    let end = answered.reply().unwrap();
    assert_eq!(
        end.callback_type(),
        Some(InteractionCallbackType::UpdateMessage)
    );
    assert_eq!(end.content(), Some("Ready: true"));
}

/// Waits for a click, for longer than a command may run
#[command]
async fn patient(ctx: Ctx) -> Result {
    let first = ctx.wait_for_component("first").timeout(mins(20));
    ctx.reply("Click!").await?;
    if first.await?.is_some() {
        let second = ctx.wait_for_component("second").timeout(mins(15));
        if second.await?.is_none() {
            ctx.followup("Nobody came.").await?;
        }
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_wait_ends_before_the_command_has_to() {
    let bot = TestBot::new(|router| router.register(patient));
    bot.slash("patient").answered().await;
    sleep(mins(5)).await;
    bot.click("first", MESSAGE).deliver();
    sleep(mins(9)).await;
    let followups = bot.discord().calls_to(Method::Post, FOLLOWUP);
    assert_eq!(followups.len(), 1, "{followups:?}");
    assert_eq!(body(&followups[0])["content"], "Nobody came.");
    assert_eq!(bot.stats().timeouts, 0);
}

/// Looks after the shop
#[rda::group(
    subcommands(shop_open),
    concurrency = per_guild(1).queue().named("nested-shop")
)]
struct shop;

/// Opens the shop
#[command(name = "open", concurrency = per_guild(1).queue().named("nested-shop"))]
async fn shop_open(ctx: Ctx) -> Result {
    ctx.reply("Open.").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_group_and_its_subcommand_can_share_a_limit() {
    let bot = TestBot::new(|router| router.register(shop));
    for _ in 0..2 {
        let out = bot.subcommand("shop", &["open"]).answered().await;
        assert_eq!(out.reply().unwrap().content(), Some("Open."), "{out:?}");
    }
}

/// Applies for something, once at a time
#[command(concurrency = per_user(1))]
async fn apply(ctx: Ctx) -> Result {
    let (form, sent) = ctx.modal::<Note>().await?;
    sent.reply(form.text).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_closed_form_does_not_lock_the_user_out() {
    let bot = TestBot::new(|router| router.register(apply));
    form_id(&bot.slash("apply").answered().await);

    // At once it is a double use; the form is still there.
    let again = bot.slash("apply").answered().await;
    assert_eq!(again.reply().unwrap().content(), Some(ALREADY_RUNNING));

    // Later it can only mean that the form is gone.
    sleep(secs(5)).await;
    let form = bot.slash("apply").answered().await;
    let id = form_id(&form);
    let sent = bot.submit(&id, &[("text", "Me!")]).answered().await;
    assert_eq!(sent.reply().unwrap().content(), Some("Me!"));
    // The use that gave up says nothing.
    sleep(secs(5)).await;
    assert!(
        bot.discord().calls_to(Method::Post, FOLLOWUP).is_empty(),
        "{:?}",
        bot.discord().calls()
    );
}

/// Exports the data in the background
#[command]
async fn export(ctx: Ctx) -> Result {
    let task = ctx.clone();
    ctx.spawn(async move {
        sleep(secs(20)).await;
        let _ = task.reply("Exported.").await;
    });
    Ok(())
}

/// Starts something that never answers
#[command]
async fn forgetful(ctx: Ctx) -> Result {
    ctx.spawn(sleep(secs(20)));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_background_task_may_send_the_answer() {
    let bot = TestBot::new(|router| router.register(export).register(forgetful));
    let out = bot.slash("export").answered().await;
    assert_eq!(
        out.responses()[0].callback_type(),
        Some(InteractionCallbackType::DeferredChannelMessageWithSource),
        "{out:?}"
    );
    sleep(secs(30)).await;
    let filled = on_original(&bot, Method::Patch);
    assert_eq!(filled.len(), 1);
    assert_eq!(body(&filled[0])["content"], "Exported.");
    assert!(on_original(&bot, Method::Delete).is_empty());
    assert!(bot.discord().calls_to(Method::Post, FOLLOWUP).is_empty());

    // Without a context the task cannot answer, so nothing waits for it.
    let out = bot.slash("forgetful").answered().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("Done, but there was nothing to show.")
    );
}

/// Shows two pages
#[command]
async fn pages(ctx: Ctx) -> Result {
    ctx.paginate(vec!["One", "Two"]).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_stopped_handler_takes_the_buttons_of_its_prompt_away() {
    for (command, label) in [("ask", "Yes"), ("pages", "Next")] {
        let bot = TestBot::new(|router| {
            router
                .middleware(Timeout(secs(5)))
                .register(ask)
                .register(pages)
        });
        let prompt = bot.slash(command).answered().await;
        let id = button(&prompt, label);
        sleep(secs(10)).await;
        let edits = on_original(&bot, Method::Patch);
        assert_eq!(edits.len(), 1, "{command}: {edits:?}");
        let components = body(&edits[0])["components"].to_string();
        assert_eq!(
            components.matches("custom_id").count(),
            components.matches(r#""disabled":true"#).count(),
            "{command}: {components}"
        );

        // A click that was on its way, or on a message a crash left.
        let late = bot.click(&id, MESSAGE).answered().await;
        let reply = late.reply().unwrap();
        assert_eq!(reply.content(), Some("This menu expired."), "{command}");
        assert!(reply.ephemeral());
    }
}
