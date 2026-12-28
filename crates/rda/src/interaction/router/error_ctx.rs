//! What an error handler gets, and what becomes of an error without one.

use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_http::builders::Reply;
use rda_model::id::{ChannelId, GuildId, UserId};

use super::super::ctx::{Ctx, GUILD_ONLY, States};
use super::super::notices::{self};
use super::super::reply::{ReplyBuilder, ReplyKind};
use super::super::responder::ResponseError;
use super::super::{InteractionCore, Responder, ResponseState};
use crate::error::{Error, ErrorKind, Result};
use crate::texts::{self, Translator};
use crate::unwind::CatchPanic;

/// What an error handler gets: the error, the use it happened for (an
/// interaction, or a message that invoked a prefix command) and a way to
/// answer.
///
/// The error handlers of a command, its groups, its plugin and the bot
/// form a chain (see [`scope`](crate::interaction::scope)). An error handler ends the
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
    pub fn state<T: MaybeSend + MaybeSync + 'static>(
        &self,
    ) -> Result<crate::interaction::ctx::State<T>> {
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
    /// [`ReplyHandle`](crate::interaction::ReplyHandle) to the sent message, as for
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
                crate::interaction::prefix::present(ctx, &self.error).await;
            }
        }
    }

    /// Hands the error to the next error handler of the chain (see
    /// [`scope`](crate::interaction::scope)), or to the default presentation after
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
pub(super) fn stderr_report(handler: &str, reference: &str, error: &Error) -> String {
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

/// Told the error of every interaction whose handler or middleware failed,
/// before the error handlers get it: a shared value of a bot under test, so
/// that `rda-test` can show the error. Not a public API.
#[cfg(feature = "test-util")]
#[doc(hidden)]
pub struct ErrorWatch(Failed);

/// What an [`ErrorWatch`] calls.
#[cfg(feature = "test-util")]
pub(super) type Failed = Box<dyn Fn(rda_model::id::InteractionId, &Error) + Send + Sync>;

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
