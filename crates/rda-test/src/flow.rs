//! [`FlowHarness`]: drives a [flow](mod@rda::flow) end to end, across its
//! turns, its deadlines and restarts of the bot.
//!
//! A flow spans several interactions: a command starts it, and every
//! click, choice or modal submission on one of its prompts runs it again
//! from the start, replaying the steps it recorded. The harness runs a
//! [`TestBot`] whose router has what flows need (a store, a custom ID
//! signer and [`Jobs`] running [`FlowTimeouts`]) and lets a test:
//!
//! - start a flow from a slash command ([`start`](FlowHarness::start));
//! - answer the prompt an outcome shows: click a button
//!   ([`click`](FlowHarness::click)), choose in a select
//!   ([`select`](FlowHarness::select)) or submit a modal
//!   ([`submit`](FlowHarness::submit)), as the starting user or, with
//!   [`Invocation::user`], as someone else;
//! - move the [test clock](FlowHarness::clock) past a prompt's deadline
//!   ([`advance`](FlowHarness::advance)) and run the timeout jobs that
//!   became due ([`run_due_jobs`](FlowHarness::run_due_jobs));
//! - restart the bot ([`restart`](FlowHarness::restart)): a new process
//!   with the same store and signing key, so the next answer is handled
//!   from the saved record alone;
//! - read where an instance stands ([`instance`](FlowHarness::instance)).
//!
//! Run it with paused tokio time (`#[tokio::test(start_paused = true)]`),
//! so moving the clock fires timers at once.
//!
//! ```no_run
//! use rda::flow::{Flow, FlowBuilder, FlowDef, FlowStatus};
//! use rda::interaction::ctx::Ctx;
//! use rda_test::flow::FlowHarness;
//!
//! fn survey() -> FlowDef {
//!     FlowBuilder::new("survey", 1).run(async |flow: Flow| {
//!         let happy = flow.confirm("happy", "Are you happy?").await?;
//!         flow.finish(format!("happy: {happy}")).await
//!     })
//! }
//!
//! /// Starts the survey
//! #[rda::command]
//! async fn start_survey(ctx: Ctx) -> rda::Result {
//!     ctx.start_flow(&survey()).await
//! }
//!
//! # async fn example() {
//! let mut harness = FlowHarness::new(|router| router.flows(survey()).register(start_survey));
//! let prompt = harness.start("start_survey").send().await;
//! assert_eq!(prompt.reply().unwrap().content(), Some("Are you happy?"));
//! // A new process answers the prompt from the saved record.
//! harness.restart();
//! let done = harness.click(&prompt, "yes").send().await;
//! done.assert_replied_with("happy: true");
//! let state = harness.instance(&prompt).await.unwrap();
//! assert_eq!(state.status, FlowStatus::Finished);
//! # }
//! ```

use std::sync::Arc;
use std::time::Duration;

use rda::flow::{FLOW_PREFIX, FlowSnapshot, FlowTimeouts};
use rda::interaction::router::Router;
use rda::jobs::{DrainReport, Jobs};
use rda::store::Store;
use rda_base::time::Wall;
use rda_http::route::Method;
use rda_model::id::MessageId;
use rda_rt::crypto::{CustomIdSigner, SigningKey};
use rda_rt::test::TestClock;
use serde_json::Value;

use crate::bot::{Invocation, TestBot, TestOutcome};
use crate::mock::MockResponse;

/// The wall time the clock of [`FlowHarness::new`] starts at: 2027-01-15,
/// 08:00 UTC.
pub const START: Wall = Wall::from_unix_millis(1_800_000_000_000);

/// The message ID the mock gives every message the bot sends. The answers to
/// a prompt name it as the message they were clicked on.
pub const PROMPT_MESSAGE: MessageId = match MessageId::new(900) {
    Some(id) => id,
    None => unreachable!(),
};

/// The secret of the harness's custom ID signing key. The same key is
/// used after a restart, so the components of earlier prompts verify.
const SECRET: [u8; 32] = [7; 32];

/// The route the flow timeouts edit a prompt's message on.
const EDIT_MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";

/// The message the mock returns for an edit.
const EDITED: &str = r#"{"id": "900", "channel_id": "43", "author": {"id": "3", "username": "bot",
    "discriminator": "0"}, "content": "", "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null,
    "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
    "embeds": [], "pinned": false, "type": 0}"#;

/// The routes of the bot under test, applied again on every restart.
type Routes = Arc<dyn Fn(Router) -> Router + Send + Sync>;

/// A bot with flows under test, and the store, clock and jobs that
/// outlive its restarts. See the [module docs](self).
pub struct FlowHarness {
    clock: TestClock,
    store: Store,
    routes: Routes,
    jobs: Jobs,
    bot: TestBot,
}

impl std::fmt::Debug for FlowHarness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlowHarness").finish_non_exhaustive()
    }
}

impl FlowHarness {
    /// A harness whose bot has the router `routes` builds (register the
    /// flows and the commands that start them there), on a store in
    /// memory and a [`TestClock`] that starts at [`START`].
    ///
    /// The router gets the harness's [`Store`], a [`CustomIdSigner`] and
    /// [`Jobs`] running [`FlowTimeouts`] before `routes` runs; `routes`
    /// may add other shared values, but not another store, signer or
    /// jobs. `routes` runs again for every [`restart`](Self::restart).
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime.
    pub fn new(routes: impl Fn(Router) -> Router + Send + Sync + 'static) -> Self {
        let clock = TestClock::new(START);
        let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
        Self::with_store(clock, store, routes)
    }

    /// A harness like [`new`](Self::new) on `store`, timed by `clock`:
    /// for flows kept in a file (rda-store's `LocalStore`) or another
    /// backend. Build `store` with `clock`, so its records expire in the
    /// test's time.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime.
    pub fn with_store(
        clock: TestClock,
        store: Store,
        routes: impl Fn(Router) -> Router + Send + Sync + 'static,
    ) -> Self {
        let routes: Routes = Arc::new(routes);
        let jobs = Jobs::new(store.clone()).register(FlowTimeouts);
        let bot = start_bot(&clock, &store, &jobs, &routes);
        Self {
            clock,
            store,
            routes,
            jobs,
            bot,
        }
    }

    /// The bot of the current process, for interactions the harness has
    /// no shortcut for and for the [mock](TestBot::discord)'s calls.
    pub fn bot(&self) -> &TestBot {
        &self.bot
    }

    /// The clock the store and the signer read; it outlives restarts.
    pub fn clock(&self) -> &TestClock {
        &self.clock
    }

    /// The store the flows are kept in; it outlives restarts.
    pub fn store(&self) -> &Store {
        &self.store
    }

    /// The jobs of the current process, which run [`FlowTimeouts`].
    pub fn jobs(&self) -> &Jobs {
        &self.jobs
    }

    /// Starts the slash command `name`, whose handler starts a flow. Add
    /// options or another user to the returned invocation, then
    /// [`send`](Invocation::send) it; its outcome shows the flow's first
    /// prompt.
    pub fn start(&self, name: &str) -> Invocation<'_> {
        self.bot.slash(name)
    }

    /// Clicks the button of the flow prompt `prompt` shows whose action
    /// (the value the flow named it with, as in
    /// [`Flow::choose`](rda::flow::Flow::choose)) or, if no action
    /// matches, whose label is `button`.
    ///
    /// The prompt is the last message of `prompt` with flow components:
    /// the reply to a command, the update after a click, or the edit
    /// after a slow step.
    ///
    /// # Panics
    ///
    /// When `prompt` shows no flow button with that action or label; the
    /// message lists the buttons and selects it has.
    #[track_caller]
    pub fn click(&self, prompt: &TestOutcome, button: &str) -> Invocation<'_> {
        let components = flow_components(prompt);
        let buttons = || components.iter().filter(|component| !component.select);
        let found = buttons()
            .find(|component| component.action == button)
            .or_else(|| buttons().find(|component| component.label.as_deref() == Some(button)));
        let Some(found) = found else {
            let (shown, hint) = (shown(&components), prompt.hint());
            panic!("the prompt has no flow button {button:?}; it shows {shown}{hint}");
        };
        self.bot.click(&found.custom_id, PROMPT_MESSAGE)
    }

    /// Chooses `values` in the select of the flow prompt `prompt` shows
    /// whose action is `select` (the name given to
    /// [`Ui::select`](rda::interaction::view::Ui::select)). See
    /// [`click`](Self::click) for which message is the prompt.
    ///
    /// # Panics
    ///
    /// When `prompt` shows no flow select with that action; the message
    /// lists the buttons and selects it has.
    #[track_caller]
    pub fn select(&self, prompt: &TestOutcome, select: &str, values: &[&str]) -> Invocation<'_> {
        let components = flow_components(prompt);
        let Some(found) = components
            .iter()
            .find(|component| component.select && component.action == select)
        else {
            let (shown, hint) = (shown(&components), prompt.hint());
            panic!("the prompt has no flow select {select:?}; it shows {shown}{hint}");
        };
        self.bot.select(&found.custom_id, PROMPT_MESSAGE, values)
    }

    /// Submits the modal `prompt` shows, with text input `fields` as
    /// `(custom_id, value)`; the custom IDs are the field names of the
    /// [`Modal`](rda::interaction::modal::Modal) type.
    ///
    /// Discord sends the prompt's message with a modal that a click opened.
    /// Add it with [`on_message`](Invocation::on_message) and
    /// [`PROMPT_MESSAGE`] where it matters: when the flow updates the prompt,
    /// or refuses a value and lets the user open the modal again.
    ///
    /// # Panics
    ///
    /// When `prompt` shows no flow modal; the message says what the bot
    /// sent instead.
    #[track_caller]
    pub fn submit(&self, prompt: &TestOutcome, fields: &[(&str, &str)]) -> Invocation<'_> {
        let Some(custom_id) = modal_id(prompt) else {
            let (sent, hint) = (prompt.responses(), prompt.hint());
            panic!("the bot opened no flow modal; it sent {sent:?}{hint}");
        };
        self.bot.submit(&custom_id, fields)
    }

    /// Moves the clock forward by `by`: wall time, which flow deadlines
    /// and custom ID expiry read, and tokio's paused time. Follow it with
    /// [`run_due_jobs`](Self::run_due_jobs) to end the flows whose
    /// deadline passed, or with an answer to see it refused as late.
    ///
    /// # Panics
    ///
    /// When tokio time is not paused.
    pub async fn advance(&self, by: Duration) {
        self.clock.advance(by).await;
    }

    /// Runs the jobs that are due, among them the [`FlowTimeouts`] of
    /// prompts whose deadline passed: each ends its flow and removes the
    /// components of the prompt's message (see the
    /// [mock](TestBot::discord)'s `PATCH` calls to
    /// `/channels/{channel_id}/messages/{message_id}`).
    ///
    /// # Panics
    ///
    /// When the store fails, which the stores tests use do not.
    pub async fn run_due_jobs(&self) -> DrainReport {
        self.jobs
            .drain(self.bot.http().clone())
            .run()
            .await
            .expect("the due jobs run")
    }

    /// Simulates a restart of the bot: drops the current process (its
    /// router, its per-instance locks and its jobs) and starts a new one
    /// with the same routes, store, clock and signing key. A handler that
    /// still runs ends where it is, as in a crash. The answers
    /// sent afterwards are handled from the flow records alone.
    pub fn restart(&mut self) {
        self.restart_with_routes(Arc::clone(&self.routes));
    }

    /// Restarts like [`restart`](Self::restart) with the router `routes`
    /// builds from now on: for a deploy that changed a flow, such as one
    /// whose version was raised.
    pub fn restart_with(&mut self, routes: impl Fn(Router) -> Router + Send + Sync + 'static) {
        self.restart_with_routes(Arc::new(routes));
    }

    /// Restarts like [`restart`](Self::restart) on the store `reopen`
    /// returns, which it calls after the current process and its store
    /// handle are dropped: for a store kept in a file, which one process
    /// at a time may open.
    ///
    /// # Panics
    ///
    /// When the old store is still open elsewhere and `reopen` panics
    /// because of it: drop other handles to it first.
    pub fn restart_on(&mut self, reopen: impl FnOnce(&TestClock) -> Store) {
        // Every handle to the old store goes first: the process's bot and
        // jobs hold some. The stand-ins only live until the reopened store
        // replaces them.
        self.bot.kill();
        let stand_in = Store::in_memory_with_clock(Arc::new(self.clock.clone()));
        self.bot = TestBot::new(|router| router);
        self.jobs = Jobs::new(stand_in.clone());
        self.store = stand_in;
        self.store = reopen(&self.clock);
        self.restart();
    }

    fn restart_with_routes(&mut self, routes: Routes) {
        self.bot.kill();
        self.routes = routes;
        self.jobs = Jobs::new(self.store.clone()).register(FlowTimeouts);
        self.bot = start_bot(&self.clock, &self.store, &self.jobs, &self.routes);
    }

    /// The ID of the flow instance whose prompt `prompt` shows, read from
    /// the custom IDs of its components or modal.
    pub fn instance_id(&self, prompt: &TestOutcome) -> Option<String> {
        modal_id(prompt)
            .or_else(|| {
                flow_components(prompt)
                    .into_iter()
                    .next()
                    .map(|component| component.custom_id)
            })
            .and_then(|custom_id| {
                let body = custom_id.strip_prefix(FLOW_PREFIX)?;
                Some(body.split(':').next()?.to_owned())
            })
    }

    /// The saved state of the flow instance whose prompt `prompt` shows
    /// (see [`rda::flow::inspect`]); `None` when `prompt` shows no flow
    /// prompt or the store has no record of the instance.
    ///
    /// # Panics
    ///
    /// When the store fails or the record cannot be read.
    pub async fn instance(&self, prompt: &TestOutcome) -> Option<FlowSnapshot> {
        let id = self.instance_id(prompt)?;
        rda::flow::inspect(&self.store, &id)
            .await
            .expect("the flow record is readable")
    }
}

/// Starts a bot process on the shared `store` and key.
fn start_bot(clock: &TestClock, store: &Store, jobs: &Jobs, routes: &Routes) -> TestBot {
    let signer = CustomIdSigner::new(
        SigningKey::new('A', &SECRET).expect("a valid signing key"),
        Arc::new(clock.clone()),
    );
    let (store, jobs, routes) = (store.clone(), jobs.clone(), Arc::clone(routes));
    let bot = TestBot::new(move |router| routes(router.state(signer).state(store).state(jobs)));
    // The flow timeouts edit the prompt's message with the bot token.
    bot.discord()
        .respond_always(Method::Patch, EDIT_MESSAGE, MockResponse::json(200, EDITED));
    bot
}

/// A component of a flow prompt.
struct FlowComponent {
    custom_id: String,
    action: String,
    label: Option<String>,
    select: bool,
}

/// The flow components of the last message of `outcome` that has any.
fn flow_components(outcome: &TestOutcome) -> Vec<FlowComponent> {
    outcome
        .replies()
        .filter_map(|reply| reply.message())
        .map(|message| {
            let mut found = Vec::new();
            collect(&message["components"], &mut found);
            found
        })
        .filter(|found| !found.is_empty())
        .last()
        .unwrap_or_default()
}

/// The buttons and selects of a prompt, for the message of a failed test.
fn shown(components: &[FlowComponent]) -> String {
    if components.is_empty() {
        return "no flow buttons or selects".to_owned();
    }
    let names = components.iter().map(|component| {
        let kind = if component.select { "select" } else { "button" };
        match &component.label {
            Some(label) => format!("the {kind} {:?} ({label:?})", component.action),
            None => format!("the {kind} {:?}", component.action),
        }
    });
    names.collect::<Vec<_>>().join(", ")
}

/// Adds the flow components in `value` (nested rows and containers) to
/// `found`.
fn collect(value: &Value, found: &mut Vec<FlowComponent>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| collect(item, found)),
        Value::Object(object) => {
            if let Some(custom_id) = object.get("custom_id").and_then(Value::as_str)
                && let Some(action) = action(custom_id)
            {
                found.push(FlowComponent {
                    custom_id: custom_id.to_owned(),
                    action,
                    label: object
                        .get("label")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    // discord: developers/components/reference.mdx,
                    // "Component Types": 2 is a button, 3 and 5 to 8 are
                    // selects.
                    select: object.get("type").and_then(Value::as_u64) != Some(2),
                });
            }
            for key in ["components", "component", "accessory"] {
                if let Some(nested) = object.get(key) {
                    collect(nested, found);
                }
            }
        }
        _ => {}
    }
}

/// The action of the flow custom ID `custom_id`
/// (`f:{instance}:{prompt}:{action}~{signature}`).
fn action(custom_id: &str) -> Option<String> {
    let (body, _signature) = custom_id.strip_prefix(FLOW_PREFIX)?.rsplit_once('~')?;
    Some(body.splitn(3, ':').nth(2)?.to_owned())
}

/// The custom ID of the flow modal `outcome` shows.
fn modal_id(outcome: &TestOutcome) -> Option<String> {
    let custom_id = outcome.modal()?.get("custom_id")?.as_str()?;
    custom_id
        .starts_with(FLOW_PREFIX)
        .then(|| custom_id.to_owned())
}
