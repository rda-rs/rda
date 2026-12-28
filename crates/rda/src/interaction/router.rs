//! The interaction router: picks a handler for each command, autocomplete
//! request, component click and modal submission, and turns handler errors
//! into answers.
//!
//! Handlers return [`rda::Result`](crate::Result). On `Err`, the router's
//! error handler ([`Router::on_error`]) runs, or the default presentation
//! ([`present_error`]): a user error is shown to the user as `❌ {message}`,
//! an internal error as a generic message with a short reference. A handler
//! that returns `Ok` without answering gets a short ephemeral note, or its
//! unfilled "thinking..." placeholder removed.
//!
//! A handler that runs past its time limit (14 minutes, or what
//! `interaction_timeout` of the client's or `handler_timeout` of the HTTP
//! bot's builder says) is cancelled and treated like one that returned an
//! [`ErrorKind::HandlerTimeout`] error.
//!
//! A handler that panics 20 times within a minute is switched off for a
//! while (30 seconds, doubling on each trip, at most 15 minutes); its
//! interactions are answered with "temporarily unavailable" meanwhile, so a
//! crashing handler cannot turn every use into a silent failure.

use crate::texts::{self, Translator};
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
use std::any::TypeId;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::Poll;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::{Clock, Mono, Sleep};
use rda_http::builders::Reply;
use rda_model::command::{CommandKind, CommandSpec};
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::interaction::{ApplicationCommandType, InteractionType};
use rda_model::permissions::Permissions;

use super::autocomplete::AutocompleteCtx;
use super::command::{Command, ResponseSettings};
use super::component::{Component, ComponentCtx};
use super::ctx::{Ctx, GUILD_ONLY, States, take_interaction};
use super::modal::{ModalCtx, ModalHandler};
use super::needs::{Needs, StateNeeds};
use super::notices::{self, Notices};
use super::reply::{ReplyBuilder, ReplyKind};
use super::responder::ResponseError;
use super::scope::Scope;
use super::worker::InteractionHandler;
use super::{IncomingInteraction, InteractionCore, Responder, ResponseState};
use crate::error::{Error, ErrorKind, Result};
use crate::middleware::{Chain, Invocation, Middleware, Middlewares, point};
use crate::setup::Owner;
use crate::sync::SharedFn;
use crate::unwind::CatchPanic;

const UNAVAILABLE: &str = "This is temporarily unavailable. Please try again later.";
/// The metric label of what no registered handler has.
const UNKNOWN_LABEL: &str = "unknown";

const UNKNOWN: &str = "This isn't available right now.";
const EXPIRED: &str = "This menu expired.";
const BREAKER_PANICS: usize = 20;
const BREAKER_WINDOW: Duration = Duration::from_secs(60);
const BREAKER_BASE: Duration = Duration::from_secs(30);
const BREAKER_MAX: Duration = Duration::from_secs(15 * 60);
/// How long after a trip the breaker remembers it: a handler that ran an
/// hour without tripping starts again from the shortest cooldown.
const BREAKER_MEMORY: Duration = Duration::from_secs(60 * 60);

/// A handler the [`Router`] calls. Implemented for async closures taking an
/// [`IncomingInteraction`] and returning [`Result`].
pub trait RouteHandler: MaybeSend + MaybeSync + 'static {
    /// Handles `interaction`.
    fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result>;
}

impl<F, Fut> RouteHandler for F
where
    F: Fn(IncomingInteraction) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        Box::pin(self(interaction))
    }
}

/// What an error handler gets: the error, the use it happened for (an
/// interaction, or a message that invoked a prefix command) and a way to
/// answer.
///
/// The error handlers of a command, its groups, its plugin and the bot
/// form a chain (see [`scope`](super::scope)). An error handler ends the
/// chain by returning `Ok`, usually after answering with
/// [`reply`](Self::reply) or [`reply_default`](Self::reply_default),
/// or hands the error to the next one by returning
/// [`propagate`](Self::propagate).
///
/// Prefix commands (`#[command(prefix)]`) go through the same chain, so
/// an error handler may see a use without an interaction:
/// [`core`](Self::core) and [`responder`](Self::responder)
/// are `None` then, and [`message`](Self::message) gives the invoking
/// message. [`reply`](Self::reply) and
/// [`reply_default`](Self::reply_default) answer either kind.
pub struct ErrorCtx {
    error: Error,
    /// Whether the error was taken out by `propagate` or `into_error`.
    taken: bool,
    /// Where the error goes back when the context is dropped without
    /// being taken, so the chain can go on after a failing or panicking
    /// error handler.
    returned: Arc<Mutex<Option<Error>>>,
    source: ErrorSource,
    translator: Translator,
}

/// The use an error happened for.
#[derive(Clone)]
pub(crate) enum ErrorSource {
    /// An interaction, answered through its responder.
    Interaction {
        core: InteractionCore,
        responder: Responder,
        /// The router's shared values.
        states: States,
    },
    /// A prefix command's message, answered through its context.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    Message(Ctx),
}

impl fmt::Debug for ErrorCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("ErrorCtx");
        debug.field("error", &self.error);
        match &self.source {
            ErrorSource::Interaction { core, .. } => debug.field("interaction", core),
            ErrorSource::Message(ctx) => debug.field("command", &ctx.command_name()),
        };
        debug.finish_non_exhaustive()
    }
}

impl Drop for ErrorCtx {
    fn drop(&mut self) {
        if !self.taken {
            let error = std::mem::replace(&mut self.error, Error::internal("taken"));
            *self.returned.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
        }
    }
}

impl ErrorCtx {
    /// The error.
    pub fn error(&self) -> &Error {
        &self.error
    }

    /// The user the error happened to; `None` only when Discord left it out.
    pub fn user_id(&self) -> Option<UserId> {
        match &self.source {
            ErrorSource::Interaction { core, .. } => core.user_id,
            ErrorSource::Message(ctx) => Some(ctx.user_id()),
        }
    }

    /// The channel the error happened in; `None` only when Discord left it
    /// out.
    pub fn channel_id(&self) -> Option<ChannelId> {
        match &self.source {
            ErrorSource::Interaction { core, .. } => core.channel_id,
            ErrorSource::Message(ctx) => Some(ctx.channel_id()),
        }
    }

    /// The server the error happened in.
    ///
    /// # Errors
    ///
    /// "This only works in a server." outside one, as for
    /// [`Ctx::guild_id`]; in an error handler `.ok()` is usually what you
    /// want.
    pub fn guild_id(&self) -> Result<GuildId> {
        match &self.source {
            ErrorSource::Interaction { core, .. } => core
                .guild_id
                .ok_or_else(|| Error::user_text(texts::GUILD_ONLY, GUILD_ONLY)),
            ErrorSource::Message(ctx) => ctx.guild_id(),
        }
    }

    /// The IDs and names of the interaction the error happened for, such as
    /// the custom ID of a button; `None` for a prefix command used from a
    /// message (see [`message`](Self::message)). The interaction itself was
    /// the handler's.
    pub fn core(&self) -> Option<&InteractionCore> {
        match &self.source {
            ErrorSource::Interaction { core, .. } => Some(core),
            ErrorSource::Message(_) => None,
        }
    }

    /// The message that invoked the prefix command the error happened
    /// for; `None` for an interaction.
    pub fn message(&self) -> Option<&rda_model::gateway::MessageCreate> {
        match &self.source {
            ErrorSource::Message(ctx) => ctx.origin().message(),
            ErrorSource::Interaction { .. } => None,
        }
    }

    /// The name of the command the error happened for, as registered
    /// (not an alias): Discord's `data.name` for an interaction, which
    /// components and modals do not have.
    pub fn command_name(&self) -> Option<&str> {
        match &self.source {
            ErrorSource::Interaction { core, .. } => core.name.as_deref(),
            ErrorSource::Message(ctx) => ctx.command_name(),
        }
    }

    /// The REST client, for Discord calls the context has no helper for.
    /// Raw like [`Ctx::http`]: messages sent with it skip the client's
    /// outgoing middleware and its `allowed_mentions` default.
    pub fn http(&self) -> &rda_http::client::Http {
        match &self.source {
            ErrorSource::Interaction { responder, .. } => responder.http(),
            ErrorSource::Message(ctx) => ctx.http(),
        }
    }

    /// The shared value of type `T`, as a handler's `State<T>`: for an
    /// error handler that reports to a service of the bot's own.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when no value of type `T` was provided.
    pub fn state<T: MaybeSend + MaybeSync + 'static>(&self) -> Result<super::ctx::State<T>> {
        match &self.source {
            ErrorSource::Interaction { states, .. } => states.get(),
            ErrorSource::Message(ctx) => ctx.state(),
        }
    }

    /// The tracker for tasks the error handler spawns: the interaction's
    /// worker's, or for a prefix command the client's.
    pub(crate) fn tracker(&self) -> crate::sync::TaskTracker {
        match &self.source {
            ErrorSource::Interaction { responder, .. } => responder.tracker().clone(),
            ErrorSource::Message(ctx) => ctx.tracker(),
        }
    }

    /// The client's outgoing middleware; `None` when there are none.
    pub(crate) fn outgoing_chain(
        &self,
    ) -> Option<&crate::middleware::Chain<crate::middleware::point::Outgoing>> {
        match &self.source {
            ErrorSource::Interaction { responder, .. } => responder.outgoing_chain(),
            ErrorSource::Message(ctx) => ctx.outgoing_chain(),
        }
    }

    /// Picks the texts for the user the error happened to.
    #[cfg_attr(not(feature = "i18n"), allow(dead_code))]
    pub(crate) fn translator(&self) -> &Translator {
        &self.translator
    }

    /// The interaction's responder, to answer in ways
    /// [`reply`](Self::reply) does not cover (a followup, an update);
    /// `None` for a prefix command used from a message.
    pub fn responder(&self) -> Option<&Responder> {
        match &self.source {
            ErrorSource::Interaction { responder, .. } => Some(responder),
            ErrorSource::Message(_) => None,
        }
    }

    /// Answers the use: through the interaction's responder (an initial
    /// response, a placeholder edit or a followup, whichever fits), or
    /// for a prefix command as a reply to the invoking message. Chain
    /// options on the returned [`ReplyBuilder`] (such as `.ephemeral()`)
    /// and `.await` it; the result is a
    /// [`ReplyHandle`](super::ReplyHandle) to the sent message, as for
    /// [`Ctx::reply`].
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::router::ErrorCtx;
    ///
    /// async fn on_error(ctx: ErrorCtx) -> rda::Result {
    ///     ctx.reply("That did not work, try again later.")
    ///         .ephemeral()
    ///         .await?;
    ///     Ok(())
    /// }
    /// # let _ = on_error;
    /// ```
    ///
    /// # Errors
    ///
    /// At the `.await`: as for [`Responder::reply`] or, for a prefix
    /// command, [`Ctx::reply`].
    pub fn reply(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_> {
        match &self.source {
            ErrorSource::Interaction { responder, .. } => {
                ReplyBuilder::responder(responder, ReplyKind::Reply, reply.into())
            }
            ErrorSource::Message(ctx) => ReplyBuilder::ctx(ctx, ReplyKind::Reply, reply.into()),
        }
    }

    /// Answers with the default presentation ([`present_error`]; for a
    /// prefix command, the same text as a reply to the invoking message).
    pub async fn reply_default(&self) {
        match &self.source {
            ErrorSource::Interaction { responder, .. } => {
                present(responder, &self.error, &self.translator).await;
            }
            ErrorSource::Message(ctx) => {
                super::prefix::present(ctx, &self.error).await;
            }
        }
    }

    /// Hands the error to the next error handler of the chain (see
    /// [`scope`](super::scope)), or to the default presentation after
    /// the last one: return this from the error handler.
    ///
    /// # Errors
    ///
    /// Always: the error itself, marked as handed on.
    pub fn propagate(self) -> Result {
        Err(self.into_error())
    }

    /// Takes the error out, marked as handed on: an `Err` made from it
    /// (for example with more [`context`](crate::error::ResultExt)) goes
    /// to the next error handler as if [`propagate`](Self::propagate)
    /// had been returned.
    pub fn into_error(mut self) -> Error {
        self.taken = true;
        std::mem::replace(&mut self.error, Error::internal("taken"))
    }
}

/// An error handler: of a command or group (the `on_error` key), a plugin
/// ([`App::on_error`]), a
/// [`Scope`] or the whole [`Router`]. Implemented for
/// async closures and functions taking an [`ErrorCtx`] and returning
/// [`Result`].
///
/// Returning `Ok` ends the error chain. A handler that does so without an
/// answer, such as one that only writes to the log, does not leave the user
/// waiting: they get a short note that the interaction failed. Returning
/// [`ErrorCtx::propagate`] hands the error to the next error handler, and
/// after the last one to the default presentation. Any other error, and a
/// panic, is logged as a failure of the error handler, and the original
/// error goes on to the next one.
///
#[cfg_attr(
    feature = "gateway",
    doc = "[`App::on_error`]: crate::plugin::App::on_error"
)]
#[cfg_attr(
    not(feature = "gateway"),
    doc = "[`App::on_error`]: crate#feature-flags"
)]
pub trait ErrorHandler: MaybeSend + MaybeSync + 'static {
    /// Handles the error in `ctx`.
    ///
    /// # Errors
    ///
    /// [`ErrorCtx::propagate`] to hand the error on; see the trait docs.
    fn call(&self, ctx: ErrorCtx) -> BoxFuture<'static, Result>;
}

impl<F, Fut> ErrorHandler for F
where
    F: Fn(ErrorCtx) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    fn call(&self, ctx: ErrorCtx) -> BoxFuture<'static, Result> {
        Box::pin(self(ctx))
    }
}

/// Answers `error` the default way: a user error as an ephemeral
/// `❌ {message}`, an internal one as an ephemeral generic message with
/// [`Error::reference`]. The responder picks the request (initial
/// response, placeholder edit or followup); nothing is sent for an expired
/// interaction or an autocomplete request.
///
/// The texts are the built-in English ones. Inside a client with
/// translations, the default presentation (and [`ErrorCtx::reply_default`])
/// uses the user's language instead; see
/// [`texts`].
pub async fn present_error(responder: &Responder, error: &Error) {
    present(responder, error, &Translator::default()).await;
}

pub(crate) async fn present(responder: &Responder, error: &Error, translator: &Translator) {
    if error.is_shown()
        || matches!(
            error.kind(),
            ErrorKind::InteractionExpired | ErrorKind::WaitTimedOut
        )
        || matches!(
            responder.state().await,
            ResponseState::Expired | ResponseState::Autocomplete
        )
    {
        return;
    }
    let text = match error.user_message_in(translator) {
        Some(message) => format!("❌ {message}"),
        None => error.failure_text(translator),
    };
    let mut reply = Reply::new().content(notices::fit_message(text)).ephemeral();
    if let ErrorKind::MissingSku { sku } = error.kind() {
        // discord: developers/components/reference.mdx, "Button": a
        // premium button (style 6) takes only a `sku_id`. The deprecated
        // PREMIUM_REQUIRED callback (type 10) is not used.
        reply = reply.component(rda_http::builders::component::Component::row([
            rda_http::builders::component::Button::premium(*sku),
        ]));
    }
    match responder.reply(reply).await {
        Ok(_) => {}
        // The late answer has a notice of its own.
        Err(failure @ (ResponseError::Expired | ResponseError::Shutdown)) => {
            tracing::debug!(%failure, "the message about a handler's error came too late");
        }
        Err(failure) => not_shown(error, &failure),
    }
}

/// Logs that the answer about `error` could not be sent, so the user saw
/// nothing of it.
pub(crate) fn not_shown(error: &Error, failure: &dyn fmt::Display) {
    tracing::warn!(
        reference = %error.reference(),
        %failure,
        "the message about a handler's error could not be sent to the user"
    );
}

/// Logs a handler's error at the level its kind calls for: expected
/// conditions (cooldowns, expired interactions, a user who did not answer)
/// at DEBUG, errors meant for the user at INFO with the causes they do not
/// show, everything else at WARN. The reference is the one the
/// user sees, so a report can be matched to the log line.
pub(crate) fn log_handler_error(handler: Option<&str>, error: &Error) {
    let handler = handler.unwrap_or("?");
    let reference = error.reference();
    match error.kind() {
        ErrorKind::Cooldown { .. } | ErrorKind::InteractionExpired | ErrorKind::WaitTimedOut => {
            tracing::debug!(
                handler,
                %reference,
                error_code = error.code(),
                %error,
                "the handler did not run to the end"
            );
        }
        _ if error.is_user() => {
            // What `user_context` and `into_user` keep out of the message.
            let causes: Vec<String> = error.causes().map(ToString::to_string).collect();
            tracing::info!(
                handler,
                %reference,
                error_code = error.code(),
                %error,
                causes = (!causes.is_empty()).then(|| causes.join(": ")),
                "the handler answered with an error"
            );
        }
        _ => {
            tracing::warn!(
                handler,
                %reference,
                error_code = error.code(),
                docs = %error.docs_url(),
                error = ?error,
                "the handler failed"
            );
            if !logging_installed() {
                report_to_stderr(handler, &reference, error);
            }
        }
    }
}

/// Whether a `tracing` subscriber receives the log: a global one, or one
/// set for the current thread. Without one, the log lines of a failed
/// handler go nowhere.
pub(crate) fn logging_installed() -> bool {
    !tracing::dispatcher::get_default(|dispatch| dispatch.is::<tracing::subscriber::NoSubscriber>())
}

/// Writes an internal handler error to standard error, for a bot that has
/// not installed a `tracing` subscriber: otherwise the user sees
/// "Something went wrong (ref …)" and the developer sees nothing. The
/// reference is the one the user was shown.
fn report_to_stderr(handler: &str, reference: &str, error: &Error) {
    print_to_stderr(&stderr_report(handler, reference, error));
}

/// Writes `text` to standard error, where there is one.
#[expect(
    clippy::print_stderr,
    reason = "the only place it can go when no tracing subscriber is installed"
)]
pub(crate) fn print_to_stderr(text: &str) {
    // wasm32-unknown-unknown has no standard error; Workers log through
    // `tracing` (rda::workers) instead.
    if cfg!(not(target_arch = "wasm32")) {
        eprintln!("{text}");
    }
}

/// The text [`report_to_stderr`] writes: one line with the handler, the
/// reference and the error, then one indented line per underlying cause,
/// the page that explains the error, and a hint to set up logging.
fn stderr_report(handler: &str, reference: &str, error: &Error) -> String {
    use std::fmt::Write as _;
    let mut text = format!("rda: the handler `{handler}` failed (ref {reference}): {error}");
    for cause in error.causes() {
        let _ = write!(text, "\n  caused by: {cause}");
    }
    let _ = write!(text, "\n  what to do: {}", error.docs_url());
    text.push_str(
        "\n  (no tracing subscriber is installed: call `rda::telemetry::init()` \
         (feature `telemetry`) or install your own to get the full log)",
    );
    text
}

type SettingsFn = Box<dyn for<'a> SharedFn<&'a IncomingInteraction, ResponseSettings>>;
type ScopesFn = Arc<dyn for<'a> SharedFn<&'a IncomingInteraction, Vec<Scope>>>;

/// The servers some commands belong to; everywhere else they do not exist.
#[derive(Debug)]
pub(crate) struct Home {
    guilds: Vec<GuildId>,
    /// The dev guild, which gets every command in a debug build.
    dev_guild: OnceLock<GuildId>,
}

impl Home {
    /// Whether the commands exist in `guild`.
    pub(crate) fn contains(&self, guild: Option<GuildId>) -> bool {
        guild.is_some_and(|guild| self.all().any(|own| own == guild))
    }

    /// The servers the bot has named.
    #[cfg(feature = "gateway")]
    pub(crate) fn named(&self) -> &[GuildId] {
        &self.guilds
    }

    /// The servers, the dev guild included.
    pub(crate) fn all(&self) -> impl Iterator<Item = GuildId> + '_ {
        self.guilds.iter().chain(self.dev_guild.get()).copied()
    }
}

/// A route: a handler, the scopes it belongs to and its panic breaker.
struct Route {
    handler: Box<dyn RouteHandler>,
    settings: Option<SettingsFn>,
    /// The command's own scopes (its groups' and its own), outermost
    /// first.
    scopes: Option<ScopesFn>,
    /// The plugin scope it was registered in.
    plugin: Option<usize>,
    /// The servers it belongs to; `None` for one that is everywhere.
    home: Option<Arc<Home>>,
    breakers: Breakers,
}

/// The panic breakers of a route: one for each subcommand of a group, so
/// that one that panics does not take the others with it. Made at the first
/// panic.
#[derive(Default)]
struct Breakers(Mutex<HashMap<String, Breaker>>);

impl Breakers {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Breaker>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the breaker of `path` is open at `now`, and whether this
    /// call closed the last open one of the route.
    fn check(&self, path: &str, now: Mono) -> (bool, bool) {
        let mut breakers = self.lock();
        let Some(breaker) = breakers.get_mut(path) else {
            return (false, false);
        };
        let closed = breaker.close_if_over(now);
        let open = breaker.is_open(now);
        let last = closed && !breakers.values().any(|breaker| breaker.is_open(now));
        (open, last)
    }

    /// Records a panic at `path` of the handler labelled `label`. When that
    /// opened the breaker, returns until when.
    fn record_panic(&self, path: &str, now: Mono, label: &str) -> Option<Mono> {
        let mut breakers = self.lock();
        let breaker = breakers.entry(path.to_owned()).or_default();
        breaker
            .record_panic(now, label)
            .then_some(breaker.open_until)
            .flatten()
    }
}

/// The route an interaction went to: what applies to it also applies to the
/// Views its handler opens, whose clicks have no route.
#[derive(Clone, Debug)]
pub(crate) struct RouteOrigin {
    /// What was used, without data of the use: `component/vote:`,
    /// `modal/vote:`, `flow/signup`, `view/my_bot::Queue`, or the command.
    pub(crate) label: String,
    /// Its scopes, outermost first.
    pub(crate) scopes: Vec<Scope>,
    /// The plugin scope it was registered in.
    pub(crate) plugin: Option<usize>,
    /// Whether its answers are ephemeral by default.
    pub(crate) ephemeral: bool,
}

impl Route {
    /// Whether it answers interactions from `guild`.
    fn serves(&self, guild: Option<GuildId>) -> bool {
        self.home.as_ref().is_none_or(|home| home.contains(guild))
    }
}

/// A plugin scope and the one it was opened in.
struct PluginScope {
    scope: Scope,
    parent: Option<usize>,
}

#[derive(Default)]
struct Breaker {
    panics: VecDeque<Mono>,
    open_until: Option<Mono>,
    trips: u32,
    /// When the breaker last opened.
    last_trip: Option<Mono>,
    /// The handler's `handler` metric label, from the first trip on: the
    /// breaker reports `rda_handler_circuit_open` under it.
    label: Option<String>,
}

impl Breaker {
    fn is_open(&self, now: Mono) -> bool {
        self.open_until.is_some_and(|until| now < until)
    }

    /// Forgets a cooldown that is over; `true` if there was one, so the
    /// breaker just closed.
    fn close_if_over(&mut self, now: Mono) -> bool {
        if self.open_until.is_some_and(|until| now >= until) {
            self.open_until = None;
            return true;
        }
        false
    }

    /// Records a panic of the handler labelled `label`; `true` if it
    /// opened the breaker.
    fn record_panic(&mut self, now: Mono, label: &str) -> bool {
        while self
            .panics
            .front()
            .is_some_and(|&at| now.saturating_duration_since(at) >= BREAKER_WINDOW)
        {
            self.panics.pop_front();
        }
        self.panics.push_back(now);
        if self.panics.len() >= BREAKER_PANICS {
            self.panics.clear();
            // Each trip doubles the cooldown, but not for ever: one burst
            // of panics long ago must not keep a command off for the
            // longest cooldown for the rest of the process's life.
            if self
                .last_trip
                .is_some_and(|at| now.saturating_duration_since(at) >= BREAKER_MEMORY)
            {
                self.trips = 0;
            }
            self.last_trip = Some(now);
            let cooldown = BREAKER_BASE
                .saturating_mul(1 << self.trips.min(10))
                .min(BREAKER_MAX);
            self.trips += 1;
            self.open_until = Some(now.saturating_add(cooldown));
            if self.label.is_none() {
                self.label = Some(label.to_owned());
            }
            return true;
        }
        false
    }
}

/// The definitions of a router's commands, kept in its states so that
/// handlers (the built-in `/help`) can list them. Updated as commands are
/// registered and translated.
#[derive(Default)]
pub(crate) struct Catalog {
    listed: std::sync::RwLock<Vec<Listed>>,
    /// The plugin of each plugin scope, by the scope's index.
    plugins: std::sync::RwLock<Vec<ListedPlugin>>,
    /// The definitions once the bot runs, when no more are added.
    own: std::sync::OnceLock<Vec<CommandSpec>>,
    /// The subcommands added to groups from elsewhere.
    extensions: std::sync::RwLock<super::extend::Extensions>,
}

/// What the catalog knows of a plugin scope.
#[derive(Clone, Copy, Debug)]
struct ListedPlugin {
    /// The plugin's name; `None` for a scope that is no plugin's.
    name: Option<&'static str>,
    /// The type of the plugin.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    type_id: Option<TypeId>,
    /// The scope it was opened in.
    parent: Option<usize>,
    /// Whether it is on in servers that never set it; `None` when it cannot
    /// be switched off.
    toggle: Option<bool>,
}

impl fmt::Debug for Catalog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Catalog").field(&self.specs(None)).finish()
    }
}

/// One registered command in the [`Catalog`]: its definition and the
/// command itself, asked which of its paths are hidden from help or
/// limited to the owners.
#[derive(Clone)]
pub(crate) struct Listed {
    /// The definition, translations included.
    pub(crate) spec: CommandSpec,
    pub(crate) command: Arc<dyn Command>,
    /// The plugin scope it was registered in.
    pub(crate) scope: Option<usize>,
    /// The subcommands added from elsewhere, with the plugin scope that
    /// added each.
    pub(crate) extensions: Vec<(String, Option<usize>)>,
    /// The servers it belongs to; `None` for one that is everywhere.
    pub(crate) home: Option<Arc<Home>>,
}

impl Listed {
    /// The entry of `command`, with its current definition.
    pub(crate) fn new(command: Arc<dyn Command>, scope: Option<usize>) -> Self {
        Self {
            spec: command.spec(),
            command,
            scope,
            extensions: Vec::new(),
            home: None,
        }
    }

    /// The plugin scope of the subcommand at `path` below the command.
    pub(crate) fn scope_at(&self, path: &[&str]) -> Option<usize> {
        path.first()
            .and_then(|name| self.extensions.iter().find(|(added, _)| added == name))
            .map_or(self.scope, |(_, scope)| *scope)
    }
}

impl Catalog {
    /// A copy of the definitions to register with Discord globally, or in
    /// `guild` (those that belong to it included); prefix-only commands are
    /// left out.
    pub(crate) fn specs(&self, guild: Option<GuildId>) -> Vec<CommandSpec> {
        let here = |listed: &Listed| match &listed.home {
            Some(home) => home.contains(guild),
            None => true,
        };
        self.read()
            .iter()
            .filter(|listed| !listed.command.is_prefix_only() && here(listed))
            .map(|listed| listed.spec.clone())
            .collect()
    }

    /// The definitions registered with Discord, those of
    /// certain servers included, for a handler: by then all are there.
    pub(crate) fn own(&self) -> &[CommandSpec] {
        self.own.get_or_init(|| {
            let listed = self.read();
            let shown = listed
                .iter()
                .filter(|listed| !listed.command.is_prefix_only());
            shown.map(|listed| listed.spec.clone()).collect()
        })
    }

    /// A copy of the entries.
    pub(crate) fn listed(&self) -> Vec<Listed> {
        self.read().clone()
    }

    /// The plugins of `scope` and the scopes around it, the innermost first.
    fn plugins_of(&self, scope: usize) -> Vec<ListedPlugin> {
        let plugins = self.plugins.read().unwrap_or_else(PoisonError::into_inner);
        std::iter::successors(plugins.get(scope), |plugin| plugins.get(plugin.parent?))
            .copied()
            .collect()
    }

    /// The name of the plugin of `scope`.
    pub(crate) fn plugin(&self, scope: usize) -> Option<&'static str> {
        self.plugins_of(scope).iter().find_map(|plugin| plugin.name)
    }

    /// The plugins around `scope` that servers can switch off, each with
    /// whether it is on by default.
    pub(crate) fn toggles(&self, scope: usize) -> Vec<(&'static str, bool)> {
        let plugins = self.plugins_of(scope).into_iter();
        plugins
            .filter_map(|plugin| Some((plugin.name?, plugin.toggle?)))
            .collect()
    }

    /// Every plugin that can be switched off, each with whether it is on by
    /// default.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn all_toggles(&self) -> Vec<(&'static str, bool)> {
        let plugins = self.plugins.read().unwrap_or_else(PoisonError::into_inner);
        plugins
            .iter()
            .filter_map(|plugin| Some((plugin.name?, plugin.toggle?)))
            .collect()
    }

    /// The subcommand `name` added to the slash group `group` from elsewhere.
    pub(crate) fn extension(&self, group: &str, name: &str) -> Option<Arc<dyn Command>> {
        let extensions = self
            .extensions
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        extensions.get(group, name)
    }

    /// The [`toggles`](Self::toggles) of the plugin of type `plugin`; `None`
    /// when it was not added.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn toggles_of(&self, plugin: TypeId) -> Option<Vec<(&'static str, bool)>> {
        let scope = self
            .plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .position(|listed| listed.type_id == Some(plugin))?;
        Some(self.toggles(scope))
    }

    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    fn change_plugin(&self, scope: usize, change: impl FnOnce(&mut ListedPlugin)) {
        let mut plugins = self.plugins.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(plugin) = plugins.get_mut(scope) {
            change(plugin);
        }
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Vec<Listed>> {
        self.listed.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Vec<Listed>> {
        self.listed.write().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Routes interactions to handlers by command name or custom ID prefix.
///
/// The client builder and the HTTP-mode builder have one inside and offer the
/// same methods; build one yourself for the commands of a
/// [scope](super::scope).
#[must_use]
pub struct Router {
    clock: Arc<dyn Clock>,
    /// The command routes by kind and name; a kind of `None` is a handler
    /// added with [`command`](Self::command), for every kind.
    commands: HashMap<(Option<i64>, String), Arc<Route>>,
    autocomplete: HashMap<String, Arc<Route>>,
    components: Vec<(String, Arc<Route>)>,
    modals: Vec<(String, Arc<Route>)>,
    /// Gets the commands without a handler of their own.
    unknown_command: Option<Arc<Route>>,
    /// Gets their autocomplete requests.
    unknown_autocomplete: Option<Arc<Route>>,
    /// Turns the pages of the built-in `/help`.
    help_pages: Arc<Route>,
    on_error: Option<Arc<dyn ErrorHandler>>,
    specs: Vec<CommandSpec>,
    /// The definitions of the commands that belong to certain servers.
    guild_specs: Vec<(Arc<Home>, CommandSpec)>,
    /// The servers the commands registered now belong to.
    current_home: Option<Arc<Home>>,
    /// The union of the registered commands' bot permissions.
    bot_permissions: Permissions,
    states: States,
    /// What the bot's author was told already.
    notices: Arc<Notices>,
    middlewares: Middlewares,
    plugin_scopes: Vec<PluginScope>,
    /// The plugin scope new routes belong to.
    current_scope: Option<usize>,
    /// The commands that also run from messages.
    prefix_routes: Vec<Arc<super::prefix::PrefixRoute>>,
    /// The subcommands to add to groups once every command is registered.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pending_extensions: Vec<super::extend::Pending>,
    /// Every route with the settings all of its uses share, or `None`
    /// when they may differ (a group whose subcommands set their own):
    /// what a gateway proxy may defer for the workers.
    #[cfg_attr(not(feature = "redis-broker"), allow(dead_code))]
    defer_hints: Vec<(DeferTarget, Option<ResponseSettings>)>,
    /// The shared values the handlers cannot run without.
    needs: Needs,
}

/// The interactions a route answers, for [`Router::defer_hints`].
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "redis-broker"), allow(dead_code))]
enum DeferTarget {
    /// The command of this name, of this command type or of all.
    Command(Option<u8>, String),
    /// Components whose custom ID starts with this prefix.
    Component(String),
    /// Modals whose custom ID starts with this prefix.
    Modal(String),
}

impl fmt::Debug for Router {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Router")
            .field(
                "commands",
                &self
                    .commands
                    .keys()
                    .map(|(_, name)| name)
                    .collect::<Vec<_>>(),
            )
            .field("components", &self.components.len())
            .field("modals", &self.modals.len())
            .finish_non_exhaustive()
    }
}

impl Router {
    /// A router with no routes.
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            commands: HashMap::new(),
            autocomplete: HashMap::new(),
            components: Vec::new(),
            modals: Vec::new(),
            unknown_command: None,
            unknown_autocomplete: None,
            help_pages: Arc::new(Route {
                handler: Box::new(crate::builtins::turn_help_page),
                settings: None,
                scopes: None,
                plugin: None,
                home: None,
                breakers: Breakers::default(),
            }),
            on_error: None,
            specs: Vec::new(),
            guild_specs: Vec::new(),
            current_home: None,
            bot_permissions: Permissions::empty(),
            notices: Arc::default(),
            middlewares: Middlewares::default(),
            plugin_scopes: Vec::new(),
            current_scope: None,
            prefix_routes: Vec::new(),
            pending_extensions: Vec::new(),
            defer_hints: Vec::new(),
            needs: Needs::default(),
            states: {
                let mut states = States::default();
                states.insert(super::cooldown::CommandCooldowns::default());
                states.insert(super::concurrency::CommandConcurrency::default());
                states.insert(super::guild_state::GuildValues::default());
                states.insert(Catalog::default());
                states.insert(super::background::Background::default());
                #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
                states.insert(super::local::Interactor::new());
                #[cfg(feature = "cache")]
                states.insert(crate::resolve::RestMemo::default());
                states
            },
        }
    }

    /// A warning for each handler that takes a `State<T>` nothing provides.
    /// Ask once everything is registered: a plugin may add the value last.
    #[cfg(any(
        all(feature = "gateway", not(target_arch = "wasm32")),
        feature = "http-mode"
    ))]
    pub(crate) fn missing_states(&self) -> Vec<String> {
        self.needs.missing(&self.states)
    }

    /// The shared values, for event handlers.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn states(&self) -> States {
        self.states.clone()
    }

    /// The clock of the routes.
    pub(crate) fn clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.clock)
    }

    /// Uses `clock` instead of the one given to [`new`](Self::new).
    pub(crate) fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Provides a shared value to every handler: a
    /// [`State<T>`](super::ctx::State) command parameter, or
    /// [`Ctx::state`](super::ctx::Ctx::state). One value per type; a second
    /// value of the same type replaces the first. The value is shared, not
    /// cloned, so it does not have to be `Clone`.
    pub fn state<T: MaybeSend + MaybeSync + 'static>(mut self, value: T) -> Self {
        self.states.insert(value);
        self
    }

    /// Gives the resolver chain an [`ExternalStore`](rda_cache::ExternalStore)
    /// to ask when the local cache does not have a guild's data, before a
    /// REST request: every handler context's `resolve()` (such as
    /// [`Ctx::resolve`](super::ctx::Ctx::resolve)) and `Resolver`
    /// parameter then use it. A second call replaces the first store.
    ///
    /// A typical store is the cache projection a gateway proxy writes to
    /// Redis (`rda::redis::RedisCacheProjection`, feature `redis`), read by
    /// workers whose partitions do not hold a guild and by HTTP-mode bots,
    /// which have no gateway cache. A store that cannot answer is treated
    /// like a miss: the lookup goes on to Discord.
    ///
    /// This is not the bot's durable [`Store`](crate::store::Store) for
    /// its own state; the external store only holds Discord's guild data.
    #[cfg(feature = "cache")]
    pub fn external_store(self, store: impl rda_cache::ExternalStore) -> Self {
        self.state(crate::resolve::ExternalSource(Arc::new(store)))
    }

    /// Replaces the [`RestMemo`](crate::resolve::RestMemo) in which every
    /// handler context's `resolve()` (and `Resolver` parameter) remembers
    /// the guilds, channels and threads it had to fetch over REST because
    /// neither the local cache nor the external store had them. The
    /// default keeps them for 10 seconds, at most 1000 of each kind; when
    /// the gateway runs, the client also forgets a value as soon as an
    /// event changes it. Pass [`RestMemo::disabled`](crate::resolve::RestMemo::disabled)
    /// to ask Discord every time, or a shorter or longer time to trade
    /// requests against how old permissions computed from REST data can
    /// be.
    #[cfg(feature = "cache")]
    pub fn resolver_memo(self, memo: crate::resolve::RestMemo) -> Self {
        self.state(memo)
    }

    /// Registers `command`: routes its uses and its autocomplete requests
    /// to it and adds its definition to [`specs`](Self::specs), for command
    /// sync.
    ///
    /// Each use is first checked against the command's
    /// [`permissions_at`](Command::permissions_at) (its
    /// `user_permissions` and `bot_permissions`, a group's included),
    /// after the middleware and before the command's own checks,
    /// cooldown and concurrency limit, so a refused use costs nothing.
    ///
    /// Its autocomplete requests go through the same permissions (and the
    /// command's `check` functions) first, unless the focused option
    /// opted out (see [`Command::autocomplete_checks_at`]); a refused
    /// request gets no suggestions. Cooldowns and concurrency limits do
    /// not apply to autocomplete.
    ///
    /// The command's [scopes](Command::scopes_at) (its own error handler
    /// and middleware, and its groups') apply to its uses; its error
    /// handlers also get the errors of its autocomplete requests.
    pub fn register(mut self, command: impl Command) -> Self {
        // On wasm32 a command need not be `Send`: everything runs on the
        // one JavaScript thread.
        #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
        let command = Arc::new(command);
        self.add_command(command, Vec::new());
        self
    }

    /// [`register`](Self::register)s `command`, whose subcommands
    /// `extensions` came from elsewhere.
    fn add_command(&mut self, command: Arc<dyn Command>, extensions: Vec<super::extend::Added>) {
        let spec = command.spec();
        let name = spec.name().to_owned();
        let kind = i64::from(spec.kind().value());
        // A group's subcommands may each set their own.
        let fixed = (!spec.has_subcommands()).then(|| command.settings());
        let target = DeferTarget::Command(Some(spec.kind().value()), name.clone());
        let slash = spec.kind() == CommandKind::Slash;
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        let audience = super::local::Audience::of(&spec);
        self.bot_permissions |= command.all_bot_permissions();
        if let Ok(catalog) = self.states.get::<Catalog>() {
            let mut listed = Listed::new(Arc::clone(&command), self.current_scope);
            listed.extensions = extensions
                .iter()
                .map(|added| (added.name.clone(), added.scope))
                .collect();
            listed.home.clone_from(&self.current_home);
            catalog.write().push(listed);
        }
        let prefix_only = command.is_prefix_only();
        let mut needs = StateNeeds::of(if slash && !prefix_only {
            format!("/{name}")
        } else {
            name.clone()
        });
        command.needs_states(&mut needs);
        self.needs
            .add(needs, |path| format!("the command `{path}`"));
        if !prefix_only {
            match &self.current_home {
                Some(home) => self.guild_specs.push((Arc::clone(home), spec)),
                None => self.specs.push(spec),
            }
        }
        if let Some(spec) = command.prefix() {
            let for_prefix = Arc::clone(&command);
            self.prefix_routes
                .push(Arc::new(super::prefix::PrefixRoute {
                    spec,
                    prefix_only,
                    permissions: command.permissions(),
                    ephemeral: command.settings().ephemeral.unwrap_or(false),
                    scope: command.scope(),
                    plugin: self.current_scope,
                    home: self.current_home.clone(),
                    subcommands: command.prefix_subcommands(),
                    extensions: extensions
                        .into_iter()
                        .map(|added| (added.name, added.scopes))
                        .collect(),
                    call: Box::new(move |ctx| for_prefix.call_prefix(ctx)),
                }));
        }
        if prefix_only {
            // Discord never sends an interaction for it.
            return;
        }
        self.defer_hints.push((target, fixed));
        let for_autocomplete = Arc::clone(&command);
        let for_settings = Arc::clone(&command);
        let for_scopes = Arc::clone(&command);
        let scopes: ScopesFn =
            Arc::new(move |interaction: &IncomingInteraction| for_scopes.scopes_at(interaction, 0));
        // The permission built-ins run on autocomplete too (innermost,
        // like on a use), unless the focused option opted out; a refusal
        // is an empty list.
        let mut autocomplete = self.route(move |interaction: IncomingInteraction| {
            if for_autocomplete.autocomplete_checks_at(&interaction, 0)
                && let Err(error) = for_autocomplete
                    .permissions_at(&interaction, 0)
                    .check(&interaction)
            {
                return Box::pin(async move {
                    super::autocomplete::withhold_suggestions(&interaction, error).await?;
                    Ok(())
                }) as BoxFuture<'static, Result>;
            }
            for_autocomplete.autocomplete(interaction)
        });
        autocomplete.scopes = Some(Arc::clone(&scopes));
        autocomplete.home.clone_from(&self.current_home);
        // discord: interactions/application-commands.mdx, "Application
        // Command Structure": only CHAT_INPUT commands have options, so
        // only they autocomplete; the requests are keyed by name, and a
        // context menu command of the same name must not take the slash
        // command's place.
        if slash {
            self.autocomplete
                .insert(name.clone(), Arc::new(autocomplete));
        }
        let route = Route {
            handler: Box::new(move |interaction: IncomingInteraction| {
                // Discord sends no use that the definition does not allow.
                #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
                if interaction.responder.is_local()
                    && let Err(error) = audience.check(&interaction.payload)
                {
                    return Box::pin(async move { Err(error) }) as BoxFuture<'static, Result>;
                }
                if let Err(error) = command.permissions_at(&interaction, 0).check(&interaction) {
                    return Box::pin(async move { Err(error) }) as BoxFuture<'static, Result>;
                }
                command.call(interaction)
            }),
            settings: Some(Box::new(move |interaction: &IncomingInteraction| {
                for_settings.settings_at(interaction, 0)
            })),
            scopes: Some(scopes),
            plugin: self.current_scope,
            home: self.current_home.clone(),
            breakers: Breakers::default(),
        };
        self.commands.insert((Some(kind), name), Arc::new(route));
    }

    /// Every registered command.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn registered_commands(&self) -> Vec<Arc<dyn Command>> {
        let catalog = self.states.get::<Catalog>();
        let listed = catalog.map(|catalog| catalog.listed()).unwrap_or_default();
        listed.into_iter().map(|listed| listed.command).collect()
    }

    /// Adds `command` as a subcommand of the slash command `group` when the
    /// bot is built; see `App::extend_group`.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn extend_group(&mut self, group: &str, command: Arc<dyn Command>) {
        self.pending_extensions.push(super::extend::Pending {
            group: group.to_owned(),
            command,
            owner: self.owner(),
        });
    }

    /// Adds the subcommands of [`extend_group`](Self::extend_group) to their
    /// groups, now that every command is registered.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn apply_extensions(&mut self, problems: &mut Vec<String>) {
        let Ok(catalog) = self.states.get::<Catalog>() else {
            return;
        };
        let pending = std::mem::take(&mut self.pending_extensions);
        for (group, added) in super::extend::by_group(pending) {
            let is_group = |spec: &CommandSpec| {
                spec.kind() == CommandKind::Slash && spec.name() == group.as_str()
            };
            let listed = catalog.listed();
            let found = listed.iter().position(|listed| is_group(&listed.spec));
            let Some(place) = found else {
                problems.extend(super::extend::missing(&group, &added));
                continue;
            };
            let base = &listed[place];
            let around = self.scope_path(base.scope);
            let added: Vec<super::extend::Added> = added
                .into_iter()
                .map(|pending| super::extend::Added {
                    name: pending.command.spec().name().to_owned(),
                    // The scopes the group is in as well already apply.
                    scopes: self
                        .scope_path(pending.owner.scope)
                        .into_iter()
                        .filter(|index| !around.contains(index))
                        .map(|index| self.plugin_scopes[index].scope.clone())
                        .collect(),
                    scope: pending.owner.scope,
                    owner: pending.owner,
                    command: pending.command,
                })
                .collect();
            let owner = self.owner_of(base.scope);
            let added = super::extend::check(&*base.command, owner, added, problems);
            if added.is_empty() {
                continue;
            }
            catalog
                .extensions
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .add(&group, &added);
            let extended = Arc::new(super::extend::Extended::new(
                Arc::clone(&base.command),
                added.clone(),
            ));
            // Registered again in the group's place, so the order stays.
            let spec = self.specs.iter().position(is_group);
            let hint = self.defer_hints.iter().position(|(target, _)| {
                matches!(target, DeferTarget::Command(Some(1), name) if *name == group)
            });
            let prefix = base.command.prefix().and_then(|base| {
                self.prefix_routes
                    .iter()
                    .position(|route| route.spec.name == base.name)
            });
            let outer = self.enter_scope(base.scope);
            self.add_command(extended, added);
            self.enter_scope(outer);
            replace_with_last(&mut catalog.write(), Some(place));
            replace_with_last(&mut self.specs, spec);
            replace_with_last(&mut self.defer_hints, hint);
            replace_with_last(&mut self.prefix_routes, prefix);
        }
    }

    /// Registers a routed `component` (from `#[rda::component]`): clicks
    /// whose custom ID starts with its template's static prefix reach it.
    /// When several prefixes match, the longest wins.
    pub fn register_component(mut self, component: impl Component) -> Self {
        let prefix = component.prefix();
        let mut needs = StateNeeds::of(prefix);
        component.needs_states(&mut needs);
        self.needs
            .add(needs, |path| format!("the component `{path}`"));
        let (settings, scope) = (component.settings(), component.scope());
        self.defer_hints
            .push((DeferTarget::Component(prefix.into()), Some(settings)));
        let route = self.routed(settings, scope, move |interaction: IncomingInteraction| {
            component.call(interaction)
        });
        self.components.push((prefix.into(), Arc::new(route)));
        self
    }

    /// Registers a routed form handler (from `#[rda::modal]`): submissions
    /// whose custom ID starts with its template's static prefix reach it.
    pub fn register_modal(mut self, handler: impl ModalHandler) -> Self {
        let prefix = handler.prefix();
        let mut needs = StateNeeds::of(prefix);
        handler.needs_states(&mut needs);
        self.needs.add(needs, |path| format!("the modal `{path}`"));
        let (settings, scope) = (handler.settings(), handler.scope());
        self.defer_hints
            .push((DeferTarget::Modal(prefix.into()), Some(settings)));
        let route = self.routed(settings, scope, move |interaction: IncomingInteraction| {
            handler.call(interaction)
        });
        self.modals.push((prefix.into(), Arc::new(route)));
        self
    }

    /// The route of a component or form handler with its own `settings` and
    /// `scope`.
    fn routed(
        &self,
        settings: ResponseSettings,
        scope: Scope,
        handler: impl RouteHandler,
    ) -> Route {
        let mut route = self.route(handler);
        route.settings = Some(Box::new(move |_: &IncomingInteraction| settings));
        if !scope.is_empty() {
            route.scopes = Some(Arc::new(move |_: &IncomingInteraction| vec![scope.clone()]));
        }
        route
    }

    /// Replaces every command definition with `change(definition)`; the
    /// client uses it to add translations.
    #[cfg_attr(not(feature = "i18n"), allow(dead_code))]
    pub(crate) fn map_specs(&mut self, mut change: impl FnMut(CommandSpec) -> CommandSpec) {
        let before = std::mem::take(&mut self.specs);
        self.specs = before.iter().cloned().map(&mut change).collect();
        if let Ok(catalog) = self.states.get::<Catalog>() {
            for listed in catalog.write().iter_mut() {
                // Each command is changed once: `change` may count or
                // collect them. The catalog also holds the prefix-only
                // commands, which `specs` leaves out.
                let place = before.iter().position(|spec| {
                    spec.kind() == listed.spec.kind() && spec.name() == listed.spec.name()
                });
                listed.spec = match place {
                    Some(place) => self.specs[place].clone(),
                    None => change(listed.spec.clone()),
                };
                for (_, spec) in &mut self.guild_specs {
                    if spec.kind() == listed.spec.kind() && spec.name() == listed.spec.name() {
                        *spec = listed.spec.clone();
                    }
                }
            }
        }
    }

    /// What a gateway proxy may defer for the workers running this router,
    /// with `fallback` for the settings no route sets: each route's
    /// automatic defer, as the worker would send it. A group whose
    /// subcommands may set their own is never deferred by the proxy.
    #[cfg(feature = "redis-broker")]
    pub(crate) fn defer_registry(
        &self,
        fallback: ResponseSettings,
    ) -> rda_redis::broker::claims::DeferRegistry {
        use super::command::Defer;
        use rda_model::interaction::ApplicationCommandType;
        use rda_redis::broker::claims::{DeferMode, DeferRegistry};
        let mut registry = DeferRegistry::new();
        for (target, settings) in &self.defer_hints {
            let mode = match settings.map(|settings| settings.or(fallback)) {
                None => DeferMode::Off,
                Some(settings) => {
                    let ephemeral = settings.ephemeral == Some(true);
                    match settings.defer {
                        Some(Defer::Auto) => DeferMode::auto(ephemeral),
                        Some(Defer::Ephemeral) => DeferMode::auto(true),
                        Some(Defer::Reply) => DeferMode::reply(ephemeral),
                        _ => DeferMode::Off,
                    }
                }
            };
            match target {
                DeferTarget::Command(kind, name) => {
                    let kind = kind.map(|kind| ApplicationCommandType::from_value(kind.into()));
                    registry.command(kind, name, mode);
                }
                DeferTarget::Component(prefix) => registry.component(prefix, mode),
                DeferTarget::Modal(prefix) => registry.modal(prefix, mode),
            }
        }
        registry
    }

    /// The custom ID prefixes of the component and modal routes, each
    /// with `"component"` or `"modal"`, for the setup checks.
    pub(crate) fn custom_id_prefixes(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let components = self
            .components
            .iter()
            .map(|(prefix, _)| ("component", prefix.as_str()));
        let modals = self
            .modals
            .iter()
            .map(|(prefix, _)| ("modal", prefix.as_str()));
        components.chain(modals)
    }

    /// Registers with `add` the commands that belong to `guilds` alone.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn in_guilds(
        mut self,
        mut guilds: Vec<GuildId>,
        add: impl FnOnce(Self) -> Self,
    ) -> Self {
        guilds.sort_unstable();
        guilds.dedup();
        self.current_home = Some(Arc::new(Home {
            guilds,
            dev_guild: OnceLock::new(),
        }));
        let mut router = add(self);
        router.current_home = None;
        router
    }

    /// The definitions of the commands that belong to certain servers.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn guild_specs(&self) -> &[(Arc<Home>, CommandSpec)] {
        &self.guild_specs
    }

    /// Makes the commands that belong to certain servers work in the dev
    /// guild too.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn add_dev_guild(&self, guild: GuildId) {
        let specs = self.guild_specs.iter().map(|(home, _)| home);
        // Commands that are used through messages only have no definition.
        let prefixed = self.prefix_routes.iter();
        for home in specs.chain(prefixed.filter_map(|route| route.home.as_ref())) {
            if !home.guilds.contains(&guild) {
                let _ = home.dev_guild.set(guild);
            }
        }
    }

    /// Whether commands without a handler of their own are handled.
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(crate) fn handles_unknown_commands(&self) -> bool {
        self.unknown_command.is_some()
    }

    /// The registered commands that also run from messages.
    pub(crate) fn prefix_routes(&self) -> &[Arc<super::prefix::PrefixRoute>] {
        &self.prefix_routes
    }

    /// The definitions of the registered [`Command`]s, to pass to
    /// [`Http::sync_commands`](rda_http::client::Http::sync_commands).
    pub fn specs(&self) -> &[CommandSpec] {
        &self.specs
    }

    /// Every permission the registered commands may need the bot to have:
    /// the union of their
    /// [`all_bot_permissions`](Command::all_bot_permissions), subcommands
    /// included. Request it in the bot's invite link to ask for no more
    /// than the commands use; see
    /// [`PermissionsExt::from_commands`](crate::ext::PermissionsExt::from_commands)
    /// for the same without a router.
    ///
    /// Handlers added with [`command`](Self::command) declare nothing, so
    /// they add nothing.
    pub fn bot_permissions(&self) -> Permissions {
        self.bot_permissions
    }

    /// Handles the command `name`, of every kind (slash and context
    /// menu). A command [registered](Self::register) under the same name
    /// takes the uses of its own kind instead.
    pub fn command(mut self, name: impl Into<String>, handler: impl RouteHandler) -> Self {
        let route = Arc::new(self.route(handler));
        let name = name.into();
        self.defer_hints.push((
            DeferTarget::Command(None, name.clone()),
            Some(ResponseSettings::new()),
        ));
        self.commands.insert((None, name), route);
        self
    }

    /// Handles the commands that have no handler of their own, such as those
    /// a server made for itself; see
    /// `ClientBuilder::unknown_command`. A second call replaces the first.
    ///
    /// Without it such a command is answered with "This isn't available
    /// right now.", and logged as a warning the first time.
    pub fn unknown_command<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(Ctx) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future<Output = Result> + MaybeSend + 'static,
    {
        let handler = Arc::new(handler);
        let route = self.route(move |interaction: IncomingInteraction| {
            let handler = Arc::clone(&handler);
            async move { handler(Ctx::new(interaction)?).await }
        });
        self.unknown_command = Some(Arc::new(route));
        self
    }

    /// Suggests values for the options of commands that have no handler of
    /// their own; see `ClientBuilder::unknown_autocomplete`. A second call
    /// replaces the first.
    ///
    /// Without it nothing is suggested for such a command.
    pub fn unknown_autocomplete<F, Fut>(mut self, completer: F) -> Self
    where
        F: Fn(AutocompleteCtx, String) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future + MaybeSend + 'static,
        Fut::Output: super::autocomplete::IntoSuggestions,
    {
        let completer = Arc::new(completer);
        let route = self.route(move |interaction: IncomingInteraction| {
            let completer = Arc::clone(&completer);
            async move {
                let ctx = AutocompleteCtx::new(interaction)?;
                let typed = ctx.focused().raw;
                let suggestions = super::autocomplete::IntoSuggestions::try_into_suggestions(
                    completer(ctx.clone(), typed).await,
                )?;
                super::autocomplete::suggest(&ctx.interaction().responder, suggestions).await?;
                Ok(())
            }
        });
        self.unknown_autocomplete = Some(Arc::new(route));
        self
    }

    /// Handles autocomplete requests of the command `name`.
    pub fn autocomplete(mut self, name: impl Into<String>, handler: impl RouteHandler) -> Self {
        let route = Arc::new(self.route(handler));
        self.autocomplete.insert(name.into(), route);
        self
    }

    /// Handles component clicks whose custom ID starts with `prefix`; the
    /// longest matching prefix wins.
    pub fn component(mut self, prefix: impl Into<String>, handler: impl RouteHandler) -> Self {
        let route = Arc::new(self.route(handler));
        let prefix = prefix.into();
        self.defer_hints.push((
            DeferTarget::Component(prefix.clone()),
            Some(ResponseSettings::new()),
        ));
        self.components.push((prefix, route));
        self
    }

    /// Handles modal submissions whose custom ID starts with `prefix`; the
    /// longest matching prefix wins.
    pub fn modal(mut self, prefix: impl Into<String>, handler: impl RouteHandler) -> Self {
        let route = Arc::new(self.route(handler));
        let prefix = prefix.into();
        self.defer_hints.push((
            DeferTarget::Modal(prefix.clone()),
            Some(ResponseSettings::new()),
        ));
        self.modals.push((prefix, route));
        self
    }

    /// Sets the global error handler, replacing an earlier one. It gets
    /// the errors of every route after the error handlers of the route's
    /// command, groups and plugin have handed them on, and before the
    /// default presentation ([`present_error`]). See
    /// [`scope`](super::scope) for the whole chain.
    pub fn on_error(mut self, handler: impl ErrorHandler) -> Self {
        self.on_error = Some(Arc::new(handler));
        self
    }

    /// Whether a global error handler is set.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn has_error_handler(&self) -> bool {
        self.on_error.is_some()
    }

    /// Registers the routes `routes` adds inside `scope`: its error
    /// handler and middleware apply to those commands, components and
    /// modals only, inside the router's own (see [`scope`](super::scope)
    /// for the order). This is what a plugin's registrations go through;
    /// use it directly for a bare router.
    ///
    /// Scopes nest: routes added in a `scoped` call inside another
    /// belong to both, the inner one closer to the handler. Middleware
    /// added with [`middleware`](Self::middleware) inside `routes` are
    /// global as usual; put scoped ones in `scope`.
    ///
    /// ```
    /// use std::sync::Arc;
    ///
    /// use rda::interaction::IncomingInteraction;
    /// use rda::interaction::router::{ErrorCtx, Router};
    /// use rda::interaction::scope::Scope;
    /// use rda::time::RealClock;
    ///
    /// async fn export(_: IncomingInteraction) -> rda::Result {
    ///     Err(rda::Error::internal("the export service is down"))
    /// }
    ///
    /// let reports = Scope::new().on_error(async |ctx: ErrorCtx| {
    ///     // Handles the errors of the commands inside the scope only.
    ///     ctx.reply_default().await;
    ///     Ok(())
    /// });
    /// let router = Router::new(Arc::new(RealClock::new()))
    ///     .scoped(reports, |router| router.command("export", export));
    /// # let _ = router;
    /// ```
    pub fn scoped(mut self, scope: Scope, routes: impl FnOnce(Self) -> Self) -> Self {
        let (outer, index) = self.open_scope();
        *self.plugin_scope_mut(index) = scope;
        let mut router = routes(self);
        router.close_scope(outer);
        router
    }

    /// Makes `scope` the one new routes belong to; returns the one before.
    #[cfg_attr(
        not(any(
            feature = "flows",
            all(feature = "gateway", not(target_arch = "wasm32"))
        )),
        allow(dead_code)
    )]
    pub(crate) fn enter_scope(&mut self, scope: Option<usize>) -> Option<usize> {
        std::mem::replace(&mut self.current_scope, scope)
    }

    /// Who registers now.
    pub(crate) fn owner(&self) -> Owner {
        self.owner_of(self.current_scope)
    }

    /// The plugin of `scope`, or the bot itself.
    pub(crate) fn owner_of(&self, scope: Option<usize>) -> Owner {
        let catalog = self.states.get::<Catalog>().ok();
        Owner {
            plugin: scope
                .zip(catalog)
                .and_then(|(scope, catalog)| catalog.plugin(scope)),
            scope,
        }
    }

    /// Who registered the commands named `name`.
    pub(crate) fn owners_of(&self, name: &str) -> Vec<Owner> {
        let Ok(catalog) = self.states.get::<Catalog>() else {
            return Vec::new();
        };
        let listed = catalog.listed();
        let named = listed.iter().filter(|listed| listed.spec.name() == name);
        named.map(|listed| self.owner_of(listed.scope)).collect()
    }

    /// `scope` and the plugin scopes around it, the outermost first.
    pub(crate) fn scope_path(&self, scope: Option<usize>) -> Vec<usize> {
        let mut path: Vec<usize> = std::iter::successors(scope, |index| {
            self.plugin_scopes
                .get(*index)
                .and_then(|entry| entry.parent)
        })
        .collect();
        path.reverse();
        path
    }

    /// The scopes of the plugins.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn plugin_indexes(&self) -> std::ops::Range<usize> {
        0..self.plugin_scopes.len()
    }

    /// The event middleware of the plugin scopes `path`, in that order.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn plugin_event_chain(&self, path: &[usize]) -> Chain<point::Event> {
        Chain::concat(
            path.iter()
                .filter_map(|index| Some(self.plugin_scopes.get(*index)?.scope.event_chain())),
        )
    }

    /// Whether `inner` is `outer` or inside it; the bot itself is around
    /// every plugin.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn encloses(&self, outer: Option<usize>, inner: Option<usize>) -> bool {
        outer.is_none_or(|outer| self.scope_path(inner).contains(&outer))
    }

    /// Changes the shared value of type `T`, made with `T::default()` when
    /// there is none; `false` when a handler holds it already.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn update_state<T: Default + Send + Sync + 'static>(
        &mut self,
        change: impl FnOnce(&mut T),
    ) -> bool {
        self.states.update(change)
    }

    /// Opens a new, empty plugin scope inside the current one and makes
    /// it current. Returns the scope that was current before, to restore
    /// with [`close_scope`](Self::close_scope), and the new scope's index.
    pub(crate) fn open_scope(&mut self) -> (Option<usize>, usize) {
        let outer = self.current_scope;
        self.plugin_scopes.push(PluginScope {
            scope: Scope::new(),
            parent: outer,
        });
        if let Ok(catalog) = self.states.get::<Catalog>() {
            let mut plugins = catalog
                .plugins
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            plugins.push(ListedPlugin {
                name: None,
                #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
                type_id: None,
                parent: outer,
                toggle: None,
            });
        }
        let index = self.plugin_scopes.len() - 1;
        self.current_scope = Some(index);
        (outer, index)
    }

    /// Makes `outer` (from [`open_scope`](Self::open_scope)) current
    /// again.
    pub(crate) fn close_scope(&mut self, outer: Option<usize>) {
        self.current_scope = outer;
    }

    /// Names the plugin of scope `index`, for lists of the commands.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn name_plugin(&self, index: usize, name: &'static str, type_id: TypeId) {
        if let Ok(catalog) = self.states.get::<Catalog>() {
            catalog.change_plugin(index, |plugin| {
                plugin.name = Some(name);
                plugin.type_id = Some(type_id);
            });
        }
    }

    /// Notes that servers can switch off the plugin of scope `index`, and
    /// whether it is on in those that never did.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn note_toggle(&self, index: usize, default: bool) {
        if let Ok(catalog) = self.states.get::<Catalog>() {
            catalog.change_plugin(index, |plugin| plugin.toggle = Some(default));
        }
    }

    /// The names of the plugins that servers can switch off.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn toggleable_plugins(&self) -> Vec<&'static str> {
        let Ok(catalog) = self.states.get::<Catalog>() else {
            return Vec::new();
        };
        let plugins = catalog
            .plugins
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        plugins
            .iter()
            .filter(|plugin| plugin.toggle.is_some())
            .filter_map(|plugin| plugin.name)
            .collect()
    }

    /// The plugin scope `index`, to add to while its plugin sets up.
    pub(crate) fn plugin_scope_mut(&mut self, index: usize) -> &mut Scope {
        &mut self.plugin_scopes[index].scope
    }

    /// A route for `handler` in the current plugin scope.
    fn route(&self, handler: impl RouteHandler) -> Route {
        Route {
            handler: Box::new(handler),
            settings: None,
            scopes: None,
            plugin: self.current_scope,
            home: None,
            breakers: Breakers::default(),
        }
    }

    /// The plugin scope `route` belongs to for `interaction`: the one it was
    /// registered in, or for the shared route of the flows that of the
    /// flow.
    fn plugin_of(&self, route: &Route, interaction: &IncomingInteraction) -> Option<usize> {
        #[cfg(feature = "flows")]
        if let Some((_, scope)) = crate::flow::route_of(&self.states, &interaction.core) {
            return scope;
        }
        let _ = interaction;
        route.plugin
    }

    /// Where `interaction` goes, for what its handler opens.
    fn origin(
        &self,
        route: &Route,
        interaction: &IncomingInteraction,
        label: &str,
        scopes: Vec<Scope>,
    ) -> RouteOrigin {
        let core = &interaction.core;
        let label = match core.kind {
            #[cfg(feature = "flows")]
            _ if crate::flow::route_of(&self.states, core).is_some() => {
                let name = crate::flow::route_of(&self.states, core).map_or("", |(name, _)| name);
                format!("flow/{name}")
            }
            InteractionType::MessageComponent => format!("component/{label}"),
            InteractionType::ModalSubmit => format!("modal/{label}"),
            _ => label.to_owned(),
        };
        RouteOrigin {
            label,
            scopes,
            plugin: self.plugin_of(route, interaction),
            ephemeral: interaction.responder.is_ephemeral_by_default(),
        }
    }

    /// The non-empty scopes `route` belongs to for `interaction`,
    /// outermost first: its plugins', then its command's.
    fn scopes_of(&self, route: &Route, interaction: &IncomingInteraction) -> Vec<Scope> {
        let mut scopes = self.plugin_scopes_of(self.plugin_of(route, interaction));
        if let Some(own) = &route.scopes {
            scopes.extend(own(interaction));
        }
        scopes.retain(|scope| !scope.is_empty());
        scopes
    }

    /// The scopes of plugin scope `plugin` and the ones around it,
    /// outermost first.
    fn plugin_scopes_of(&self, plugin: Option<usize>) -> Vec<Scope> {
        self.scope_path(plugin)
            .into_iter()
            .filter_map(|index| Some(self.plugin_scopes.get(index)?.scope.clone()))
            .collect()
    }

    /// The non-empty scopes of the prefix command `route`, outermost
    /// first: its plugins', then its command's, as for its slash uses.
    pub(crate) fn prefix_scopes(&self, route: &super::prefix::PrefixRoute) -> Vec<Scope> {
        let mut scopes = self.plugin_scopes_of(route.plugin);
        scopes.push(route.scope.clone());
        scopes.retain(|scope| !scope.is_empty());
        scopes
    }

    /// The error handlers for a route in `scopes`, the innermost first and
    /// the global one last.
    pub(crate) fn error_handlers(&self, scopes: &[Scope]) -> Vec<Arc<dyn ErrorHandler>> {
        scopes
            .iter()
            .rev()
            .filter_map(|scope| scope.error_handler().cloned())
            .chain(self.on_error.clone())
            .collect()
    }

    /// Adds a middleware, after the ones of its point added so far: a
    /// [`middleware::command`](crate::middleware::command),
    /// [`component`](crate::middleware::component),
    /// [`modal`](crate::middleware::modal),
    /// [`autocomplete`](crate::middleware::autocomplete),
    /// [`interaction`](crate::middleware::interaction) or
    /// [`outgoing`](crate::middleware::outgoing) one, or your own
    /// [`Middleware`] type. See the [`middleware`](crate::middleware)
    /// module for the order and how a middleware stops a call.
    ///
    /// Event middleware ([`point::Event`]) only run when the router is
    /// part of a [`Client`]: register them with
    /// [`ClientBuilder::middleware`].
    ///
    #[cfg_attr(feature = "gateway", doc = "[`Client`]: crate::client::Client")]
    #[cfg_attr(not(feature = "gateway"), doc = "[`Client`]: crate#feature-flags")]
    #[cfg_attr(
        feature = "gateway",
        doc = "[`ClientBuilder::middleware`]: crate::client::ClientBuilder::middleware"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`ClientBuilder::middleware`]: crate#feature-flags"
    )]
    pub fn middleware<I: Invocation>(mut self, middleware: impl Middleware<I>) -> Self {
        self.middlewares.add(middleware);
        self
    }

    /// The registered middleware of point `I`.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn middleware_chain<I: Invocation>(&self) -> Chain<I> {
        self.middlewares.chain()
    }

    /// The chain of point `I` for a route in `scopes`: the global
    /// middleware first (outermost), then each scope's.
    pub(crate) fn chain<I: crate::middleware::ScopedInvocation>(
        &self,
        scopes: &[Scope],
    ) -> Chain<I> {
        Chain::concat(
            std::iter::once(self.middlewares.chain::<I>())
                .chain(scopes.iter().map(Scope::chain::<I>)),
        )
    }

    /// Makes `interaction`'s responder pass its replies through the
    /// global outgoing middleware and those of `scopes`, the global ones
    /// outermost. Only the first call per interaction counts.
    fn attach_outgoing(&self, interaction: &IncomingInteraction, scopes: &[Scope]) {
        let chain = Chain::concat(
            std::iter::once(self.middlewares.chain::<point::Outgoing>())
                .chain(scopes.iter().map(Scope::chain::<point::Outgoing>)),
        );
        if !chain.is_empty() {
            interaction.responder.set_outgoing(chain);
        }
    }

    /// The `handler` label of the route `core` goes to, without a
    /// subcommand: the command's name, or the registered custom ID prefix of a component or modal
    /// (never the whole custom ID, which may carry data), or `unknown`, also
    /// for the commands [`unknown_command`](Self::unknown_command) gets.
    fn metric_label(&self, core: &InteractionCore) -> String {
        let by_prefix = |routes: &[(String, Arc<Route>)]| {
            let custom_id = core.custom_id.as_deref()?;
            routes
                .iter()
                .map(|(prefix, _)| prefix)
                .filter(|prefix| custom_id.starts_with(prefix.as_str()))
                .max_by_key(|prefix| prefix.len())
                .cloned()
        };
        let label = match core.kind {
            // A name without a handler of its own was chosen by a server, and
            // there can be any number of those.
            InteractionType::ApplicationCommand => core.name.clone().filter(|name| {
                let mut key = (Some(command_type(core)), name.clone());
                let registered = self.commands.contains_key(&key);
                key.0 = None;
                registered || self.commands.contains_key(&key)
            }),
            InteractionType::ApplicationCommandAutocomplete => core
                .name
                .clone()
                .filter(|name| self.autocomplete.contains_key(name)),
            InteractionType::MessageComponent => by_prefix(&self.components)
                .or_else(|| is_help_page(core).then(|| crate::builtins::HELP_PAGES.to_owned())),
            InteractionType::ModalSubmit => by_prefix(&self.modals),
            _ => None,
        };
        label.unwrap_or_else(|| UNKNOWN_LABEL.to_owned())
    }

    /// Whether each handler whose panic breaker ever opened has it open at
    /// `now`, by the handler's metric label, for `rda_handler_circuit_open`.
    /// A label shared by several routes (a command and its autocomplete)
    /// is open while any of them is. Handlers whose breaker never opened
    /// are left out.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn circuits(&self, now: Mono) -> Vec<(String, bool)> {
        let routes = self
            .commands
            .values()
            .chain(self.autocomplete.values())
            .chain(self.components.iter().map(|(_, route)| route))
            .chain(self.modals.iter().map(|(_, route)| route))
            .chain(&self.unknown_command)
            .chain(&self.unknown_autocomplete);
        let mut circuits: Vec<(String, bool)> = Vec::new();
        for route in routes {
            for breaker in route.breakers.lock().values() {
                let Some(label) = &breaker.label else {
                    continue;
                };
                let open = breaker.is_open(now);
                match circuits.iter_mut().find(|(known, _)| known == label) {
                    Some((_, known)) => *known |= open,
                    None => circuits.push((label.clone(), open)),
                }
            }
        }
        circuits
    }

    fn find(&self, core: &InteractionCore) -> Option<Arc<Route>> {
        let by_prefix = |routes: &[(String, Arc<Route>)]| {
            let custom_id = core.custom_id.as_deref()?;
            routes
                .iter()
                .filter(|(prefix, _)| custom_id.starts_with(prefix.as_str()))
                .max_by_key(|(prefix, _)| prefix.len())
                .map(|(_, route)| Arc::clone(route))
        };
        match core.kind {
            InteractionType::ApplicationCommand => {
                // A slash command and a context menu command may share a
                // name, so the kind picks the route; a handler added by
                // name alone takes what no registered command does.
                let mut key = (Some(command_type(core)), core.name.clone()?);
                // A server may have made a command of its own with the name
                // of one that belongs to another server.
                if let Some(route) = self.commands.get(&key)
                    && route.serves(core.guild_id)
                {
                    return Some(Arc::clone(route));
                }
                key.0 = None;
                let named = self.commands.get(&key);
                named.or(self.unknown_command.as_ref()).cloned()
            }
            InteractionType::ApplicationCommandAutocomplete => {
                let named = self.autocomplete.get(core.name.as_deref()?);
                let named = named.filter(|route| route.serves(core.guild_id));
                named.or(self.unknown_autocomplete.as_ref()).cloned()
            }
            InteractionType::MessageComponent => by_prefix(&self.components)
                .or_else(|| is_help_page(core).then(|| Arc::clone(&self.help_pages))),
            InteractionType::ModalSubmit => by_prefix(&self.modals),
            _ => None,
        }
    }
}

/// Whether `core` is a click on a confirmation or on pages. No handler has
/// those buttons, so the prompt is over.
fn is_prompt(core: &InteractionCore) -> bool {
    core.kind == InteractionType::MessageComponent
        && core
            .custom_id
            .as_deref()
            .is_some_and(|id| id.starts_with("rda:confirm:") || id.starts_with("rda:page:"))
}

/// Whether `core` is a click on the pages of the built-in `/help`.
fn is_help_page(core: &InteractionCore) -> bool {
    core.custom_id
        .as_deref()
        .is_some_and(|id| id.starts_with(crate::builtins::HELP_PAGES))
}

impl InteractionHandler for Router {
    fn settings(&self, interaction: &IncomingInteraction) -> ResponseSettings {
        // The worker asks for the settings of every interaction, also of
        // those a View or a waiting handler takes instead of a route, so
        // their replies pass the outgoing middleware too: a View's those of
        // the handler that opened it, and like its they are ephemeral.
        let Some(route) = self.find(&interaction.core) else {
            let origin = view_origin(interaction);
            let scopes = origin.as_ref().map_or(&[][..], |origin| &origin.scopes);
            self.attach_outgoing(interaction, scopes);
            return if origin.is_some_and(|origin| origin.ephemeral) {
                ResponseSettings::new().ephemeral(true)
            } else {
                ResponseSettings::default()
            };
        };
        self.attach_outgoing(interaction, &self.scopes_of(&route, interaction));
        route
            .settings
            .as_ref()
            .map(|settings| settings(interaction))
            .unwrap_or_default()
    }

    fn handle(&self, mut interaction: IncomingInteraction) -> BoxFuture<'static, ()> {
        interaction.states = self.states.clone();
        let route = self.find(&interaction.core);
        let scopes = route
            .as_ref()
            .map(|route| self.scopes_of(route, &interaction))
            .unwrap_or_default();
        self.attach_outgoing(&interaction, &scopes);
        let chains = Chains {
            commands: self.chain(&scopes),
            components: self.chain(&scopes),
            modals: self.chain(&scopes),
            autocomplete: self.chain(&scopes),
        };
        // The command's first (innermost), the global one last.
        let error_handlers = self.error_handlers(&scopes);
        let clock = Arc::clone(&self.clock);
        let translator = Translator::new(&interaction.states, &interaction.payload);
        let label = self.metric_label(&interaction.core);
        let shown = interaction
            .command_path()
            .map_or_else(|| label.clone(), std::borrow::Cow::into_owned);
        if let Some(route) = &route {
            let origin = self.origin(route, &interaction, &label, scopes);
            interaction.origin = Some(Arc::new(origin));
        }
        // Each subcommand is a handler of its own. Names that servers chose
        // stay `unknown`: there can be any number of them.
        let label = if label == UNKNOWN_LABEL {
            label
        } else {
            shown.clone()
        };
        let notices = Arc::clone(&self.notices);
        Box::pin(async move {
            let responder = interaction.responder.clone();
            let http = responder.http().clone();
            let Some(route) = route else {
                notices.no_handler(&interaction.core);
                let text = if is_prompt(&interaction.core) {
                    translator.show_key(texts::VIEW_EXPIRED, EXPIRED)
                } else {
                    translator.show_key(texts::NOT_AVAILABLE, UNKNOWN)
                };
                let unknown = Reply::new().content(text).ephemeral();
                if interaction.core.kind != InteractionType::ApplicationCommandAutocomplete {
                    let _ = responder.reply(unknown).await;
                }
                return;
            };
            let path = if route.scopes.is_some() {
                shown.as_str()
            } else {
                ""
            };
            let autocomplete =
                interaction.core.kind == InteractionType::ApplicationCommandAutocomplete;
            let (open, closed) = route.breakers.check(path, clock.mono());
            if closed {
                crate::observe::handler_circuit(&http, &label, false);
                notices::breaker_closed(&label);
            }
            if open {
                if autocomplete {
                    // Only choices can answer it; no suggestions it is.
                    return;
                }
                let _ = responder
                    .reply(
                        Reply::new()
                            .content(
                                translator.show_key(texts::TEMPORARILY_UNAVAILABLE, UNAVAILABLE),
                            )
                            .ephemeral(),
                    )
                    .await;
                return;
            }
            let core = interaction.core.clone();
            let states = interaction.states.clone();
            let deadline = interaction.deadline.clone();
            let this_use = Arc::clone(&interaction.this_use);
            let call = CatchPanic::call(|| invoke(Arc::clone(&route), interaction, &chains));
            let started = clock.mono();
            let outcome = match &deadline {
                Some(deadline) => before(call, clock.sleep_until(deadline.at)).await,
                None => Some(call.await),
            };
            crate::observe::handler_duration(
                &http,
                &label,
                clock.mono().saturating_duration_since(started),
            );
            let timed_out = outcome.is_none();
            let result = match outcome {
                Some(Ok(result)) => result,
                // The handler's future is dropped here; the error handlers
                // still get to answer before the worker's final cutoff.
                None => Err(deadline.as_ref().map_or_else(
                    || Error::internal("the handler timed out"),
                    |deadline| {
                        deadline.expire();
                        Error::timeout(deadline.limit)
                    },
                )),
                Some(Err(panic)) => {
                    let now = clock.mono();
                    if let Some(until) = route.breakers.record_panic(path, now, &label) {
                        crate::observe::handler_circuit(&http, &label, true);
                        notices::breaker_opened(
                            &label,
                            BREAKER_PANICS,
                            until.saturating_duration_since(now),
                        );
                    }
                    crate::observe::handler_panic(&http, &label);
                    // The route label (command name or registered custom ID
                    // prefix), never the custom ID itself: it can carry
                    // signed state and user input.
                    Err(Error::internal(format!(
                        "the handler for `{shown}` panicked{panic}"
                    )))
                }
            };
            let ending = match result {
                Ok(()) => Ending::Fine,
                Err(error) => {
                    crate::observe::handler_error(&http, &label, &error);
                    log_handler_error(Some(&shown), &error);
                    let mut ending = Ending::of(&error);
                    // The user waits where they sent the form, if the
                    // handler got that far.
                    let submission = this_use.unanswered_submission().await;
                    let answer = submission.as_ref().unwrap_or(&responder);
                    let source = ErrorSource::Interaction {
                        core: core.clone(),
                        responder: answer.clone(),
                        states,
                    };
                    let unhandled =
                        run_error_handlers(&error_handlers, error, &source, &translator).await;
                    // An autocomplete request can only be answered with
                    // choices: an empty list, and the error is only logged.
                    // After a timeout Discord says itself that there are none.
                    if autocomplete {
                        if !timed_out {
                            let none = Vec::<super::autocomplete::Suggestion>::new();
                            let _ = super::autocomplete::suggest(answer, none).await;
                        }
                    } else if let Some(error) = unhandled {
                        present(answer, &error, &translator).await;
                        ending = ending.presented();
                    }
                    if !matches!(ending, Ending::Failed)
                        && let Some(submission) = submission
                        && submission.is_unanswered().await
                    {
                        // Nothing was to be told; the form still has to close.
                        submission.dismiss().await;
                    }
                    ending
                }
            };
            // Only a command and a form it opened show that no answer came;
            // a task the handler started may still send it.
            if core.message_id.is_none()
                && !autocomplete
                && this_use.may_still_answer()
                && (responder.is_unanswered().await
                    || this_use.unanswered_submission().await.is_some())
            {
                if !responder.is_armed() {
                    responder.arm_auto_defer(responder.is_ephemeral_by_default());
                }
                let tracker = responder.tracker().clone();
                let (responder, shown) = (responder.clone(), shown.clone());
                let notices = Arc::clone(&notices);
                drop(tracker.spawn(async move {
                    let ended = std::pin::pin!(this_use.tasks_ended());
                    if let Some(deadline) = &deadline {
                        let _ = before(ended, clock.sleep_until(deadline.at)).await;
                    } else {
                        ended.await;
                    }
                    ending
                        .settle(&this_use, &responder, &translator, &notices, &shown)
                        .await;
                }));
            } else {
                ending
                    .settle(&this_use, &responder, &translator, &notices, &shown)
                    .await;
            }
            notices.first_answer(&shown, &responder);
        })
    }

    fn handle_view(
        &self,
        mut interaction: IncomingInteraction,
        views: super::view::Views,
    ) -> BoxFuture<'static, ()> {
        interaction.states = self.states.clone();
        // A View has no route of its own: what applies to the handler that
        // opened it applies to its clicks too, the global error handler
        // last.
        let origin = views.origin_of(&interaction.core);
        let error_handlers =
            self.error_handlers(origin.as_ref().map_or(&[], |origin| &origin.scopes));
        interaction.origin.clone_from(&origin);
        let translator = Translator::new(&interaction.states, &interaction.payload);
        let notices = Arc::clone(&self.notices);
        Box::pin(async move {
            let core = interaction.core.clone();
            let responder = interaction.responder.clone();
            let states = interaction.states.clone();
            let label = origin.as_ref().map_or("view", |origin| &origin.label);
            let plugin = origin.as_ref().and_then(|origin| origin.plugin);
            let work = async move {
                if let Some(plugin) = plugin {
                    super::commands::check_on(&interaction, plugin).await?;
                }
                views.dispatch(interaction).await
            };
            let result = match CatchPanic(Box::pin(work)).await {
                Ok(result) => result,
                Err(panic) => {
                    crate::observe::handler_panic(responder.http(), "view");
                    Err(Error::internal(format!(
                        "the handler for `{label}` panicked{panic}"
                    )))
                }
            };
            notices.first_answer(label, &responder);
            let Err(error) = result else {
                return;
            };
            crate::observe::handler_error(responder.http(), "view", &error);
            log_handler_error(Some(label), &error);
            let mut ending = Ending::of(&error);
            let source = ErrorSource::Interaction {
                core,
                responder: responder.clone(),
                states,
            };
            if let Some(error) =
                run_error_handlers(&error_handlers, error, &source, &translator).await
            {
                present(&responder, &error, &translator).await;
                ending = ending.presented();
            }
            ending
                .settle_one(&responder, &translator, &notices, label)
                .await;
        })
    }

    fn has_interaction_middleware(&self) -> bool {
        !self.middlewares.chain::<point::Interaction>().is_empty()
    }

    fn enter(
        &self,
        mut interaction: IncomingInteraction,
        onward: super::worker::Onward,
    ) -> BoxFuture<'static, ()> {
        interaction.states = self.states.clone();
        let chain = self.middlewares.chain::<point::Interaction>();
        let ctx = match Ctx::new(interaction.clone()) {
            Ok(ctx) => ctx,
            // Without a user or a channel there is no context; the handler
            // reports it.
            Err(_) => return onward.run(interaction),
        };
        // It has no route yet, so only the global error handler applies.
        let error_handlers = self.error_handlers(&[]);
        let translator = Translator::new(&interaction.states, &interaction.payload);
        let autocomplete = interaction.core.kind == InteractionType::ApplicationCommandAutocomplete;
        let source = ErrorSource::Interaction {
            core: interaction.core.clone(),
            responder: interaction.responder.clone(),
            states: interaction.states.clone(),
        };
        let responder = interaction.responder;
        let notices = Arc::clone(&self.notices);
        Box::pin(async move {
            let went_on = Arc::new(AtomicBool::new(false));
            let flag = Arc::clone(&went_on);
            let work = chain.run(ctx, move |ctx: Ctx| match take_interaction(ctx) {
                Ok(interaction) => {
                    flag.store(true, Ordering::Relaxed);
                    let work = onward.run(interaction);
                    Box::pin(async move {
                        work.await;
                        Ok(())
                    })
                }
                Err(error) => Box::pin(async move { Err(error) }),
            });
            let result = CatchPanic(work).await.unwrap_or_else(|panic| {
                Err(Error::internal(format!(
                    "an interaction middleware panicked{panic}"
                )))
            });
            // What went on is answered by whoever got it, maybe later.
            let went_on = went_on.load(Ordering::Relaxed);
            let error = match result {
                Ok(()) if went_on => return,
                Ok(()) => {
                    responder.answer_missing(&translator).await;
                    return;
                }
                Err(error) => error,
            };
            crate::observe::handler_error(responder.http(), "middleware", &error);
            log_handler_error(Some("interaction middleware"), &error);
            if went_on {
                return;
            }
            let mut ending = Ending::of(&error);
            if let Some(error) =
                run_error_handlers(&error_handlers, error, &source, &translator).await
                && !autocomplete
            {
                present(&responder, &error, &translator).await;
                ending = ending.presented();
            }
            ending
                .settle_one(&responder, &translator, &notices, "interaction middleware")
                .await;
        })
    }
}

/// How the handler of an interaction ended, which decides what the user is
/// told when nobody answered.
#[derive(Clone, Copy, Debug)]
enum Ending {
    /// It returned `Ok`.
    Fine,
    /// With an error that is nothing to tell: the user did not answer a
    /// wait in time, saw a note already, or cannot be told any more.
    Quiet,
    /// With another error, which an error handler took: it answers, unless
    /// it forgot to.
    Failed,
    /// With another error, which the default presentation told the user.
    Told,
}

impl Ending {
    fn of(error: &Error) -> Self {
        if error.is_shown()
            || matches!(
                error.kind(),
                ErrorKind::InteractionExpired | ErrorKind::WaitTimedOut
            )
        {
            Self::Quiet
        } else {
            Self::Failed
        }
    }

    /// The ending once the default presentation got the error.
    fn presented(self) -> Self {
        match self {
            Self::Failed => Self::Told,
            other => other,
        }
    }

    /// Resolves what is still without an answer once nothing can answer it
    /// any more: the interaction, and the form its handler waited for.
    async fn settle(
        self,
        this_use: &super::one_use::OneUse,
        responder: &Responder,
        translator: &Translator,
        notices: &Notices,
        handler: &str,
    ) {
        match self {
            Self::Fine => {
                if this_use.settle(responder, translator).await {
                    notices.no_answer(handler);
                }
            }
            Self::Quiet => {
                this_use.settle(responder, translator).await;
            }
            Self::Failed | Self::Told => {
                // The note belongs where the user sent the form, if there
                // was one.
                let submission = this_use.unanswered_submission().await;
                let answer = submission.as_ref().unwrap_or(responder);
                self.settle_one(answer, translator, notices, handler).await;
            }
        }
    }

    /// Like [`settle`](Self::settle), for an interaction without a form.
    async fn settle_one(
        self,
        responder: &Responder,
        translator: &Translator,
        notices: &Notices,
        handler: &str,
    ) {
        match self {
            Self::Failed => {
                if responder.answer_failure(translator).await {
                    notices.error_not_answered(handler);
                }
            }
            Self::Fine | Self::Quiet => {
                responder.answer_missing(translator).await;
            }
            Self::Told => {}
        }
    }
}

/// Where the View `interaction` clicks on was opened.
fn view_origin(interaction: &IncomingInteraction) -> Option<Arc<RouteOrigin>> {
    interaction.views.as_ref()?.origin_of(&interaction.core)
}

/// Moves the last of `items` to `place`, in place of what is there.
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
fn replace_with_last<T>(items: &mut Vec<T>, place: Option<usize>) {
    if let Some(place) = place.filter(|place| place + 1 < items.len()) {
        drop(items.swap_remove(place));
    }
}

/// Discord's number for the kind of command `core` invokes.
fn command_type(core: &InteractionCore) -> i64 {
    // discord: interactions/application-commands.mdx, "Application
    // Command Object": the type defaults to 1 (CHAT_INPUT).
    core.command_type.map_or(1, ApplicationCommandType::value)
}

/// Told the error of every interaction whose handler or middleware failed,
/// before the error handlers get it: a shared value of a bot under test, so
/// that `rda-test` can show the error. Not a public API.
#[cfg(feature = "test-util")]
#[doc(hidden)]
pub struct ErrorWatch(Failed);

/// What an [`ErrorWatch`] calls.
#[cfg(feature = "test-util")]
type Failed = Box<dyn Fn(rda_model::id::InteractionId, &Error) + Send + Sync>;

#[cfg(feature = "test-util")]
impl ErrorWatch {
    /// Calls `failed` with the interaction and the error.
    pub fn new(
        failed: impl Fn(rda_model::id::InteractionId, &Error) + Send + Sync + 'static,
    ) -> Self {
        Self(Box::new(failed))
    }
}

#[cfg(feature = "test-util")]
impl fmt::Debug for ErrorWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ErrorWatch")
    }
}

/// Passes `error` along `handlers` until one handles it; the error none
/// handled, for the default presentation.
pub(crate) async fn run_error_handlers(
    handlers: &[Arc<dyn ErrorHandler>],
    mut error: Error,
    source: &ErrorSource,
    translator: &Translator,
) -> Option<Error> {
    #[cfg(feature = "test-util")]
    if let ErrorSource::Interaction { core, states, .. } = source
        && let Some(watch) = states.peek::<ErrorWatch>()
    {
        (watch.0)(core.id, &error);
    }
    for handler in handlers {
        let returned = Arc::new(Mutex::new(None));
        let ctx = ErrorCtx {
            error,
            taken: false,
            returned: Arc::clone(&returned),
            source: source.clone(),
            translator: translator.clone(),
        };
        let outcome = CatchPanic::call(|| handler.call(ctx)).await;
        // The context is gone by now (the handler's future is finished or
        // dropped), so an error it did not hand on is back in `returned`.
        let original = returned
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        error = match (outcome, original) {
            (Ok(Ok(())), _) => return None,
            (Ok(Err(propagated)), None) => propagated,
            (Ok(Err(own)), Some(original)) => {
                tracing::warn!(
                    reference = %original.reference(),
                    error = ?own,
                    "an error handler failed; the error goes to the next one"
                );
                original
            }
            (Err(panic), original) => {
                tracing::error!(
                    reference = original
                        .as_ref()
                        .map(|error| tracing::field::display(error.reference())),
                    "an error handler panicked{panic}; the error goes to the next one"
                );
                original
                    .unwrap_or_else(|| Error::internal(format!("an error handler panicked{panic}")))
            }
        };
    }
    Some(error)
}

/// `work`'s output, or `None` if `deadline` fires first.
pub(crate) async fn before<T>(
    mut work: impl Future<Output = T> + Unpin,
    mut deadline: Sleep,
) -> Option<T> {
    std::future::poll_fn(|cx| {
        if let Poll::Ready(output) = Pin::new(&mut work).poll(cx) {
            return Poll::Ready(Some(output));
        }
        Pin::new(&mut deadline).poll(cx).map(|()| None)
    })
    .await
}

/// The middleware chains of one interaction's route: the global ones
/// first (outermost), then each scope's, the command's last.
struct Chains {
    commands: Chain<point::Command>,
    components: Chain<point::Component>,
    modals: Chain<point::Modal>,
    autocomplete: Chain<point::Autocomplete>,
}

/// Calls `route` for `interaction`, through the middleware of the
/// interaction's kind when there are any: command middleware for
/// commands, component middleware for clicks, modal middleware for
/// submissions and autocomplete middleware for autocomplete requests.
fn invoke(
    route: Arc<Route>,
    interaction: IncomingInteraction,
    chains: &Chains,
) -> BoxFuture<'static, Result> {
    let empty = match interaction.core.kind {
        InteractionType::ApplicationCommand => chains.commands.is_empty(),
        InteractionType::MessageComponent => chains.components.is_empty(),
        InteractionType::ModalSubmit => chains.modals.is_empty(),
        InteractionType::ApplicationCommandAutocomplete => chains.autocomplete.is_empty(),
        _ => true,
    };
    if empty {
        return route.handler.call(interaction);
    }
    let kind = interaction.core.kind;
    let ctx = match Ctx::new(interaction) {
        Ok(ctx) => ctx,
        Err(error) => return Box::pin(async move { Err(error) }),
    };
    match kind {
        // A middleware hands on the context it was given (or a clone), so
        // each still answers the interaction; a failed conversion only
        // stops this use.
        InteractionType::ApplicationCommand => {
            chains
                .commands
                .run(ctx, move |ctx: Ctx| match take_interaction(ctx) {
                    Ok(interaction) => route.handler.call(interaction),
                    Err(error) => Box::pin(async move { Err(error) }),
                })
        }
        InteractionType::MessageComponent => {
            match ComponentCtx::new(ctx) {
                Ok(ctx) => chains.components.run(ctx, move |ctx: ComponentCtx| {
                    match take_interaction(ctx.into_ctx()) {
                        Ok(interaction) => route.handler.call(interaction),
                        Err(error) => Box::pin(async move { Err(error) }),
                    }
                }),
                Err(error) => Box::pin(async move { Err(error) }),
            }
        }
        InteractionType::ModalSubmit => match ModalCtx::new(ctx) {
            Ok(ctx) => chains.modals.run(ctx, move |ctx: ModalCtx| {
                match take_interaction(ctx.into_ctx()) {
                    Ok(interaction) => route.handler.call(interaction),
                    Err(error) => Box::pin(async move { Err(error) }),
                }
            }),
            Err(error) => Box::pin(async move { Err(error) }),
        },
        _ => match AutocompleteCtx::from_command_ctx(ctx) {
            Ok(ctx) => chains.autocomplete.run(ctx, move |ctx: AutocompleteCtx| {
                route.handler.call(ctx.into_interaction())
            }),
            Err(error) => Box::pin(async move { Err(error) }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> Mono {
        Mono::from_nanos(secs * 1_000_000_000)
    }

    #[test]
    fn mapped_definitions_stay_with_their_commands() {
        use super::super::builder::CommandBuilder;
        use super::super::ctx::Ctx;

        struct PrefixOnly;
        impl Command for PrefixOnly {
            fn spec(&self) -> CommandSpec {
                CommandBuilder::slash("whisper", "Tells a secret")
                    .handler(async |_: Ctx| Ok(()))
                    .spec()
            }
            fn is_prefix_only(&self) -> bool {
                true
            }
            fn call(&self, _: IncomingInteraction) -> BoxFuture<'static, Result> {
                Box::pin(async { Ok(()) })
            }
        }

        let roll = CommandBuilder::slash("roll", "Rolls a die").handler(async |_: Ctx| Ok(()));
        let mut router = Router::new(Arc::new(rda_rt::tokio::RealClock::new()))
            .state(Catalog::default())
            .register(PrefixOnly)
            .register(roll);
        let mut mapped = Vec::new();
        router.map_specs(|spec| {
            mapped.push(spec.name().to_owned());
            spec
        });
        mapped.sort();
        assert_eq!(mapped, ["roll", "whisper"], "each once, as help shows both");
        let catalog = router.states.get::<Catalog>().unwrap();
        for listed in catalog.read().iter() {
            assert_eq!(listed.spec.name(), listed.command.spec().name());
        }
    }

    #[test]
    fn the_names_servers_choose_are_no_metric_labels() {
        use super::super::builder::CommandBuilder;
        use super::super::ctx::Ctx;

        let handler = async |_: Ctx| Ok(());
        let router = Router::new(Arc::new(rda_rt::tokio::RealClock::new()))
            .register(CommandBuilder::slash("ban", "Bans").handler(handler))
            .unknown_command(handler);
        let label = |name: &str| {
            let payload = serde_json::json!({
                "id": "1", "application_id": "2", "type": 2, "token": "t", "version": 1,
                "data": {"id": "3", "name": name, "type": 1}
            });
            let raw: rda_model::raw::RawValue = serde_json::from_value(payload).unwrap();
            let (core, _) = InteractionCore::parse(&raw).unwrap();
            router.metric_label(&core)
        };
        assert_eq!(label("ban"), "ban");
        assert_eq!(label("rules-of-server-1"), "unknown");
    }

    #[cfg(feature = "redis-broker")]
    #[test]
    fn the_defer_registry_mirrors_each_routes_automatic_defer() {
        use super::super::builder::{CommandBuilder, GroupBuilder};
        use super::super::command::Defer;
        use super::super::ctx::Ctx;
        use rda_model::interaction::{ApplicationCommandType, InteractionType};
        use rda_redis::broker::claims::{ClaimHolder, InteractionFacts};

        let handler = async |_: Ctx| Ok(());
        let raw = |_: IncomingInteraction| async { Ok(()) };
        let router = Router::new(Arc::new(rda_rt::tokio::RealClock::new()))
            .register(CommandBuilder::slash("stats", "Shows the stats").handler(handler))
            .register(
                CommandBuilder::slash("secret", "Tells a secret")
                    .ephemeral()
                    .handler(handler),
            )
            .register(
                CommandBuilder::slash("form", "Opens a form")
                    .defer(Defer::Off)
                    .handler(handler),
            )
            .register(
                GroupBuilder::new("config", "Changes the settings")
                    .subcommand(CommandBuilder::slash("show", "Shows them").handler(handler))
                    .build(),
            )
            .component("vote:", raw);
        let registry = router.defer_registry(ResponseSettings::new().defer(Defer::Auto));
        let decide = |kind: u8, name: Option<&str>, custom_id: Option<&str>| {
            let mut facts = InteractionFacts::new(InteractionType::from_value(kind.into()));
            facts.command_type = Some(ApplicationCommandType::Chat);
            facts.name = name;
            facts.custom_id = custom_id;
            facts.has_message = kind == 3;
            registry.defer_for(&facts)
        };
        let public = Some(ClaimHolder::deferred(false));
        assert_eq!(decide(2, Some("stats"), None), public);
        assert_eq!(
            decide(2, Some("secret"), None),
            Some(ClaimHolder::deferred(true))
        );
        assert_eq!(decide(2, Some("form"), None), None);
        // A group's subcommands may each set their own.
        assert_eq!(decide(2, Some("config"), None), None);
        assert_eq!(
            decide(3, None, Some("vote:1")),
            Some(ClaimHolder::DeferredUpdate)
        );

        // With the worker's automatic defer off, nothing is deferred.
        let off = router.defer_registry(ResponseSettings::new().defer(Defer::Off));
        let mut facts = InteractionFacts::new(InteractionType::ApplicationCommand);
        facts.name = Some("stats");
        assert_eq!(off.defer_for(&facts), None);
    }

    #[test]
    fn a_breaker_opens_on_the_twentieth_panic_and_closes_after_its_cooldown() {
        let mut breaker = Breaker::default();
        for _ in 1..BREAKER_PANICS {
            assert!(!breaker.record_panic(at(1), "crash"));
        }
        assert!(breaker.label.is_none(), "not labelled before a trip");
        assert!(breaker.record_panic(at(1), "crash"), "the 20th opens it");
        assert!(breaker.is_open(at(30)));
        assert!(!breaker.close_if_over(at(30)), "still cooling down");
        assert!(breaker.close_if_over(at(31)));
        assert!(!breaker.close_if_over(at(32)), "closed once");
        assert_eq!(breaker.label.as_deref(), Some("crash"));
    }

    #[test]
    fn a_breaker_forgets_its_trips_after_a_quiet_hour() {
        let mut breaker = Breaker::default();
        let mut trip = |now: u64| {
            for _ in 0..BREAKER_PANICS {
                breaker.record_panic(at(now), "crash");
            }
            breaker.open_until
        };
        assert_eq!(trip(0), Some(at(30)));
        assert_eq!(trip(100), Some(at(160)), "the second trip doubles it");
        assert_eq!(
            trip(100 + 3600),
            Some(at(100 + 3600 + 30)),
            "an hour later it starts from the shortest cooldown again"
        );
    }

    /// A subscriber that drops everything, to stand for an installed one.
    struct Installed;

    impl tracing::Subscriber for Installed {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            false
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, _: &tracing::Event<'_>) {}
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn stderr_reports_only_stand_in_for_a_missing_subscriber() {
        // No test in this binary installs a global subscriber.
        assert!(!logging_installed());
        tracing::subscriber::with_default(Installed, || assert!(logging_installed()));
    }

    #[test]
    fn a_stderr_report_names_the_handler_the_reference_and_every_cause() {
        let io = std::io::Error::other("connection reset");
        let error = Error::from(io).context("loading the profile");
        let reference = error.reference();
        let text = stderr_report("profile", &reference, &error);
        let mut lines = text.lines();
        assert_eq!(
            lines.next(),
            Some(
                format!(
                    "rda: the handler `profile` failed (ref {reference}): \
                     loading the profile: connection reset"
                )
                .as_str()
            )
        );
        assert_eq!(
            lines.next(),
            Some(format!("  what to do: {}", error.docs_url()).as_str())
        );
        assert!(lines.next().unwrap().contains("rda::telemetry::init()"));
        assert_eq!(lines.next(), None);

        #[derive(Debug)]
        struct Outer(std::io::Error);
        impl fmt::Display for Outer {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("the query failed")
            }
        }
        impl std::error::Error for Outer {
            fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
                Some(&self.0)
            }
        }
        let error = Error::from(Outer(std::io::Error::other("timed out")));
        let text = stderr_report("stats", &error.reference(), &error);
        assert!(
            text.contains("): the query failed\n  caused by: timed out\n  what to do: "),
            "{text}"
        );
    }

    #[test]
    #[cfg(feature = "gateway")]
    fn circuits_list_the_handlers_whose_breaker_opened() {
        async fn crash(_: IncomingInteraction) -> Result {
            Ok(())
        }
        let clock: Arc<dyn Clock> = Arc::new(rda_rt::test::TestClock::new(
            rda_base::time::Wall::from_unix_millis(0),
        ));
        let router = Router::new(clock)
            .command("crash", crash)
            .command("fine", crash)
            .component("vote:", crash);
        assert!(router.circuits(at(0)).is_empty());
        let route = router.commands.get(&(None, "crash".to_owned())).unwrap();
        for _ in 0..BREAKER_PANICS {
            let _ = route.breakers.record_panic("", at(1), "crash");
        }
        assert_eq!(router.circuits(at(2)), [("crash".to_owned(), true)]);
        // Closed again, but still listed, so the gauge goes back to 0.
        assert_eq!(router.circuits(at(60)), [("crash".to_owned(), false)]);
    }
}
