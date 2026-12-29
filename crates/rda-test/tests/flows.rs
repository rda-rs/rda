//! Flows: steps that survive a restart, `once` results replayed instead
//! of run again, timeouts, stale and forged answers.

#![cfg(feature = "flows")]

use rda_model::interaction::InteractionCallbackType;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rda::flow::{Flow, FlowBuilder, FlowDef, FlowStatus};
use rda::interaction::ctx::Ctx;
use rda::interaction::router::Router;
use rda::prelude::{Embed, Select, SelectOption};
use rda_base::time::mins;
use rda_http::route::Method;
use rda_test::flow::{FlowHarness, PROMPT_MESSAGE};
use serde::{Deserialize, Serialize};

const EDIT: &str = "/channels/{channel_id}/messages/{message_id}";

#[derive(rda::Choice)]
enum Plan {
    Basic,
    Pro,
}

#[derive(rda::Modal, Serialize, Deserialize)]
#[modal(title = "Details")]
struct Detail {
    #[input(label = "What happened?")]
    text: String,
}

/// How often the flow's side effects ran, across bot processes.
#[derive(Default)]
struct Effects {
    numbers: AtomicU32,
    created: AtomicU32,
}

fn ticket() -> FlowDef {
    FlowBuilder::new("ticket", 1)
        .idle(mins(5))
        .run(async |flow: Flow| {
            let effects = flow.state::<Arc<Effects>>()?;
            let number: u32 = flow
                .once("number", async || {
                    Ok(effects.numbers.fetch_add(1, Ordering::SeqCst) + 1)
                })
                .await?;
            let plan: Plan = flow
                .pick("plan", format!("Ticket {number}: which plan?"))
                .await?;
            let plan = plan.choice_value();
            let detail: Detail = flow.modal("detail").await?;
            flow.once("create", async || {
                effects.created.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await?;
            flow.finish(format!("Ticket {number} ({plan}): {}", detail.text))
                .await
        })
}

/// Asks one question; written with the attribute.
#[rda::flow(version = 2, idle = mins(2), shared)]
async fn survey(
    flow: Flow,
    rda::interaction::ctx::State(effects): rda::interaction::ctx::State<Arc<Effects>>,
) -> rda::Result {
    let happy = flow.confirm("happy", "Are you happy?").await?;
    let total = flow
        .once("count", async || {
            Ok(effects.numbers.fetch_add(1, Ordering::SeqCst) + 1)
        })
        .await?;
    flow.finish(format!("happy: {happy}, answers: {total}"))
        .await
}

/// Starts the survey
#[rda::command]
async fn start_survey(ctx: Ctx) -> rda::Result {
    ctx.start_flow(survey).await
}

/// Opens a ticket
#[rda::command(defer = off)]
async fn open_ticket(ctx: Ctx) -> rda::Result {
    ctx.start_flow(&ticket()).await
}

/// A harness for the ticket and survey flows, and their side effects.
fn harness() -> (FlowHarness, Arc<Effects>) {
    let effects = Arc::<Effects>::default();
    let shared = Arc::clone(&effects);
    let harness = FlowHarness::new(move |router: Router| {
        router
            .state(Arc::clone(&shared))
            .flows((ticket(), survey))
            .register(open_ticket)
            .register(start_survey)
    });
    (harness, effects)
}

#[tokio::test(start_paused = true)]
async fn a_flow_survives_a_restart_between_its_steps() {
    let (mut harness, effects) = harness();
    let started = harness.start("open_ticket").send().await;
    let reply = started.reply().unwrap();
    assert_eq!(
        reply.callback_type(),
        Some(InteractionCallbackType::ChannelMessageWithSource)
    );
    assert_eq!(reply.content(), Some("Ticket 1: which plan?"));
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.status, FlowStatus::Running);
    assert_eq!(state.steps, ["number"]);
    assert_eq!(state.waiting_for.as_deref(), Some("plan"));

    // The click is answered with the modal itself: never deferred.
    let clicked = harness.click(&started, "Pro").send().await;
    assert!(!clicked.deferred());
    assert_eq!(clicked.responses().len(), 1);
    assert!(clicked.modal().is_some());

    // Another process with the same store and key takes the submission.
    harness.restart();
    let submitted = harness
        .submit(&clicked, &[("text", "The printer is on fire")])
        .send()
        .await;
    submitted.assert_replied_with("Ticket 1 (pro): The printer is on fire");
    // Three runs of the body, each `once` ran one time.
    assert_eq!(effects.numbers.load(Ordering::SeqCst), 1);
    assert_eq!(effects.created.load(Ordering::SeqCst), 1);
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.status, FlowStatus::Finished);
    assert_eq!(state.steps, ["number", "plan", "detail", "create"]);
    assert_eq!(state.waiting_for, None);
    assert_eq!(state.prompts, 2);

    // The finished flow answers nothing more.
    let again = harness.click(&started, "pro").send().await;
    assert!(
        again
            .replies()
            .any(|reply| reply.content() == Some("This menu expired."))
    );
    assert_eq!(effects.created.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_flow_times_out() {
    let (harness, effects) = harness();
    let started = harness.start("open_ticket").send().await;

    harness.advance(Duration::from_secs(6 * 60)).await;
    let late = harness.click(&started, "basic").send().await;
    assert!(late.modal().is_none());
    // The prompt loses its buttons and the user is told why.
    let update = late.reply().unwrap();
    assert_eq!(
        update.callback_type(),
        Some(InteractionCallbackType::UpdateMessage)
    );
    assert_eq!(
        update.message().unwrap()["components"],
        serde_json::json!([])
    );
    let note = late.replies().nth(1).unwrap();
    assert!(note.ephemeral());
    assert_eq!(note.content(), Some("This menu expired."));
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.status, FlowStatus::TimedOut);

    // It stays ended.
    let again = harness.click(&started, "basic").send().await;
    assert!(again.modal().is_none());
    assert_eq!(effects.created.load(Ordering::SeqCst), 0);

    // Past the signature's grace hour the ID itself has expired.
    harness.advance(Duration::from_secs(2 * 60 * 60)).await;
    let much_later = harness.click(&started, "basic").send().await;
    assert!(
        much_later
            .replies()
            .any(|reply| reply.content() == Some("This menu expired."))
    );
}

#[tokio::test(start_paused = true)]
async fn forged_and_foreign_answers_are_refused() {
    let (harness, effects) = harness();
    let started = harness.start("open_ticket").send().await;
    let id = harness.instance_id(&started).unwrap();
    let message = started.reply().unwrap().message().unwrap();
    let basic = message["components"][0]["components"][0]["custom_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        basic.starts_with(&format!("f:{id}:")) && basic.len() <= 100,
        "{basic}"
    );
    let (body, signature) = basic.rsplit_once('~').unwrap();

    // Another action with the original signature, a made-up ID, and the
    // real ID in another guild.
    let forged_action = format!("{}~{signature}", body.replace(":basic", ":admin"));
    let made_up = format!("f:AAAAAAAAAAA:1:basic~A{}", "B".repeat(16));
    let bot = harness.bot();
    for (custom_id, guild) in [
        (forged_action, None),
        (made_up, None),
        (basic.clone(), Some(77)),
    ] {
        let mut click = bot.click(&custom_id, rda_test::flow::PROMPT_MESSAGE);
        if let Some(guild) = guild {
            click = click.guild(guild);
        }
        let clicked = click.send().await;
        let reply = clicked.reply().unwrap();
        assert!(reply.ephemeral());
        assert_eq!(reply.content(), Some("This button is no longer valid."));
    }

    // Another user may not answer, and the flow still waits.
    let other = harness.click(&started, "basic").user(7).send().await;
    assert_eq!(
        other.reply().unwrap().content(),
        Some("This menu isn't yours.")
    );
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.waiting_for.as_deref(), Some("plan"));

    // The owner still can, once; the second half of a double click is
    // acknowledged and ignored.
    let first = harness.click(&started, "basic").send().await;
    assert!(first.modal().is_some());
    let second = harness.click(&started, "basic").send().await;
    assert!(second.modal().is_none());
    assert_eq!(second.responses().len(), 1);
    assert_eq!(
        second.responses()[0].callback_type(),
        Some(InteractionCallbackType::DeferredUpdateMessage)
    );
    assert_eq!(effects.numbers.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_timeout_job_ends_a_flow_nobody_answers() {
    let (harness, effects) = harness();
    let started = harness.start("open_ticket").send().await;
    let clicked = harness.click(&started, "basic").channel(10).send().await;

    harness.advance(Duration::from_secs(4 * 60)).await;
    harness.run_due_jobs().await;
    assert!(
        harness
            .bot()
            .discord()
            .calls_to(Method::Patch, EDIT)
            .is_empty()
    );
    harness.advance(Duration::from_secs(2 * 60)).await;
    harness.run_due_jobs().await;
    // The prompt's message loses its components without any click.
    let edits = harness.bot().discord().calls_to(Method::Patch, EDIT);
    assert_eq!(edits.len(), 1);
    assert!(
        edits[0]
            .path_and_query
            .contains("/channels/10/messages/900")
    );
    let body: serde_json::Value = serde_json::from_slice(&edits[0].body).unwrap();
    assert_eq!(body["components"], serde_json::json!([]));
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.status, FlowStatus::TimedOut);
    assert_eq!(state.waiting_for, None);

    // The modal, still open on the user's screen, is refused.
    let late = harness
        .submit(&clicked, &[("text", "Too late")])
        .send()
        .await;
    assert_eq!(late.reply().unwrap().content(), Some("This menu expired."));
    assert_eq!(effects.created.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_flow_of_a_newer_build_waits_for_a_process_that_knows_it() {
    fn asking(version: u32) -> FlowDef {
        FlowBuilder::new("setup", version)
            .idle(mins(5))
            .run(async |flow: Flow| {
                let sure = flow.confirm("sure", "Sure?").await?;
                flow.finish(format!("sure: {sure}")).await
            })
    }
    /// Starts the setup
    #[rda::command(defer = off)]
    async fn setup(ctx: Ctx) -> rda::Result {
        ctx.start_flow(&asking(2)).await
    }
    let mut harness = FlowHarness::new(|router: Router| router.flows(asking(2)).register(setup));
    let started = harness.start("setup").send().await;

    // The older build, still running beside it, and one without the flow.
    for old in [true, false] {
        harness.restart_with(move |router: Router| {
            let router = router.flows(ticket()).register(setup);
            if old { router.flows(asking(1)) } else { router }
        });
        let answer = harness.click(&started, "Yes").send().await;
        assert_eq!(
            answer.reply().unwrap().content(),
            Some("This isn't available right now."),
            "old = {old}"
        );
        let state = harness.instance(&started).await.unwrap();
        assert_eq!(state.status, FlowStatus::Running, "old = {old}");
    }

    harness.restart_with(|router: Router| router.flows(asking(2)).register(setup));
    let answer = harness.click(&started, "Yes").send().await;
    answer.assert_replied_with("sure: true");
    // A flow of an older version ends: its steps may not fit any more.
    let started = harness.start("setup").send().await;
    harness.restart_with(|router: Router| router.flows(asking(3)).register(setup));
    let answer = harness.click(&started, "Yes").send().await;
    // The prompt loses its buttons, and the user is told.
    assert_eq!(answer.responses().len(), 2);
    let told = answer.last_reply().unwrap();
    assert_eq!(told.content(), Some("This menu expired."));
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.status, FlowStatus::Failed);
}

#[tokio::test(start_paused = true)]
async fn the_flow_attribute_builds_a_shared_flow() {
    let (harness, _) = harness();
    let started = harness.start("start_survey").send().await;
    assert_eq!(started.reply().unwrap().content(), Some("Are you happy?"));
    // Shared: another user may answer.
    let answered = harness.click(&started, "Yes").user(7).send().await;
    let reply = answered.reply().unwrap();
    assert_eq!(
        reply.callback_type(),
        Some(InteractionCallbackType::UpdateMessage)
    );
    assert_eq!(reply.content(), Some("happy: true, answers: 1"));
    let state = harness.instance(&started).await.unwrap();
    assert_eq!((state.name.as_str(), state.version), ("survey", 2));
    assert_eq!(state.owner, None);
}

#[tokio::test(start_paused = true)]
async fn a_shared_flow_says_that_someone_else_fills_in_its_form() {
    fn topics() -> FlowDef {
        FlowBuilder::new("topics", 1)
            .shared()
            .run(async |flow: Flow| {
                flow.ask("start", |ui| {
                    ui.content("A topic?").buttons([("Suggest", "go")]);
                })
                .await?;
                let topic: Detail = flow.modal("topic").await?;
                flow.finish(topic.text).await
            })
    }
    /// Asks for topics
    #[rda::command(defer = off)]
    async fn ask_topics(ctx: Ctx) -> rda::Result {
        ctx.start_flow(&topics()).await
    }
    let harness = FlowHarness::new(|router: Router| router.flows(topics()).register(ask_topics));
    let started = harness.start("ask_topics").send().await;
    let first = harness.click(&started, "Suggest").user(7).send().await;
    assert!(first.modal().is_some());

    let second = harness.click(&started, "Suggest").user(8).send().await;
    assert!(second.modal().is_none());
    let note = second.reply().unwrap();
    assert!(note.ephemeral());
    assert_eq!(
        note.content(),
        Some("Someone else is filling in a form here. Try again in a moment.")
    );
}

/// Asks for a size; its form refuses what is not a number.
fn sizes() -> FlowDef {
    #[derive(rda::Modal, Serialize, Deserialize)]
    #[modal(title = "Size")]
    struct Size {
        #[input(label = "Size", max = 10)]
        size: u8,
    }
    FlowBuilder::new("sizes", 1).run(async |flow: Flow| {
        flow.ask("start", |ui| {
            ui.content("Ready?").buttons([("Go", "go")]);
        })
        .await?;
        let form: Size = flow.modal("size").await?;
        if !flow.confirm("sure", format!("{}?", form.size)).await? {
            return flow.finish("No size.").await;
        }
        flow.finish(format!("Size {}.", form.size)).await
    })
}

/// Asks only the user
#[rda::command(ephemeral)]
async fn pick_size(ctx: Ctx) -> rda::Result {
    ctx.start_flow(&sizes()).await
}

/// Asks in a form first
#[rda::command(ephemeral, defer = off)]
async fn form_first(ctx: Ctx) -> rda::Result {
    ctx.start_flow(&form_flow()).await
}

fn form_flow() -> FlowDef {
    FlowBuilder::new("form", 1).run(async |flow: Flow| {
        let detail: Detail = flow.modal("detail").await?;
        flow.finish(detail.text).await
    })
}

fn size_harness() -> FlowHarness {
    FlowHarness::new(|router: Router| {
        router
            .flows((sizes(), form_flow()))
            .register(pick_size)
            .register(form_first)
    })
}

#[tokio::test(start_paused = true)]
async fn a_closed_modal_opens_again_with_its_button() {
    let (harness, effects) = harness();
    let started = harness.start("open_ticket").send().await;
    let form = harness.click(&started, "Basic").send().await;
    assert!(form.modal().is_some());

    // The user closed it and clicks again, on the same button first.
    harness.advance(Duration::from_secs(5)).await;
    let again = harness.click(&started, "Basic").send().await;
    assert!(again.modal().is_some(), "{again:?}");
    // The form of the first click may still be open on another device.
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.steps, ["number", "plan"]);
    assert_eq!(state.waiting_for.as_deref(), Some("detail"));

    // Another button is another answer.
    harness.advance(Duration::from_secs(5)).await;
    let pro = harness.click(&started, "Pro").send().await;
    assert!(pro.modal().is_some(), "{pro:?}");
    let done = harness.submit(&pro, &[("text", "Late")]).send().await;
    done.assert_replied_with("Ticket 1 (pro): Late");
    assert_eq!(effects.numbers.load(Ordering::SeqCst), 1);
    assert_eq!(effects.created.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn the_form_opened_before_still_answers() {
    let (harness, _) = harness();
    let started = harness.start("open_ticket").send().await;
    let first = harness.click(&started, "Basic").send().await;
    harness.advance(Duration::from_secs(5)).await;
    harness.click(&started, "Basic").send().await;
    let done = harness.submit(&first, &[("text", "First")]).send().await;
    done.assert_replied_with("Ticket 1 (basic): First");
}

#[tokio::test(start_paused = true)]
async fn a_refused_modal_value_lets_the_user_try_again() {
    let harness = size_harness();
    let started = harness.start("pick_size").send().await;
    let form = harness.click(&started, "Go").send().await;
    let refused = harness
        .submit(&form, &[("size", "many")])
        .on_message(PROMPT_MESSAGE)
        .send()
        .await;
    let reply = refused.reply().unwrap();
    assert!(reply.ephemeral());
    assert!(reply.content().unwrap().starts_with('❌'), "{reply:?}");
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.status, FlowStatus::Running);
    assert_eq!(state.waiting_for.as_deref(), Some("size"));

    harness.advance(Duration::from_secs(5)).await;
    let form = harness.click(&started, "Go").send().await;
    let asked = harness.submit(&form, &[("size", "7")]).send().await;
    assert_eq!(asked.reply().unwrap().content(), Some("7?"));
}

#[tokio::test(start_paused = true)]
async fn a_flow_of_an_ephemeral_command_stays_private() {
    let harness = size_harness();
    let form = harness.start("form_first").send().await;
    let done = harness.submit(&form, &[("text", "Secret")]).send().await;
    let reply = done.reply().unwrap();
    assert_eq!(reply.content(), Some("Secret"));
    assert!(reply.ephemeral(), "{reply:?}");
}

#[tokio::test(start_paused = true)]
async fn a_flow_confirms_in_the_users_language() {
    let harness = size_harness();
    let started = harness.start("pick_size").locale("de").send().await;
    let form = harness.click(&started, "Go").locale("de").send().await;
    let asked = harness
        .submit(&form, &[("size", "7")])
        .locale("de")
        .send()
        .await;
    let sent = asked.reply().unwrap().sent().unwrap();
    assert!(sent.button("Ja").is_some() && sent.button("Nein").is_some());
    // What was on the prompt before goes away.
    let message = asked.reply().unwrap().message().unwrap();
    assert_eq!(message["embeds"], serde_json::json!([]));
}

/// Asks with an embed and ends with a text.
fn invitation() -> FlowDef {
    FlowBuilder::new("invitation", 1)
        .idle(mins(5))
        .run(async |flow: Flow| {
            flow.ask("sure", |ui| {
                ui.embed(Embed::new().title("Take part?"));
                ui.buttons([("Yes", "yes")]);
            })
            .await?;
            flow.finish("Thank you.").await
        })
}

/// Invites to an event
#[rda::command(defer = off)]
async fn invite(ctx: Ctx) -> rda::Result {
    ctx.start_flow(&invitation()).await
}

#[tokio::test(start_paused = true)]
async fn the_end_of_a_flow_leaves_nothing_of_the_last_prompt() {
    let harness = FlowHarness::new(|router: Router| router.flows(invitation()).register(invite));
    let started = harness.start("invite").send().await;
    let done = harness.click(&started, "yes").send().await;
    let message = done.reply().unwrap().message().unwrap();
    assert_eq!(message["content"], "Thank you.");
    assert_eq!(message["embeds"], serde_json::json!([]));
    assert_eq!(message["components"], serde_json::json!([]));
}

/// Asks for the order it was started with.
fn repeat_order() -> FlowDef {
    FlowBuilder::new("repeat_order", 1).run(async |flow: Flow| {
        let (dish, count): (String, u32) = flow.input()?;
        let answer = flow
            .ask("extras", |ui| {
                ui.content(format!("{count}x {dish}. Any extras?"));
                ui.select("extras", |id| {
                    let extras = [("Ice", "1"), ("Straw", "2"), ("Lemon", "3")];
                    let extras = extras.map(|(label, value)| SelectOption::new(label, value));
                    Select::string(id).options(extras).max(3)
                });
            })
            .await?;
        let extras: Vec<u8> = answer.values_as()?;
        let wrong = answer.values_as::<bool>().is_err();
        flow.finish(format!("{count}x {dish} with {extras:?}, {wrong}"))
            .await
    })
}

/// Orders again
#[rda::command(defer = off)]
async fn order_again(ctx: Ctx) -> rda::Result {
    ctx.start_flow_with(&repeat_order(), &("Tea", 2)).await
}

#[tokio::test(start_paused = true)]
async fn a_flow_keeps_its_input_and_reads_the_chosen_values() {
    let mut harness =
        FlowHarness::new(|router: Router| router.flows(repeat_order()).register(order_again));
    let started = harness.start("order_again").send().await;
    let reply = started.reply().unwrap();
    assert_eq!(reply.content(), Some("2x Tea. Any extras?"));
    // The input comes from the store, not from the process that started it.
    harness.restart();
    let done = harness.select(&started, "extras", &["1", "3"]).send().await;
    assert_eq!(
        done.reply().unwrap().content(),
        Some("2x Tea with [1, 3], true")
    );
}
