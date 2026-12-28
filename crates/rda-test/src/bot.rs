//! [`TestBot`]: runs a [`Router`] against [`MockDiscord`] and lets a test
//! use commands and components as a user would, then inspect the answers.
//!
//! A test sends a slash command or a click, the router runs its handler
//! exactly as in a real bot (with the same responder, error presentation
//! and panic handling), and the [`TestOutcome`] lists what was sent back to
//! Discord. Use it in a test with a paused tokio clock
//! (`#[tokio::test(start_paused = true)]`) so timers such as the automatic
//! defer run instantly.
//!
//! ```no_run
//! # async fn example() {
//! use rda::interaction::IncomingInteraction;
//! use rda_test::bot::TestBot;
//!
//! async fn ping(interaction: IncomingInteraction) -> rda::Result {
//!     interaction
//!         .responder
//!         .reply(rda_http::builders::Reply::new().content("pong"))
//!         .await?;
//!     Ok(())
//! }
//!
//! let bot = TestBot::new(|router| router.command("ping", ping));
//! let outcome = bot.slash("ping").send().await;
//! assert_eq!(outcome.reply().unwrap().content(), Some("pong"));
//! # }
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use rda::__private::{ErrorWatch, Onward};
use rda::__private::{InteractionHandler, InteractionWorker, WorkerConfig};
use rda::interaction::IncomingInteraction;
use rda::interaction::command::ResponseSettings;
use rda::interaction::router::Router;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};
use rda_gateway::shard::interaction::InteractionFrame;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::command::OptionKind;
use rda_model::id::marker::{
    AttachmentMarker, ChannelMarker, GuildMarker, MessageMarker, RoleMarker, SkuMarker, UserMarker,
};
use rda_model::id::{MessageId, ToId};
use rda_model::interaction::{ApplicationCommandOptionType, InteractionCallbackType};
use rda_model::json::FromJson as _;
use rda_model::monetization::Entitlement;
use rda_model::secret::Token;
use rda_model::user::Locale;
use rda_rt::tokio::{Cancellation, RealClock, TaskTracker, TokioRuntime};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::answers::{Answers, answer_interactions};
use crate::client::Waiting;
use crate::form::Form;
use crate::mock::{MockCall, MockDiscord, MockResponse, api_path, unanswered};
use crate::sent::{SentMessage, read_body};
use crate::servers::number;

pub(crate) const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
pub(crate) const FOLLOWUP: &str = "/webhooks/{webhook_id}/{webhook_token}";
pub(crate) const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";
pub(crate) const WEBHOOK_MESSAGE: &str =
    "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}";
pub(crate) const MESSAGE: &str = r#"{"id": "900", "channel_id": "10", "author": {"id": "3", "username": "bot",
    "discriminator": "0"}, "content": "", "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null,
    "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
    "embeds": [], "pinned": false, "type": 0}"#;
/// The ID of the message that answers an interaction first.
pub(crate) const MESSAGE_ID: u64 = 900;
/// The name of the user interactions come from.
pub(crate) const DEFAULT_USER_NAME: &str = "tester";
const ENTITLEMENTS: &str = "/applications/{application_id}/entitlements";
const ENTITLEMENT: &str = "/applications/{application_id}/entitlements/{entitlement_id}";
const CONSUME: &str = "/applications/{application_id}/entitlements/{entitlement_id}/consume";
/// The ID of the first entitlement [`TestBot::grant_entitlement`] grants;
/// later ones count up from it.
const FIRST_GRANTED: u64 = 1_100_000_000_000_001_000;
/// The application ID the test bot uses.
pub const APPLICATION_ID: u64 = 3;
/// The user ID interactions come from unless set otherwise.
pub const DEFAULT_USER_ID: u64 = 42;
/// The channel interactions come from unless set otherwise (with
/// [`Invocation::channel`]); Discord names a channel for every
/// interaction but a PING.
pub const DEFAULT_CHANNEL_ID: u64 = 43;

/// A bot under test: a [`Router`] behind an interaction worker, talking to
/// a [`MockDiscord`].
pub struct TestBot {
    discord: MockDiscord,
    http: Http,
    worker: InteractionWorker,
    clock: Arc<dyn Clock>,
    done: tokio::sync::Mutex<mpsc::UnboundedReceiver<()>>,
    next_id: AtomicU64,
    /// The entitlements granted with `grant_entitlement`, as Discord
    /// would list them; shared with the mock's entitlement routes.
    entitlements: Granted,
    answers: Answers,
    errors: HandlerErrors,
    killed: Cancellation,
    /// The handlers and what they spawned.
    tracker: TaskTracker,
}

/// Entitlements granted to test users, in the order granted (so by ID).
type Granted = Arc<Mutex<Vec<Value>>>;

/// The errors that handlers ended with, by the ID of the interaction.
#[derive(Clone, Default)]
pub(crate) struct HandlerErrors(Arc<Mutex<BTreeMap<u64, String>>>);

impl HandlerErrors {
    /// What a bot needs among its shared values to note its errors here.
    pub(crate) fn watch(&self) -> ErrorWatch {
        let errors = Arc::clone(&self.0);
        ErrorWatch::new(move |id, error| {
            let mut errors = errors.lock().unwrap_or_else(PoisonError::into_inner);
            errors.insert(id.get(), describe(error));
        })
    }

    /// The error of the interaction `id`.
    fn of(&self, id: &str) -> Option<String> {
        let errors = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        errors.get(&id.parse().ok()?).cloned()
    }
}

/// The text of `error`, and a line for each cause that it leaves out.
fn describe(error: &rda::Error) -> String {
    let mut text = error.to_string();
    let first = error.source();
    let mut next = first.map(|source| source as &(dyn std::error::Error + 'static));
    while let Some(cause) = next {
        let cause_text = cause.to_string();
        if !text.contains(&cause_text) {
            text.push_str("\n  caused by: ");
            text.push_str(&cause_text);
        }
        next = cause.source();
    }
    text
}

impl std::fmt::Debug for TestBot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestBot").finish_non_exhaustive()
    }
}

/// Runs the router and reports when a handler finished (or was dropped at
/// its timeout).
struct Tracked {
    router: Router,
    done: mpsc::UnboundedSender<()>,
    /// Drops the handlers that still run; see [`TestBot::kill`].
    killed: Cancellation,
}

struct Notify(mpsc::UnboundedSender<()>);

impl Drop for Notify {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

impl InteractionHandler for Tracked {
    fn handle(&self, interaction: IncomingInteraction) -> BoxFuture<'static, ()> {
        let notify = Notify(self.done.clone());
        let work = self.router.handle(interaction);
        let killed = self.killed.clone();
        Box::pin(async move {
            killed.run_until_cancelled(work).await;
            drop(notify);
        })
    }

    fn settings(&self, interaction: &IncomingInteraction) -> ResponseSettings {
        self.router.settings(interaction)
    }

    fn handle_view(
        &self,
        interaction: IncomingInteraction,
        views: rda::interaction::view::Views,
    ) -> BoxFuture<'static, ()> {
        let notify = Notify(self.done.clone());
        let work = self.router.handle_view(interaction, views);
        let killed = self.killed.clone();
        Box::pin(async move {
            killed.run_until_cancelled(work).await;
            drop(notify);
        })
    }

    fn has_interaction_middleware(&self) -> bool {
        self.router.has_interaction_middleware()
    }

    fn enter(&self, interaction: IncomingInteraction, onward: Onward) -> BoxFuture<'static, ()> {
        // A middleware that stops the interaction runs no handler, whose
        // end would be reported.
        let stopped = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&stopped);
        let onward = Onward::new(move |interaction| {
            flag.store(false, Ordering::Relaxed);
            onward.run(interaction)
        });
        let work = self.router.enter(interaction, onward);
        let done = self.done.clone();
        Box::pin(async move {
            work.await;
            if stopped.load(Ordering::Relaxed) {
                let _ = done.send(());
            }
        })
    }
}

/// What a [`TestBot`] did with the interactions sent to it, from
/// [`TestBot::stats`]. The counts start at 0 when the bot is built.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TestStats {
    /// Interactions given to a command, a component or a form.
    pub handled: u64,
    /// Interactions that something waiting for them took, such as
    /// `wait_for_click`.
    pub claimed: u64,
    /// Payloads that could not be read at all; they were not answered.
    pub malformed: u64,
    /// Interactions of a type RDA does not handle; they were not answered.
    pub unknown_kind: u64,
    /// Handlers that panicked.
    pub panics: u64,
    /// Handlers that were stopped at their time limit.
    pub timeouts: u64,
    /// Interactions with a part that could not be read, whose handler ran
    /// without it.
    pub parse_partial: u64,
}

impl TestBot {
    /// A bot whose router `routes` builds. Must be called inside a tokio
    /// runtime.
    ///
    /// # Panics
    ///
    /// Outside a tokio runtime.
    pub fn new(routes: impl FnOnce(Router) -> Router) -> Self {
        let discord = MockDiscord::new();
        let answers = answer_interactions(&discord);
        let tracker = TaskTracker::new();
        // The REST client keeps its own tasks as long as it lives, so they
        // are none that a shutdown of the bot waits for.
        let runtime = TokioRuntime::new(TaskTracker::new());
        let (http, _task) = Http::builder(Token::new("test.token").expect("a valid test token"))
            .transport(discord.transport())
            .build(
                &runtime,
                Arc::new(rda_rt::test::TestClock::new(Wall::from_unix_millis(0))),
            )
            .expect("the test client builds");
        let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
        let (sender, receiver) = mpsc::unbounded_channel();
        let killed = Cancellation::new();
        let errors = HandlerErrors::default();
        let handler = Tracked {
            router: routes(Router::new(Arc::clone(&clock)).state(errors.watch())),
            done: sender,
            killed: killed.clone(),
        };
        let worker = InteractionWorker::new(
            http.clone(),
            handler,
            Arc::clone(&clock),
            tracker.clone(),
            {
                let mut config = WorkerConfig::default();
                // Collectors and awaited modals need the registry.
                config.waiters = Some(rda_gateway::waiter::Registry::new(Arc::clone(&clock)));
                config
            },
        );
        let entitlements = Granted::default();
        serve_entitlements(&discord, &entitlements);
        Self {
            discord,
            http,
            worker,
            clock,
            done: tokio::sync::Mutex::new(receiver),
            next_id: AtomicU64::new(1000),
            entitlements,
            answers,
            errors,
            killed,
            tracker,
        }
    }

    /// Gives every followup message an ID of its own, as Discord does and
    /// [`TestClient`](crate::client::TestClient) always does. Without it all
    /// messages that answer an interaction have the ID 900, which mixes them
    /// up in a bot that remembers messages by their ID (two questions at
    /// once, a poll sent as a followup).
    ///
    /// The first answer to an interaction keeps the ID 900.
    /// [`SentMessage::id`] tells the ID of a followup.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(bot: rda_test::bot::TestBot) {
    /// let bot = bot.own_message_ids();
    /// let out = bot.slash("quiz").answered().await;
    /// let question = out.last_reply().unwrap().sent().unwrap();
    /// let id = question.id.unwrap().get();
    /// bot.click("answer:1", id).send().await;
    /// # }
    /// ```
    #[must_use]
    pub fn own_message_ids(self) -> Self {
        self.answers.own_ids();
        self
    }

    /// Ends the handlers that still run where they are, like the end of
    /// the process would.
    pub(crate) fn kill(&self) {
        self.killed.cancel();
    }

    /// Grants `user` an entitlement to `sku`, as if they bought it, and
    /// returns it, the way Discord reports a purchase: a `PURCHASE`
    /// entitlement of [`APPLICATION_ID`], not consumed, not deleted and
    /// without start or end date. Each call grants a new entitlement with
    /// a higher ID.
    ///
    /// From then on the bot sees the purchase everywhere Discord shows it:
    ///
    /// - Interactions sent as `user` carry it in their `entitlements`
    ///   (in its current state), so `ctx.entitlements()` and SKU checks
    ///   find it.
    /// - The mock lists it for `GET /applications/{id}/entitlements`
    ///   (honouring `user_id`, `sku_ids`, `after`, `before`, `limit` and
    ///   `exclude_deleted`), so reconciliation and REST lookups find it,
    ///   and returns it for `GET /applications/{id}/entitlements/{id}`.
    /// - `POST .../consume` marks it consumed (`204`); an ID it never
    ///   granted gets Discord's Unknown Entitlement error (`10029`).
    ///
    /// Responses set for these routes with [`MockDiscord::respond`] or
    /// [`MockDiscord::respond_always`] still go first, to test failures. The bot runs no gateway, so
    /// nothing receives an `ENTITLEMENT_CREATE` event by itself: pass the
    /// returned entitlement to the code under test, for example to an
    /// `EntitlementEvents` stream given [`http`](Self::http) with
    /// `deliver(EntitlementChange::Created, entitlement, EntitlementSource::Gateway)`,
    /// or to a `ConsumableLedger`'s `redeem`.
    ///
    /// # Panics
    ///
    /// Only if the entitlement model stopped accepting the shape Discord
    /// documents for an entitlement, which this crate's tests catch.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(bot: rda_test::bot::TestBot) -> rda::Result {
    /// use rda::monetization::{ConsumableLedger, Redemption};
    /// use rda::store::Store;
    ///
    /// let coins = bot.grant_entitlement(5, 42);
    /// let store = Store::in_memory_with_clock(std::sync::Arc::new(rda_rt::tokio::RealClock::new()));
    /// let ledger = ConsumableLedger::new(store);
    /// let outcome = ledger.redeem(bot.http(), &coins, async |_| Ok(())).await?;
    /// assert_eq!(outcome, Redemption::Credited);
    /// # Ok(()) }
    /// ```
    pub fn grant_entitlement(
        &self,
        sku: impl ToId<SkuMarker>,
        user: impl ToId<UserMarker>,
    ) -> Entitlement {
        let sku = sku.to_id().get();
        let user = user.to_id().get();
        let mut granted = lock(&self.entitlements);
        let id = FIRST_GRANTED + granted.len() as u64;
        // discord: developers/resources/entitlement.mdx, "Entitlement
        // Structure"; type 1 is PURCHASE.
        let entitlement = json!({
            "id": id.to_string(),
            "sku_id": sku.to_string(),
            "application_id": APPLICATION_ID.to_string(),
            "user_id": user.to_string(),
            "type": 1,
            "deleted": false,
            "consumed": false,
            "starts_at": null,
            "ends_at": null,
        });
        granted.push(entitlement.clone());
        drop(granted);
        Entitlement::from_json(&mut entitlement.to_string().into_bytes())
            .expect("a granted entitlement parses")
    }

    /// The mock Discord, to add responses or look at every request.
    pub fn discord(&self) -> &MockDiscord {
        &self.discord
    }

    /// The bot's REST client, which talks to the mock Discord: for work
    /// that runs outside handlers, such as a job worker.
    pub fn http(&self) -> &Http {
        &self.http
    }

    /// Shuts the bot down as `Ctrl+C` does: `ctx.cancelled()` completes, and
    /// the handlers and the work they started with `ctx.spawn` get ten
    /// seconds to finish. Returns whether all of them did.
    ///
    /// Use it to test that work in the background stops in time and leaves
    /// nothing half done. Handlers answer nothing more after it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(bot: rda_test::bot::TestBot) {
    /// bot.slash("backup").send().await;
    /// assert!(bot.shut_down().await, "the backup did not stop");
    /// # }
    /// ```
    #[must_use = "tells whether all work ended in time"]
    pub async fn shut_down(&self) -> bool {
        let allowance = std::time::Duration::from_secs(10);
        self.tracker.shutdown(&*self.clock, allowance).await.is_ok()
    }

    /// The interaction worker's counters: handled, claimed, malformed and
    /// partly parsed interactions, panics and timeouts.
    pub fn stats(&self) -> TestStats {
        let stats = self.worker.stats();
        TestStats {
            handled: stats.handled,
            claimed: stats.claimed,
            malformed: stats.malformed,
            unknown_kind: stats.unknown_kind,
            panics: stats.panics,
            timeouts: stats.timeouts,
            parse_partial: stats.parse_partial,
        }
    }

    fn accept(&self, payload: &Value) {
        let mut payload = self.with_entitlements(payload);
        self.answers.accept(&mut payload);
        let frame = json!({"op": 0, "s": 1, "t": "INTERACTION_CREATE", "d": payload});
        let frame =
            InteractionFrame::new(0, Bytes::from(frame.to_string()), self.clock.mono(), None);
        self.worker.accept(frame);
    }

    /// `payload` with the entitlements granted to its user added to its
    /// `entitlements`, as Discord sends them.
    fn with_entitlements(&self, payload: &Value) -> Value {
        let mut payload = payload.clone();
        let user = payload
            .pointer("/member/user/id")
            .or_else(|| payload.pointer("/user/id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let granted: Vec<Value> = lock(&self.entitlements)
            .iter()
            .filter(|entitlement| {
                entitlement["deleted"] != Value::Bool(true)
                    && entitlement["user_id"].as_str() == user.as_deref()
            })
            .cloned()
            .collect();
        if !granted.is_empty() {
            match payload.get_mut("entitlements") {
                Some(Value::Array(list)) => list.extend(granted),
                _ => payload["entitlements"] = Value::Array(granted),
            }
        }
        payload
    }

    async fn run(&self, payload: Value) -> TestOutcome {
        // The ends of handlers that nothing waited for. A `send` that waits at
        // the same time has the lock, and gets them.
        if let Ok(mut done) = self.done.try_lock() {
            while done.try_recv().is_ok() {}
        }
        let before = self.discord.calls().len();
        let malformed = self.worker.stats().malformed;
        self.accept(&payload);
        // Nothing would run, and the wait below would never end.
        assert!(
            self.worker.stats().malformed == malformed,
            "this is not an interaction Discord sends, so no handler ran: {payload}"
        );
        let mut done = self.done.lock().await;
        let _ = done.recv().await;
        let calls = self.discord.calls().split_off(before);
        TestOutcome {
            error: self.errors.of(payload["id"].as_str().unwrap_or_default()),
            unanswered: unanswered(&calls),
            responses: calls.into_iter().filter_map(Response::from_call).collect(),
            origin: Value::Null,
        }
    }
}

fn lock(granted: &Granted) -> std::sync::MutexGuard<'_, Vec<Value>> {
    granted.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Answers the entitlement routes of `discord` from `granted`.
fn serve_entitlements(discord: &MockDiscord, granted: &Granted) {
    let list = Arc::clone(granted);
    discord.respond_with(
        Method::Get,
        ENTITLEMENTS,
        Arc::new(move |call| list_entitlements(&lock(&list), call)),
    );
    let one = Arc::clone(granted);
    discord.respond_with(
        Method::Get,
        ENTITLEMENT,
        Arc::new(move |call| match find(&mut lock(&one), call) {
            Some(entitlement) => MockResponse::json(200, entitlement.to_string()),
            None => unknown_entitlement(),
        }),
    );
    let consume = Arc::clone(granted);
    discord.respond_with(
        Method::Post,
        CONSUME,
        // discord: developers/resources/entitlement.mdx, "Consume an
        // Entitlement": 204, and the entitlement is listed consumed.
        Arc::new(move |call| match find(&mut lock(&consume), call) {
            Some(entitlement) => {
                entitlement["consumed"] = Value::Bool(true);
                MockResponse::no_content()
            }
            None => unknown_entitlement(),
        }),
    );
}

// discord: developers/topics/opcodes-and-status-codes.mdx, JSON error
// code 10029.
fn unknown_entitlement() -> MockResponse {
    MockResponse::error(404, 10029, "Unknown Entitlement")
}

/// The granted entitlement whose ID is in `call`'s path.
fn find<'a>(granted: &'a mut [Value], call: &MockCall) -> Option<&'a mut Value> {
    let path = api_path(call.path_and_query.split('?').next().unwrap_or_default());
    let id = path
        .split("/entitlements/")
        .nth(1)?
        .split('/')
        .next()?
        .to_owned();
    granted
        .iter_mut()
        .find(|entitlement| entitlement["id"].as_str() == Some(id.as_str()))
}

/// `GET /applications/{id}/entitlements` over `granted`.
// discord: developers/resources/entitlement.mdx, "List Entitlements":
// filters by user and SKUs, pages by `after`/`before`, at most `limit`
// (default 100), deleted ones only with `exclude_deleted=false`.
fn list_entitlements(granted: &[Value], call: &MockCall) -> MockResponse {
    let query = call
        .path_and_query
        .split_once('?')
        .map_or("", |(_, query)| query);
    let param = |name: &str| {
        query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == name).then(|| value.replace("%2C", ",").replace("%2c", ","))
        })
    };
    let number = |name: &str| param(name).and_then(|value| value.parse::<u64>().ok());
    let id = |entitlement: &Value| {
        entitlement["id"]
            .as_str()
            .and_then(|id| id.parse::<u64>().ok())
            .unwrap_or_default()
    };
    let user = param("user_id");
    let skus: Option<Vec<String>> =
        param("sku_ids").map(|list| list.split(',').map(str::to_owned).collect());
    let keep_deleted = param("exclude_deleted").as_deref() == Some("false");
    let (after, before) = (number("after"), number("before"));
    let limit = usize::try_from(number("limit").unwrap_or(100)).unwrap_or(100);
    let matching: Vec<&Value> = granted
        .iter()
        .filter(|entitlement| {
            let sku = entitlement["sku_id"].as_str().unwrap_or_default();
            (keep_deleted || entitlement["deleted"] != Value::Bool(true))
                && user
                    .as_deref()
                    .is_none_or(|user| entitlement["user_id"].as_str() == Some(user))
                && skus
                    .as_ref()
                    .is_none_or(|skus| skus.iter().any(|wanted| wanted == sku))
                // Only users hold granted entitlements.
                && param("guild_id").is_none()
                && after.is_none_or(|after| id(entitlement) > after)
                && before.is_none_or(|before| id(entitlement) < before)
        })
        .collect();
    // Without `after`, a `before` page holds the newest ones before it.
    let skip = if after.is_none() && before.is_some() {
        matching.len().saturating_sub(limit)
    } else {
        0
    };
    let page: Vec<&Value> = matching.into_iter().skip(skip).take(limit).collect();
    MockResponse::json(
        200,
        Value::from(page.into_iter().cloned().collect::<Vec<_>>()).to_string(),
    )
}

/// The user `id` as Discord sends it in resolved data.
pub(crate) fn sample_user(id: u64) -> Value {
    json!({
        "id": id.to_string(), "username": format!("user-{id}"), "discriminator": "0",
        "avatar": null, "global_name": null
    })
}

/// A server member without nickname or roles as Discord sends one in resolved
/// data, which has the user apart.
pub(crate) fn sample_member() -> Value {
    json!({
        "nick": null, "roles": [], "joined_at": "2026-01-01T00:00:00Z",
        "flags": 0, "pending": false, "permissions": "0"
    })
}

/// The role `id` as Discord sends it in resolved data.
pub(crate) fn sample_role(id: u64) -> Value {
    json!({
        "id": id.to_string(), "name": format!("role-{id}"), "color": 0,
        "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null},
        "hoist": false, "icon": null, "unicode_emoji": null, "position": 1,
        "permissions": "0", "managed": false, "mentionable": true, "flags": 0
    })
}

/// The channel `id` of type `kind` as Discord sends it in resolved data.
pub(crate) fn sample_channel(id: u64, kind: i64) -> Value {
    json!({
        "id": id.to_string(), "name": format!("channel-{id}"),
        "type": kind, "guild_id": "1", "parent_id": null, "permissions": "0",
        "nsfw": false, "flags": 0, "rate_limit_per_user": 0, "topic": null,
        "position": 0, "last_message_id": null
    })
}

/// The upload `id` of `size` bytes as Discord sends it in resolved data.
fn sample_attachment(id: u64, filename: &str, content_type: &str, size: usize) -> Value {
    json!({
        "id": id.to_string(), "filename": filename, "size": size,
        "url": format!("https://cdn.discordapp.com/attachments/1/{id}/{filename}"),
        "proxy_url": format!("https://media.discordapp.net/attachments/1/{id}/{filename}"),
        "content_type": content_type
    })
}

/// An interaction being put together; [`send`](Self::send) delivers it.
#[derive(Debug)]
#[must_use]
pub struct Invocation<'a> {
    bot: Target<'a>,
    payload: Value,
    /// JSON pointer to the options array options are added to (the leaf
    /// subcommand's).
    leaf: String,
    /// Whether the test said which roles the member has.
    roles_given: bool,
    /// The resolved objects the test has given itself, by kind and ID.
    given: BTreeSet<(String, u64)>,
    /// The form being filled in, for [`submit_form`](TestBot::submit_form).
    form: Option<Form>,
}

impl<'a> Invocation<'a> {
    fn new(bot: impl Into<Target<'a>>, kind: u8, data: Value) -> Self {
        let bot = bot.into();
        let next_id = match bot {
            Target::Bot(bot) => &bot.next_id,
            Target::Client(client) => &client.next_id,
        };
        let id = next_id.fetch_add(1, Ordering::Relaxed);
        let payload = json!({
            "id": id.to_string(),
            "application_id": APPLICATION_ID.to_string(),
            "type": kind,
            "token": format!("token-{id}"),
            "version": 1,
            "user": {"id": DEFAULT_USER_ID.to_string(), "username": DEFAULT_USER_NAME, "discriminator": "0"},
            "channel_id": DEFAULT_CHANNEL_ID.to_string(),
            "data": data,
        });
        Self {
            bot,
            payload,
            leaf: "/data/options".to_owned(),
            roles_given: false,
            given: BTreeSet::new(),
            form: None,
        }
    }

    /// Nests the options under the subcommand `path` (groups first).
    fn under(mut self, path: &[&str]) -> Self {
        for (depth, name) in path.iter().enumerate() {
            // The last name is the subcommand (1); earlier ones are groups (2).
            let kind = if depth + 1 == path.len() { 1 } else { 2 };
            if let Some(Value::Array(options)) = self.payload.pointer_mut(&self.leaf) {
                options.push(json!({"name": name, "type": kind, "options": []}));
            }
            self.leaf.push_str("/0/options");
        }
        self
    }

    /// Adds a slash command option (`value` is a string, number or bool).
    pub fn option(mut self, name: &str, value: impl Into<Value>) -> Self {
        let value = value.into();
        let kind = match &value {
            Value::Bool(_) => 5,
            Value::Number(number) if number.is_i64() || number.is_u64() => 4,
            Value::Number(_) => 10,
            _ => 3,
        };
        if let Some(Value::Array(options)) = self.payload.pointer_mut(&self.leaf) {
            options.push(json!({"name": name, "type": kind, "value": value}));
        }
        self
    }

    /// Adds an option of type `kind`, such as
    /// [`Mentionable`](rda_model::command::OptionKind::Mentionable), with
    /// `value`, for option types the other helpers do not cover. Add the
    /// objects it names with [`resolved`](Self::resolved).
    pub fn typed_option(
        mut self,
        name: &str,
        kind: impl Into<ApplicationCommandOptionType>,
        value: impl Into<Value>,
    ) -> Self {
        let kind = kind.into().value();
        if let Some(Value::Array(options)) = self.payload.pointer_mut(&self.leaf) {
            options.push(json!({"name": name, "type": kind, "value": value.into()}));
        }
        self
    }

    /// Puts `object` into the interaction's resolved data under `kind`
    /// (`"users"`, `"members"`, `"roles"`, `"channels"` or
    /// `"attachments"`) with the ID `id`, replacing what is there. Use it
    /// for objects with fields the typed helpers below do not set; Discord
    /// sends a member without `user`, so add the user as well.
    ///
    /// With a [`TestClient`](crate::client::TestClient) the objects are taken
    /// from its [`TestGuild`](crate::client::TestGuild) as far as it has them;
    /// one given here stays as it is.
    pub fn resolved(mut self, kind: &str, id: u64, object: Value) -> Self {
        self.given.insert((kind.to_owned(), id));
        self.sample(kind, id, object)
    }

    /// Puts `object` into the resolved data, for a server of the test to
    /// say more about it.
    fn sample(mut self, kind: &str, id: u64, object: Value) -> Self {
        self.payload["data"]["resolved"][kind][id.to_string()] = object;
        self
    }

    /// Adds a USER option naming `user`, with the user (username
    /// `user-<user>`) in the resolved data. For a server member, use
    /// [`member_option`](Self::member_option).
    pub fn user_option(self, name: &str, user: impl ToId<UserMarker>) -> Self {
        let user = user.to_id().get();
        self.typed_option(name, OptionKind::User, user.to_string())
            .sample("users", user, sample_user(user))
    }

    /// Adds a USER option naming `user` as a member of the server: the
    /// user (username `user-<user>`) and a membership without nickname
    /// or roles, joined on 2026-01-01, in the resolved data. Discord sends
    /// members only in servers; use it with [`guild`](Self::guild).
    pub fn member_option(self, name: &str, user: impl ToId<UserMarker>) -> Self {
        let user = user.to_id().get();
        self.user_option(name, user)
            .sample("members", user, sample_member())
    }

    /// Adds a ROLE option naming `role`, with the role (named
    /// `role-<role>`, no permissions) in the resolved data.
    pub fn role_option(self, name: &str, role: impl ToId<RoleMarker>) -> Self {
        let role = role.to_id().get();
        self.typed_option(name, OptionKind::Role, role.to_string())
            .sample("roles", role, sample_role(role))
    }

    /// Adds a CHANNEL option naming `channel` of type `kind`, with the
    /// partial channel (named `channel-<channel>`, in guild 1) Discord
    /// sends in the resolved data. Threads get thread metadata.
    pub fn channel_option(
        self,
        name: &str,
        channel: impl ToId<ChannelMarker>,
        kind: rda_model::channel::ChannelType,
    ) -> Self {
        let channel = channel.to_id().get();
        let mut object = sample_channel(channel, kind.value());
        if kind.is_thread() {
            object["thread_metadata"] = json!({
                "archived": false, "auto_archive_duration": 1440,
                "archive_timestamp": "2026-01-01T00:00:00Z", "locked": false
            });
        }
        self.typed_option(name, OptionKind::Channel, channel.to_string())
            .sample("channels", channel, object)
    }

    /// Adds an ATTACHMENT option naming the upload `attachment`, with the
    /// file `filename` of media type `content_type` (such as `image/png`)
    /// and 1024 bytes in the resolved data.
    pub fn attachment_option(
        self,
        name: &str,
        attachment: impl ToId<AttachmentMarker>,
        filename: &str,
        content_type: &str,
    ) -> Self {
        let attachment = attachment.to_id().get();
        let object = sample_attachment(attachment, filename, content_type, 1024);
        self.typed_option(name, OptionKind::Attachment, attachment.to_string())
            .sample("attachments", attachment, object)
    }

    /// Adds an ATTACHMENT option with a file that the command can read: one
    /// called `filename`, of media type `content_type`, with `content`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::ext::AttachmentExt as _;
    /// use rda::prelude::*;
    /// use rda_test::bot::TestBot;
    ///
    /// /// Counts the lines of a file
    /// #[command]
    /// async fn lines(ctx: Ctx, file: Attachment) -> Result {
    ///     let text = String::from_utf8(file.bytes(&ctx).await?)?;
    ///     ctx.reply(format!("{} lines", text.lines().count())).await?;
    ///     Ok(())
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let bot = TestBot::new(|router| router.register(lines));
    /// let used = bot.slash("lines");
    /// let used = used.attachment_file("file", "names.txt", "text/plain", "Ada\nGrace");
    /// used.send().await.assert_replied_with("2 lines");
    /// # }
    /// ```
    pub fn attachment_file(
        self,
        name: &str,
        filename: &str,
        content_type: &str,
        content: impl Into<Bytes>,
    ) -> Self {
        let id = self.new_id();
        let object = self.file(id, filename, content_type, content.into());
        self.typed_option(name, OptionKind::Attachment, id.to_string())
            .sample("attachments", id, object)
    }

    fn new_id(&self) -> u64 {
        let next_id = match self.bot {
            Target::Bot(bot) => &bot.next_id,
            Target::Client(client) => &client.next_id,
        };
        next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// The upload `id`, which the bot can download.
    fn file(&self, id: u64, filename: &str, content_type: &str, content: Bytes) -> Value {
        let object = sample_attachment(id, filename, content_type, content.len());
        let discord = match self.bot {
            Target::Bot(bot) => &bot.discord,
            Target::Client(client) => client.discord(),
        };
        for url in ["url", "proxy_url"] {
            discord.respond_file(object[url].as_str().unwrap_or_default(), content.clone());
        }
        object
    }

    /// Fills in a field of the form given to
    /// [`submit_form`](TestBot::submit_form), named by its label as the user
    /// reads it, or by its custom ID. It replaces what was in it.
    ///
    /// What the field takes depends on its kind:
    ///
    /// - a text input: a text or a number;
    /// - a menu, a radio group or a checkbox group: an option, by its label
    ///   or its value, or a list of them (`["Chat", "Voice"]`);
    /// - a menu of users, roles, members and roles, or channels: an ID, as a
    ///   number or an ID type, or a list of them. The interaction then has
    ///   these objects with sample data, a user in a server also as a
    ///   member; [`resolved`](Self::resolved) gives other ones. In a menu of
    ///   members and roles an ID is a user, unless `resolved` made it a role
    ///   before;
    /// - a checkbox: `true` or `false`;
    /// - a color picker: a [`Color`](rda_model::color::Color), or its number.
    ///
    /// Files are added with [`upload`](Self::upload).
    ///
    /// # Panics
    ///
    /// When this is no form, it has no such field or option, or the value is
    /// of the wrong kind.
    #[track_caller]
    pub fn field(mut self, name: &str, value: impl serde::Serialize) -> Self {
        let value = serde_json::to_value(value).expect("a value that JSON can hold");
        self.opened("field").fill(name, value);
        self.write_form();
        self
    }

    /// Uploads a file in the field `name` (its label or custom ID) of the
    /// form given to [`submit_form`](TestBot::submit_form): one called
    /// `filename`, of media type `content_type` (such as `image/png`) and
    /// with 1024 bytes that nobody can download; see
    /// [`upload_file`](Self::upload_file). Call it again for more files.
    ///
    /// # Panics
    ///
    /// When this is no form, or the field takes no files.
    #[track_caller]
    pub fn upload(mut self, name: &str, filename: &str, content_type: &str) -> Self {
        let id = self.new_id();
        self.opened("upload").upload(name, id);
        self.write_form();
        let object = sample_attachment(id, filename, content_type, 1024);
        self.sample("attachments", id, object)
    }

    /// As [`upload`](Self::upload), with a file that the bot can read:
    /// `content` is what it downloads.
    ///
    /// # Panics
    ///
    /// As [`upload`](Self::upload).
    #[track_caller]
    pub fn upload_file(
        mut self,
        name: &str,
        filename: &str,
        content_type: &str,
        content: impl Into<Bytes>,
    ) -> Self {
        let id = self.new_id();
        self.opened("upload_file").upload(name, id);
        self.write_form();
        let object = self.file(id, filename, content_type, content.into());
        self.sample("attachments", id, object)
    }

    #[track_caller]
    fn opened(&mut self, method: &str) -> &mut Form {
        self.form
            .as_mut()
            .unwrap_or_else(|| panic!("`{method}` is for a form: start with `submit_form`"))
    }

    /// Puts the form as it is now into the payload.
    fn write_form(&mut self) {
        if let Some(form) = &self.form {
            let in_guild = self.payload.get("guild_id").is_some();
            let data = &mut self.payload["data"];
            data["components"] = form.components();
            form.resolve(&mut data["resolved"], in_guild);
        }
    }

    /// Submits the form that `opened` shows, by the user who opened it.
    #[track_caller]
    fn submitting(bot: impl Into<Target<'a>>, opened: &TestOutcome) -> Self {
        let modal = opened.modal().unwrap_or_else(|| {
            let sent = opened.responses();
            panic!("the bot opened no form; it sent {sent:?}{}", opened.hint())
        });
        let data = json!({"custom_id": modal["custom_id"], "resolved": {}});
        let mut invocation = Self::new(bot, 5, data);
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Structure": `message` is there for a form that a
        // component of that message opened.
        let origin = opened.origin.as_object().into_iter().flatten();
        let own = ["id", "token", "type", "data"];
        for (key, value) in origin.filter(|(key, _)| !own.contains(&key.as_str())) {
            invocation.payload[key] = value.clone();
        }
        if invocation.payload.get("member").is_some()
            && let Value::Object(payload) = &mut invocation.payload
        {
            payload.remove("user");
        }
        invocation.roles_given = true;
        invocation.form = Some(Form::open(modal));
        invocation.write_form();
        invocation
    }

    /// Marks option `name` as the one being typed, with `typed` so far (an
    /// autocomplete request).
    pub fn focused(mut self, name: &str, typed: &str) -> Self {
        if let Some(Value::Array(options)) = self.payload.pointer_mut(&self.leaf) {
            options.push(json!({"name": name, "type": 3, "value": typed, "focused": true}));
        }
        self
    }

    /// Sends it as user `user`.
    pub fn user(mut self, user: impl ToId<UserMarker>) -> Self {
        let user = user.to_id().get();
        // In a guild the user is `member.user`; elsewhere `user`.
        if self.payload.get("member").is_some() {
            self.payload["member"]["user"]["id"] = Value::from(user.to_string());
        } else {
            self.payload["user"]["id"] = Value::from(user.to_string());
        }
        if let Some(Value::Array(entitlements)) = self.payload.get_mut("entitlements") {
            for entitlement in entitlements {
                entitlement["user_id"] = Value::from(user.to_string());
            }
        }
        self
    }

    /// Adds an entitlement to `sku` to the payload's `entitlements`, as
    /// Discord sends for a user who bought it: active, not consumed and
    /// without an end date. It belongs to the user who sends the
    /// interaction. Call it again for several SKUs; each entitlement has an
    /// ID of its own.
    pub fn entitlement(mut self, sku: impl ToId<SkuMarker>) -> Self {
        let sku = sku.to_id().get();
        // discord: developers/resources/entitlement.mdx, "Entitlement
        // Structure"; type 1 is PURCHASE.
        let given = self.payload["entitlements"].as_array().map_or(0, Vec::len) as u64;
        let user = self
            .payload
            .pointer("/member/user/id")
            .or_else(|| self.payload.pointer("/user/id"))
            .cloned();
        let entry = serde_json::json!({
            "id": (1_100_000_000_000_000_000 + given).to_string(),
            "user_id": user,
            "consumed": false,
            "sku_id": sku.to_string(),
            "application_id": APPLICATION_ID.to_string(),
            "type": 1,
            "deleted": false,
            "starts_at": null,
            "ends_at": null,
        });
        match self.payload.get_mut("entitlements") {
            Some(Value::Array(list)) => list.push(entry),
            _ => self.payload["entitlements"] = Value::Array(vec![entry]),
        }
        self
    }

    /// Sends it from a user whose Discord is set to `locale`, such as
    /// [`Locale::De`] or `"de"`.
    pub fn locale(mut self, locale: impl Into<Locale>) -> Self {
        self.payload["locale"] = Value::from(locale.into().value());
        self
    }

    /// Sends it with `locale` as the guild's preferred language
    /// (`guild_locale`), which Discord sends with interactions from a guild.
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Structure": `guild_locale`, if invoked in a guild.
    pub fn guild_locale(mut self, locale: impl Into<Locale>) -> Self {
        self.payload["guild_locale"] = Value::from(locale.into().value());
        self
    }

    /// Sends the interaction from channel `channel` (`channel_id`).
    pub fn channel(mut self, channel: impl ToId<ChannelMarker>) -> Self {
        let channel = channel.to_id().get();
        self.payload["channel_id"] = Value::from(channel.to_string());
        self
    }

    /// Sends the interaction from channel `channel` of kind `kind`: the
    /// `channel_id` and the partial `channel` object with its ID and
    /// type, which Discord sends with every interaction from a channel.
    /// Use it where the handler cares about the channel's kind (a thread,
    /// a DM); [`channel`](Self::channel) sends the ID alone.
    pub fn channel_of_kind(
        mut self,
        channel: impl ToId<ChannelMarker>,
        kind: rda_model::channel::ChannelType,
    ) -> Self {
        let channel = channel.to_id().get();
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Structure": `channel` is a partial channel object.
        self.payload["channel_id"] = Value::from(channel.to_string());
        self.payload["channel"] = json!({"id": channel.to_string(), "type": kind.value()});
        self
    }

    /// Sends it from guild `guild` (as a member there).
    ///
    /// A [`TestClient`](crate::client::TestClient) that is in the guild
    /// fills in what its [`TestGuild`](crate::client::TestGuild) says: the
    /// member's roles and permissions, and those of the bot. For a
    /// [`TestBot`], and to say something else, use
    /// [`member_roles`](Self::member_roles),
    /// [`member_permissions`](Self::member_permissions) and
    /// [`app_permissions`](Self::app_permissions).
    pub fn guild(mut self, guild: impl ToId<GuildMarker>) -> Self {
        let guild = guild.to_id().get();
        let user = self.payload["user"].take();
        if let Value::Object(object) = &mut self.payload {
            object.remove("user");
        }
        self.payload["guild_id"] = Value::from(guild.to_string());
        // discord: developers/resources/guild.mdx, "Guild Member Object":
        // `flags`, `deaf` and `mute` are always sent with an interaction's
        // member.
        self.payload["member"] = json!({
            "user": user,
            "roles": [],
            "joined_at": "2026-01-01T00:00:00Z",
            "flags": 0,
            "deaf": false,
            "mute": false,
        });
        self
    }

    /// Sends it with `permissions` as the bot's permissions in the
    /// channel (`app_permissions`), which `bot_permissions` requirements
    /// are checked against. Without it (and without a
    /// [`TestGuild`](crate::client::TestGuild) that says it) the payload has
    /// no `app_permissions` and those checks are skipped.
    pub fn app_permissions(mut self, permissions: rda_model::permissions::Permissions) -> Self {
        self.payload["app_permissions"] = Value::from(permissions.bits().to_string());
        self
    }

    /// Sends it from a server member whose permissions in the channel
    /// (`member.permissions`) are `permissions`, which `user_permissions`
    /// requirements are checked against. Call it after
    /// [`guild`](Self::guild); outside a server it has no effect, as
    /// Discord sends no member there.
    pub fn member_permissions(mut self, permissions: rda_model::permissions::Permissions) -> Self {
        if let Some(member) = self.payload.get_mut("member") {
            member["permissions"] = Value::from(permissions.bits().to_string());
        }
        self
    }

    /// Sends it from a server member with the roles `roles`, which role
    /// checks read. Call it after [`guild`](Self::guild); outside a server
    /// it has no effect, as Discord sends no member there.
    ///
    /// ```no_run
    /// # async fn example(bot: rda_test::bot::TestBot) {
    /// use rda_model::id::RoleId;
    ///
    /// const MODERATOR: RoleId = RoleId::new(30).unwrap();
    ///
    /// let out = bot.slash("warn").guild(1).member_roles([MODERATOR]).send().await;
    /// # }
    /// ```
    pub fn member_roles<R: ToId<RoleMarker>>(mut self, roles: impl IntoIterator<Item = R>) -> Self {
        if let Some(member) = self.payload.get_mut("member") {
            let roles = roles.into_iter().map(|role| role.to_id().to_string());
            member["roles"] = roles.collect();
            self.roles_given = true;
        }
        self
    }

    /// The message the interaction comes from. A click and a select have
    /// one already; a modal submission has one only when the form was
    /// opened from a button or menu, and its handler can then edit that
    /// message with `ModalCtx::update`.
    ///
    /// ```no_run
    /// # async fn example(bot: rda_test::bot::TestBot) {
    /// let out = bot
    ///     .submit("rejected:7", &[("reason", "A duplicate.")])
    ///     .on_message(900)
    ///     .send()
    ///     .await;
    /// # }
    /// ```
    pub fn on_message(mut self, message: impl ToId<MessageMarker>) -> Self {
        let message = message.to_id().get();
        self.payload["message"] = json!({"id": message.to_string()});
        self
    }

    /// Sets fields of the message the interaction comes from, for a handler
    /// that reads it with `ctx.message()`. `fields` is an object with the
    /// fields of Discord's message object; those left out are an ordinary,
    /// empty message of the bot in the interaction's channel. The ID stays
    /// the one given to [`click`](TestBot::click),
    /// [`select`](TestBot::select) or [`on_message`](Self::on_message)
    /// unless `fields` has one.
    ///
    /// A message that the bot itself sent in this test needs none of this:
    /// its ID is enough.
    ///
    /// # Panics
    ///
    /// When `fields` is not a JSON object.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(bot: rda_test::bot::TestBot) {
    /// use serde_json::json;
    ///
    /// let out = bot
    ///     .click("approve", 900)
    ///     .message_fields(json!({"embeds": [{"title": "Request 12"}]}))
    ///     .send()
    ///     .await;
    /// out.assert_replied_with("Approved: Request 12");
    /// # }
    /// ```
    pub fn message_fields(mut self, fields: Value) -> Self {
        let Value::Object(fields) = fields else {
            panic!("the fields of a message are a JSON object, not {fields}");
        };
        let id = number(&self.payload["message"]["id"]).unwrap_or(MESSAGE_ID);
        let channel = number(&self.payload["channel_id"]).unwrap_or(DEFAULT_CHANNEL_ID);
        let mut whole = crate::answers::message(id, channel, &Value::Null, &[]);
        for (name, value) in fields {
            whole[name] = value;
        }
        self.payload["message"] = whole;
        self
    }

    /// Makes it a choice in a select menu of another kind than a string
    /// select, for [`select`](TestBot::select): `UserSelect`, `RoleSelect`,
    /// `MentionableSelect` or `ChannelSelect`. The values are IDs then;
    /// Discord sends the chosen objects too, see
    /// [`resolved`](Self::resolved).
    pub fn select_kind(mut self, kind: rda_model::component::MessageComponentType) -> Self {
        self.payload["data"]["component_type"] = kind.value().into();
        self
    }

    /// Says where it was used (`context`): in a server, in a direct message
    /// with the bot, or in another direct message or group.
    ///
    /// `BotDm` and `PrivateChannel` take it out of the server, if
    /// [`guild`](Self::guild) was called before, and make its channel a direct
    /// message. Only an app installed to a user can be used in a
    /// `PrivateChannel`, so that sets
    /// [`user_installed`](Self::user_installed) too.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(bot: rda_test::bot::TestBot) {
    /// use rda_model::interaction::InteractionContextType;
    ///
    /// let out = bot
    ///     .slash("profile")
    ///     .context(InteractionContextType::PrivateChannel)
    ///     .send()
    ///     .await;
    /// # }
    /// ```
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Context Types" and "Authorizing Integration Owners
    // Object": the guild install has the ID "0" in a DM with the bot.
    pub fn context(mut self, context: rda_model::interaction::InteractionContextType) -> Self {
        use rda_model::interaction::InteractionContextType;
        self.payload["context"] = context.value().into();
        if context == InteractionContextType::Guild {
            return self;
        }
        if let Value::Object(payload) = &mut self.payload {
            payload.remove("guild_id");
            payload.remove("guild_locale");
            if let Some(mut member) = payload.remove("member") {
                payload.insert("user".to_owned(), member["user"].take());
            }
        }
        let channel = self.payload["channel_id"].clone();
        self.payload["channel"] = json!({"id": channel, "type": 1});
        if context == InteractionContextType::PrivateChannel {
            return self.user_installed();
        }
        if self.payload.get("authorizing_integration_owners").is_none() {
            self.payload["authorizing_integration_owners"] = json!({"0": "0"});
        }
        self
    }

    /// Sends it for an app that the user has installed to their own account
    /// and that is not in the server (`authorizing_integration_owners` names
    /// the user only). Call it after [`user`](Self::user).
    pub fn user_installed(mut self) -> Self {
        let user = self
            .payload
            .pointer("/member/user/id")
            .or_else(|| self.payload.pointer("/user/id"))
            .cloned();
        self.payload["authorizing_integration_owners"] = json!({"1": user});
        self
    }

    /// Changes the JSON of the interaction itself, for what the other methods
    /// do not set, such as `attachment_size_limit`. Discord's documentation
    /// lists the fields.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(bot: rda_test::bot::TestBot) {
    /// let out = bot
    ///     .slash("export")
    ///     .edit(|interaction| interaction["attachment_size_limit"] = 1024.into())
    ///     .send()
    ///     .await;
    /// # }
    /// ```
    pub fn edit(mut self, change: impl FnOnce(&mut Value)) -> Self {
        change(&mut self.payload);
        self
    }

    /// The payload with what the bot's servers say about it.
    #[track_caller]
    fn completed(mut self) -> (Target<'a>, Value) {
        if let Some(form) = &self.form {
            form.check();
        }
        if let Target::Client(client) = self.bot {
            client.complete(&mut self.payload, self.roles_given, &self.given);
        }
        (self.bot, self.payload)
    }

    /// Delivers the interaction and waits for its handler to finish.
    ///
    /// A command that asks something and waits for the answer does not finish
    /// before it has one: use [`answered`](Self::answered) for it.
    pub async fn send(self) -> TestOutcome {
        let (bot, payload) = self.completed();
        let origin = payload.clone();
        let outcome = match bot {
            Target::Bot(bot) => bot.run(payload).await,
            Target::Client(client) => client.run(payload).await,
        };
        TestOutcome { origin, ..outcome }
    }

    /// Delivers the interaction and waits until the bot has answered it, not
    /// until its handler is over: for a command that then waits for a click,
    /// such as one with `ctx.confirm(..)`.
    ///
    /// # Panics
    ///
    /// When there is no answer after 30 seconds. On a paused clock these are
    /// 30 seconds for the computer, not for the bot.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(bot: rda_test::bot::TestBot) {
    /// let out = bot.slash("reset").answered().await;
    /// let question = out.reply().unwrap().sent().unwrap();
    /// let yes = question.button("Yes").unwrap().custom_id.clone().unwrap();
    /// bot.click(&yes, 900).answered().await;
    /// # }
    /// ```
    pub async fn answered(self) -> TestOutcome {
        let id = self.payload["id"].as_str().unwrap_or_default().to_owned();
        let (discord, errors) = match self.bot {
            Target::Bot(bot) => (&bot.discord, &bot.errors),
            Target::Client(client) => (client.discord(), client.errors()),
        };
        let (discord, errors) = (discord.clone(), errors.clone());
        let origin = self.hand_over();
        let mut waiting = Waiting::new();
        loop {
            let outcome = TestOutcome::of(&discord, &errors, &id);
            if !outcome.responses.is_empty() {
                return TestOutcome { origin, ..outcome };
            }
            waiting.turn("the bot's answer").await;
        }
    }

    /// Delivers the interaction without waiting for anything: for one a
    /// waiting handler takes (a modal submission it awaits, a click it
    /// collects), which no handler of its own will finish.
    pub fn deliver(self) {
        self.hand_over();
    }

    /// Delivers the interaction, and returns its payload.
    fn hand_over(self) -> Value {
        let (bot, payload) = self.completed();
        match bot {
            Target::Bot(bot) => bot.accept(&payload),
            Target::Client(client) => client.accept(&payload),
        }
        payload
    }
}

/// Whose user sends an [`Invocation`].
#[derive(Clone, Copy, Debug)]
enum Target<'a> {
    Bot(&'a TestBot),
    Client(&'a crate::client::TestClient),
}

impl<'a> From<&'a TestBot> for Target<'a> {
    fn from(bot: &'a TestBot) -> Self {
        Self::Bot(bot)
    }
}

impl<'a> From<&'a crate::client::TestClient> for Target<'a> {
    fn from(client: &'a crate::client::TestClient) -> Self {
        Self::Client(client)
    }
}

/// The ways to use a bot, the same for [`TestBot`] and
/// [`TestClient`](crate::client::TestClient).
macro_rules! interactions {
    ($bot:ty) => {
        impl $bot {
            /// Starts a slash command `name`; add options, then
            /// [`send`](Invocation::send) it.
            pub fn slash(&self, name: &str) -> Invocation<'_> {
                Invocation::new(
                    self,
                    2,
                    json!({"id": "4", "name": name, "type": 1, "options": []}),
                )
            }

            /// Starts the subcommand `path` of the slash command `name`
            /// (`subcommand("tag", &["config", "reset"])` for `/tag config reset`).
            pub fn subcommand(&self, name: &str, path: &[&str]) -> Invocation<'_> {
                self.slash(name).under(path)
            }

            /// Starts an autocomplete request for the subcommand `path` of `name`.
            pub fn autocomplete_subcommand(&self, name: &str, path: &[&str]) -> Invocation<'_> {
                self.autocomplete(name).under(path)
            }

            /// Starts an autocomplete request for the slash command `name`; set
            /// the option being typed with [`focused`](Invocation::focused).
            pub fn autocomplete(&self, name: &str) -> Invocation<'_> {
                Invocation::new(
                    self,
                    4,
                    json!({"id": "4", "name": name, "type": 1, "options": []}),
                )
            }

            /// Starts the user context-menu command `name` used on the user
            /// `target` (sent in the interaction's resolved data with the name
            /// `user-<target>`).
            pub fn user_menu(&self, name: &str, target: impl ToId<UserMarker>) -> Invocation<'_> {
                let target = target.to_id().get();
                let id = target.to_string();
                let user = sample_user(target);
                Invocation::new(
                    self,
                    2,
                    json!({"id": "4", "name": name, "type": 2, "target_id": id, "resolved": {"users": {id.clone(): user}}}),
                )
            }

            /// Starts the entry point command `name` (an app's Activity launcher).
            pub fn entry_point(&self, name: &str) -> Invocation<'_> {
                Invocation::new(self, 2, json!({"id": "4", "name": name, "type": 4}))
            }

            /// Starts the message context-menu command `name` used on message
            /// `target` with the text `content` in channel 20.
            pub fn message_menu(&self, name: &str, target: impl ToId<MessageMarker>, content: &str) -> Invocation<'_> {
                let target = target.to_id().get();
                let id = target.to_string();
                let message = json!({
                    "id": id, "channel_id": "20", "type": 0, "content": content,
                    "author": {"id": "1", "username": "author", "discriminator": "0", "avatar": null, "global_name": null},
                    "timestamp": "2026-01-01T00:00:00.000000+00:00", "edited_timestamp": null,
                    "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [],
                    "attachments": [], "embeds": [], "pinned": false, "flags": 0, "components": []
                });
                Invocation::new(
                    self,
                    2,
                    json!({"id": "4", "name": name, "type": 3, "target_id": id, "resolved": {"messages": {id.clone(): message}}}),
                )
            }

            /// Starts a click on the button or menu item with `custom_id` on
            /// message `message`.
            pub fn click(&self, custom_id: &str, message: impl ToId<MessageMarker>) -> Invocation<'_> {
                let message = message.to_id().get();
                let mut invocation = Invocation::new(
                    self,
                    3,
                    json!({"custom_id": custom_id, "component_type": 2}),
                );
                invocation.payload["message"] = json!({"id": message.to_string()});
                invocation
            }

            /// Starts a choice of `values` in the string select `custom_id` on
            /// message `message`. For user, role, mentionable and channel selects
            /// the values are IDs, and
            /// [`select_kind`](Invocation::select_kind) says which it is.
            pub fn select(&self, custom_id: &str, message: impl ToId<MessageMarker>, values: &[&str]) -> Invocation<'_> {
                let message = message.to_id().get();
                let mut invocation = Invocation::new(
                    self,
                    3,
                    json!({"custom_id": custom_id, "component_type": 3, "values": values}),
                );
                invocation.payload["message"] = json!({"id": message.to_string()});
                invocation
            }

            /// Starts the submission of the modal with `custom_id`, with text
            /// input `fields` as `(custom_id, value)`.
            pub fn submit(&self, custom_id: &str, fields: &[(&str, &str)]) -> Invocation<'_> {
                let components: Vec<Value> = fields
                    .iter()
                    .map(|(id, value)| {
                        json!({"type": 18, "component": {"type": 4, "custom_id": id, "value": value}})
                    })
                    .collect();
                Invocation::new(
                    self,
                    5,
                    json!({"custom_id": custom_id, "components": components}),
                )
            }

            /// Starts the submission of the form (modal) that the bot opened in
            /// `opened`: fill it in with [`field`](Invocation::field) and
            /// [`upload`](Invocation::upload), then send it. A field that is not
            /// filled in holds what the bot put there.
            ///
            /// The user who opened the form submits it, in the same place. Like
            /// Discord, this does not let a form through whose required fields
            /// are empty, or with too long a text or too many choices: the test
            /// fails, and says which field it is.
            ///
            /// # Panics
            ///
            /// When the bot opened no form.
            ///
            /// # Examples
            ///
            /// ```
            /// use rda::prelude::*;
            /// use rda_test::bot::TestBot;
            ///
            /// #[derive(Modal)]
            /// #[modal(title = "Sign up")]
            /// struct SignUp {
            ///     #[input(label = "Your name")]
            ///     name: String,
            ///     #[input(label = "Remind me")]
            ///     remind: bool,
            /// }
            ///
            /// /// Signs you up
            /// #[command]
            /// async fn join(ctx: Ctx) -> Result {
            ///     let (answers, form) = ctx.modal::<SignUp>().await?;
            ///     form.reply(format!("Hi {}, reminder: {}", answers.name, answers.remind)).await?;
            ///     Ok(())
            /// }
            ///
            /// # #[tokio::main(flavor = "current_thread")]
            /// # async fn main() {
            /// let bot = TestBot::new(|router| router.register(join));
            /// let opened = bot.slash("join").answered().await;
            /// let out = bot
            ///     .submit_form(&opened)
            ///     .field("Your name", "Ada")
            ///     .field("Remind me", true)
            ///     .answered()
            ///     .await;
            /// out.assert_replied_with("Hi Ada, reminder: true");
            /// # }
            /// ```
            #[track_caller]
            pub fn submit_form(&self, opened: &TestOutcome) -> Invocation<'_> {
                Invocation::submitting(self, opened)
            }

            /// Submits a modal with the whole `data` object given as JSON: its
            /// `custom_id`, its `components` (labels holding any input, such as a
            /// checkbox or a file upload) and, for uploads, `resolved`. Use it for
            /// what [`submit_form`](Self::submit_form) cannot express.
            pub fn submit_data(&self, data: Value) -> Invocation<'_> {
                Invocation::new(self, 5, data)
            }
        }
    };
}

interactions!(TestBot);
interactions!(crate::client::TestClient);

/// What the bot sent for one interaction, in order.
#[derive(Clone, Debug)]
pub struct TestOutcome {
    responses: Vec<Response>,
    /// The error the handler ended with.
    error: Option<String>,
    /// The requests to which the mock knew no answer.
    unanswered: Vec<String>,
    /// The interaction it answers.
    origin: Value,
}

impl TestOutcome {
    /// What the bot sent for the interaction `id` so far.
    pub(crate) fn of(discord: &MockDiscord, errors: &HandlerErrors, id: &str) -> Self {
        let token = format!("/token-{id}");
        let calls = discord.calls();
        let unanswered = unanswered(&calls);
        let sent = calls.into_iter().filter(|call| {
            let path = call.path_and_query.split('?').next().unwrap_or_default();
            path.split_once(&token)
                .is_some_and(|(_, rest)| rest.is_empty() || rest.starts_with('/'))
        });
        Self {
            responses: sent.filter_map(Response::from_call).collect(),
            error: errors.of(id),
            unanswered,
            origin: Value::Null,
        }
    }

    /// Every response request, in order.
    pub fn responses(&self) -> &[Response] {
        &self.responses
    }

    /// The error the handler ended with, as the log shows it: its text, and
    /// a line for each cause. `None` when all went well.
    ///
    /// The user only reads "Something went wrong" for most errors. This also
    /// has the errors meant for the user, the ones of checks and middleware, a
    /// panic, and an error that the bot's own error handler took care of.
    ///
    /// It is the state when the outcome was taken: an error that comes after
    /// [`answered`](Invocation::answered) has returned is not in it.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    /// use rda_test::bot::TestBot;
    ///
    /// /// Adds a number of coins
    /// #[command]
    /// async fn coins(ctx: Ctx, amount: String) -> Result {
    ///     let amount: u32 = amount.parse()?;
    ///     ctx.reply(format!("{amount} coins")).await?;
    ///     Ok(())
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let bot = TestBot::new(|router| router.register(coins));
    /// let out = bot.slash("coins").option("amount", "5").send().await;
    /// assert_eq!(out.error(), None);
    /// let out = bot.slash("coins").option("amount", "many").send().await;
    /// assert_eq!(out.error(), Some("invalid digit found in string"));
    /// # }
    /// ```
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Why the bot may not have done what a test expects, as lines for the
    /// message of a failed check: the error of the handler, and the requests
    /// without an answer, which are often its reason.
    pub(crate) fn hint(&self) -> String {
        let mut hint = String::new();
        if let Some(error) = &self.error {
            hint.push_str("\nThe handler ended with an error: ");
            hint.push_str(error);
        }
        if !self.unanswered.is_empty() {
            hint.push_str(
                "\nThese requests got a 404, because the test does not say what Discord answers; \
                 set it with `discord().respond(..)`:\n  ",
            );
            hint.push_str(&self.unanswered.join("\n  "));
        }
        hint
    }

    /// The first response that carries a message (a reply, update,
    /// placeholder edit or followup).
    pub fn reply(&self) -> Option<&Response> {
        self.replies().next()
    }

    /// The last response that carries a message: what the user ends up
    /// seeing when a handler answered, then edited or followed up (for a
    /// deferred command, the edit that fills in the placeholder).
    pub fn last_reply(&self) -> Option<&Response> {
        self.replies().last()
    }

    /// Checks that a response carries a message with exactly `content`
    /// as its text, and returns that message for further checks. Framework
    /// answers count too: a user error reads `"❌ "` and its text.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(bot: rda_test::bot::TestBot) {
    /// let out = bot.slash("ping").send().await;
    /// let reply = out.assert_replied_with("Pong!");
    /// assert!(!reply.ephemeral());
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// When no response carries that text, with a message listing what
    /// was sent instead, the [error](Self::error) of the handler, and the
    /// requests of the bot that the [`MockDiscord`] had no answer for.
    #[track_caller]
    pub fn assert_replied_with(&self, content: &str) -> SentMessage {
        if let Some(reply) = self
            .replies()
            .find(|reply| reply.content() == Some(content))
            .and_then(Response::sent)
        {
            return reply;
        }
        let sent: Vec<String> = self
            .responses
            .iter()
            .map(
                |response| match (response.content(), response.callback_type()) {
                    (Some(text), _) => {
                        format!("{} {}: {text:?}", response.method, response.template)
                    }
                    (None, Some(kind)) => format!("callback {kind:?} without text"),
                    (None, None) => {
                        format!("{} {} without text", response.method, response.template)
                    }
                },
            )
            .collect();
        let hint = self.hint();
        panic!(
            "expected a reply with the text {content:?}, but the bot sent {}{hint}",
            if sent.is_empty() {
                "nothing".to_owned()
            } else {
                format!("these {} responses:\n  {}", sent.len(), sent.join("\n  "))
            }
        );
    }

    /// Every response that carries a message.
    pub fn replies(&self) -> impl Iterator<Item = &Response> {
        self.responses
            .iter()
            .filter(|response| response.message().is_some())
    }

    /// Whether a message answering the interaction was deleted: the
    /// original response or a followup (for example with
    /// [`ReplyHandle::delete`](rda::interaction::ReplyHandle::delete), or
    /// an unfilled "thinking..." placeholder removed after the handler).
    pub fn deleted(&self) -> bool {
        self.responses
            .iter()
            .any(|response| response.method == Method::Delete)
    }

    /// The edits of messages already sent ([`Method::Patch`] requests),
    /// in order: placeholder fills, component updates after a defer, and
    /// [`ReplyHandle::edit`](rda::interaction::ReplyHandle::edit) calls.
    pub fn edits(&self) -> impl Iterator<Item = &Response> {
        self.responses
            .iter()
            .filter(|response| response.method == Method::Patch)
    }

    /// Whether the interaction was deferred (type 5 or 6).
    pub fn deferred(&self) -> bool {
        self.responses.iter().any(|response| {
            matches!(
                response.callback_type(),
                Some(
                    InteractionCallbackType::DeferredChannelMessageWithSource
                        | InteractionCallbackType::DeferredUpdateMessage
                )
            )
        })
    }

    /// The autocomplete suggestions sent, as `(name, value)`.
    pub fn suggestions(&self) -> Vec<(String, Value)> {
        let Some(response) = self.responses.iter().find(|response| {
            response.callback_type()
                == Some(InteractionCallbackType::ApplicationCommandAutocompleteResult)
        }) else {
            return Vec::new();
        };
        let choices = response.body["data"]["choices"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        choices
            .into_iter()
            .map(|choice| {
                let name = choice["name"].as_str().unwrap_or_default().to_owned();
                (name, choice["value"].clone())
            })
            .collect()
    }

    /// The modal shown, if any (its `data` object).
    pub fn modal(&self) -> Option<&Value> {
        self.responses
            .iter()
            .find(|response| response.callback_type() == Some(InteractionCallbackType::Modal))
            .and_then(|response| response.body.get("data"))
    }
}

/// One request the bot sent to answer an interaction.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Response {
    /// The request's method.
    pub method: Method,
    /// The route template it matched.
    pub template: &'static str,
    /// The JSON body (`null` for none). For a request that carries files,
    /// the JSON of its `payload_json` part.
    pub body: Value,
    /// The files sent with it, as `(file name, contents)`, in order.
    pub files: Vec<(String, Bytes)>,
    /// The ID of the message it created or changed.
    id: Option<MessageId>,
}

impl Response {
    fn from_call(call: MockCall) -> Option<Self> {
        let template = call
            .template
            .filter(|t| [CALLBACK, FOLLOWUP, ORIGINAL, WEBHOOK_MESSAGE].contains(t))?;
        let (body, files) = read_body(&call.headers, &call.body);
        let first = template == CALLBACK && body["type"] == 4;
        let id = if first {
            MessageId::new(MESSAGE_ID)
        } else {
            call.answered_id()
        };
        Some(Self {
            id,
            method: call.method,
            template,
            body,
            files,
        })
    }

    /// The interaction callback type, for an initial response.
    pub fn callback_type(&self) -> Option<InteractionCallbackType> {
        (self.template == CALLBACK)
            .then(|| self.body.get("type")?.as_i64())
            .flatten()
            .map(InteractionCallbackType::from_value)
    }

    /// The message object this response sends, if it sends one.
    pub fn message(&self) -> Option<&Value> {
        match self.template {
            CALLBACK => match self.callback_type() {
                Some(
                    InteractionCallbackType::ChannelMessageWithSource
                    | InteractionCallbackType::UpdateMessage,
                ) => self.body.get("data"),
                _ => None,
            },
            _ if matches!(self.method, Method::Delete | Method::Get) => None,
            _ => Some(&self.body),
        }
    }

    /// The message text, if any.
    pub fn content(&self) -> Option<&str> {
        self.message()?.get("content")?.as_str()
    }

    /// Whether the message is ephemeral.
    pub fn ephemeral(&self) -> bool {
        let flags = self
            .message()
            .and_then(|message| message.get("flags")?.as_u64());
        flags.unwrap_or(0) & 64 != 0
    }

    /// The message this response sends, read into typed fields (text,
    /// embeds, components, files); `None` when it sends none (a defer, a
    /// deletion, autocomplete suggestions, a modal).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn example(bot: rda_test::bot::TestBot) {
    /// let out = bot.slash("poll").send().await;
    /// let poll = out.reply().unwrap().sent().unwrap();
    /// assert_eq!(poll.embeds[0].title.as_deref(), Some("Lunch?"));
    /// assert_eq!(poll.button_labels(), ["Yes", "No"]);
    /// # }
    /// ```
    pub fn sent(&self) -> Option<SentMessage> {
        let mut message = SentMessage::from_json(self.message()?.clone());
        message.id = self.id;
        message.files.clone_from(&self.files);
        Some(message)
    }
}
