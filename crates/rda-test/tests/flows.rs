//! Flows: steps that survive a restart, `once` results replayed instead
//! of run again, timeouts, stale and forged answers.

#![cfg(feature = "gateway")]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rda::flow::{Flow, FlowBuilder, FlowDef, FlowTimeouts};
use rda::interaction::ctx::Ctx;
use rda::interaction::router::Router;
use rda::jobs::Jobs;
use rda::store::Store;
use rda_base::time::{Clock, JumpKind, Wall, mins};
use rda_http::route::Method;
use rda_rt::crypto::{CustomIdSigner, SigningKey};
use rda_rt::test::TestClock;
use rda_test::bot::{TestBot, TestOutcome};
use rda_test::mock::MockResponse;
use serde::{Deserialize, Serialize};

const MESSAGE: u64 = 900;
const EDIT: &str = "/channels/{channel_id}/messages/{message_id}";
const EDITED: &str = r#"{"id": "900", "channel_id": "10", "author": {"id": "3", "username": "bot",
    "discriminator": "0"}, "content": "", "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null,
    "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
    "embeds": [], "pinned": false, "type": 0}"#;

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
            let plan = flow
                .choose(
                    "plan",
                    format!("Ticket {number}: which plan?"),
                    &[("Basic", "basic"), ("Pro", "pro")],
                )
                .await?;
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

struct Setup {
    clock: TestClock,
    store: Store,
    effects: Arc<Effects>,
}

impl Setup {
    fn new() -> Self {
        let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
        let store = Store::memory(Arc::new(clock.clone()));
        Self {
            clock,
            store,
            effects: Arc::default(),
        }
    }

    fn signer(&self) -> CustomIdSigner {
        CustomIdSigner::new(
            SigningKey::new('A', &[7; 32]).unwrap(),
            Arc::new(self.clock.clone()),
        )
    }

    /// A bot process: a fresh router on the shared store and key.
    fn bot(&self) -> TestBot {
        self.bot_with(|router| router)
    }

    /// A bot process whose router `more` adds to.
    fn bot_with(&self, more: impl FnOnce(Router) -> Router) -> TestBot {
        let (signer, store, effects) = (self.signer(), self.store.clone(), self.effects.clone());
        TestBot::new(move |router: Router| {
            more(router)
                .state(signer)
                .state(store)
                .state(effects)
                .flow(ticket())
                .flow(survey)
                .register(open_ticket)
                .register(start_survey)
        })
    }
}

/// The custom ID of button `index` of the message `outcome` sent.
fn button(outcome: &TestOutcome, index: usize) -> String {
    let message = outcome.reply().and_then(|reply| reply.message()).unwrap();
    message
        .pointer(&format!("/components/0/components/{index}/custom_id"))
        .and_then(serde_json::Value::as_str)
        .expect("the message has the button")
        .to_owned()
}

/// The custom ID of the modal `outcome` showed.
fn modal_id(outcome: &TestOutcome) -> String {
    let modal = outcome.modal().expect("a modal was shown");
    modal["custom_id"].as_str().unwrap().to_owned()
}

#[tokio::test(start_paused = true)]
async fn a_flow_survives_a_restart_between_its_steps() {
    let setup = Setup::new();
    let bot = setup.bot();
    let started = bot.slash("open_ticket").send().await;
    let reply = started.reply().unwrap();
    assert_eq!(reply.callback_type(), Some(4));
    assert_eq!(reply.content(), Some("Ticket 1: which plan?"));
    let pro = button(&started, 1);
    assert!(pro.starts_with("f:") && pro.len() <= 100, "{pro}");

    // The click is answered with the modal itself: never deferred.
    let clicked = bot.click(&pro, MESSAGE).send().await;
    assert!(!clicked.deferred());
    assert_eq!(clicked.responses().len(), 1);
    let modal = modal_id(&clicked);
    assert!(modal.starts_with("f:"), "{modal}");
    drop(bot);

    // Another process with the same store and key takes the submission.
    let bot = setup.bot();
    let submitted = bot
        .submit(&modal, &[("text", "The printer is on fire")])
        .send()
        .await;
    assert_eq!(
        submitted.reply().unwrap().content(),
        Some("Ticket 1 (pro): The printer is on fire")
    );
    // Three runs of the body, each `once` ran one time.
    assert_eq!(setup.effects.numbers.load(Ordering::SeqCst), 1);
    assert_eq!(setup.effects.created.load(Ordering::SeqCst), 1);

    // The finished flow answers nothing more.
    let again = bot.click(&pro, MESSAGE).send().await;
    assert!(
        again
            .replies()
            .any(|reply| reply.content() == Some("This menu expired."))
    );
    assert_eq!(setup.effects.created.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_flow_times_out() {
    let setup = Setup::new();
    let bot = setup.bot();
    let started = bot.slash("open_ticket").send().await;
    let basic = button(&started, 0);

    setup
        .clock
        .jump_wall(JumpKind::Forward, Duration::from_secs(6 * 60));
    let late = bot.click(&basic, MESSAGE).send().await;
    assert!(late.modal().is_none());
    // The prompt loses its buttons and the user is told why.
    let update = late.reply().unwrap();
    assert_eq!(update.callback_type(), Some(7));
    assert_eq!(
        update.message().unwrap()["components"],
        serde_json::json!([])
    );
    let note = late.replies().nth(1).unwrap();
    assert!(note.ephemeral());
    assert_eq!(note.content(), Some("This menu expired."));

    // Even well within the old idle time again, it stays ended.
    let again = bot.click(&basic, MESSAGE).send().await;
    assert!(again.modal().is_none());
    assert_eq!(setup.effects.created.load(Ordering::SeqCst), 0);

    // Past the signature's grace hour the ID itself has expired.
    setup
        .clock
        .jump_wall(JumpKind::Forward, Duration::from_secs(2 * 60 * 60));
    let much_later = bot.click(&basic, MESSAGE).send().await;
    assert!(
        much_later
            .replies()
            .any(|reply| reply.content() == Some("This menu expired."))
    );
}

#[tokio::test(start_paused = true)]
async fn forged_and_foreign_answers_are_refused() {
    let setup = Setup::new();
    let bot = setup.bot();
    let started = bot.slash("open_ticket").send().await;
    let basic = button(&started, 0);
    let (body, signature) = basic.rsplit_once('~').unwrap();

    // Another action with the original signature, a made-up ID, and the
    // real ID in another guild.
    let forged_action = format!("{}~{signature}", body.replace(":basic", ":admin"));
    let made_up = format!("f:AAAAAAAAAAA:1:basic~A{}", "B".repeat(16));
    for (id, guild) in [
        (forged_action, None),
        (made_up, None),
        (basic.clone(), Some(77)),
    ] {
        let mut click = bot.click(&id, MESSAGE);
        if let Some(guild) = guild {
            click = click.guild(guild);
        }
        let clicked = click.send().await;
        let reply = clicked.reply().unwrap();
        assert!(reply.ephemeral());
        assert_eq!(reply.content(), Some("This button is no longer valid."));
    }

    // Another user may not answer.
    let other = bot.click(&basic, MESSAGE).user(7).send().await;
    assert_eq!(
        other.reply().unwrap().content(),
        Some("This menu isn't yours.")
    );

    // The owner still can, once; a second click on the same prompt is
    // acknowledged and ignored.
    let first = bot.click(&basic, MESSAGE).send().await;
    assert!(first.modal().is_some());
    let second = bot.click(&basic, MESSAGE).send().await;
    assert!(second.modal().is_none());
    assert_eq!(second.responses().len(), 1);
    assert_eq!(second.responses()[0].callback_type(), Some(6));
}

#[tokio::test(start_paused = true)]
async fn a_timeout_job_ends_a_flow_nobody_answers() {
    let setup = Setup::new();
    let jobs = Jobs::new(setup.store.clone()).register(FlowTimeouts);
    let bot = setup.bot_with(|router| router.state(jobs.clone()));
    bot.discord()
        .respond_always(Method::Patch, EDIT, MockResponse::json(200, EDITED));
    let started = bot.slash("open_ticket").send().await;
    let clicked = bot
        .click(&button(&started, 0), MESSAGE)
        .channel(10)
        .send()
        .await;
    let modal = modal_id(&clicked);

    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let worker = tokio::spawn(jobs.worker().http(bot.http().clone()).run(async move {
        let _ = stopped.await;
    }));
    setup.clock.sleep(Duration::from_secs(4 * 60)).await;
    assert!(bot.discord().calls_to(Method::Patch, EDIT).is_empty());
    setup.clock.sleep(Duration::from_secs(2 * 60)).await;
    // The prompt's message loses its components without any click.
    let edits = bot.discord().calls_to(Method::Patch, EDIT);
    assert_eq!(edits.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&edits[0].body).unwrap();
    assert_eq!(body["components"], serde_json::json!([]));

    // The modal, still open on the user's screen, is refused.
    let late = bot.submit(&modal, &[("text", "Too late")]).send().await;
    assert_eq!(late.reply().unwrap().content(), Some("This menu expired."));
    assert_eq!(setup.effects.created.load(Ordering::SeqCst), 0);
    let _ = stop.send(());
    worker.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn the_flow_attribute_builds_a_shared_flow() {
    let setup = Setup::new();
    let bot = setup.bot();
    let started = bot.slash("start_survey").send().await;
    assert_eq!(started.reply().unwrap().content(), Some("Are you happy?"));
    let yes = button(&started, 0);
    // Shared: another user may answer.
    let answered = bot.click(&yes, MESSAGE).user(7).send().await;
    let reply = answered.reply().unwrap();
    assert_eq!(reply.callback_type(), Some(7));
    assert_eq!(reply.content(), Some("happy: true, answers: 1"));
}
