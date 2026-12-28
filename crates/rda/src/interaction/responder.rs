//! [`Responder`]: answers one interaction, in whatever state it is in.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::sync::{Cancellation, Mutex, OwnedMutexGuard, TaskTracker, oneshot};
use rda_base::time::{Clock, Mono};
use rda_http::api::{
    AutocompleteInteractionCallbackRequest, CreateMessageInteractionCallbackData,
    CreateMessageInteractionCallbackRequest, LaunchActivityInteractionCallbackRequest,
    ModalInteractionCallbackRequest, UpdateMessageInteractionCallbackRequest,
};
use rda_http::builders::modal::Form;
use rda_http::builders::upload::Upload;
use rda_http::builders::{Reply, ValidationError};
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::interaction::InteractionResponse;
use rda_model::id::{ApplicationId, InteractionId, MessageId};
use rda_model::interaction::{
    InteractionCallback, InteractionCallbackResource, InteractionCallbackType,
};
use rda_model::message::{Message, MessageFlags};

use super::reply::ReplyHandle;
use crate::middleware::{Chain, OutgoingKind, point};

// discord: developers/interactions/receiving-and-responding.mdx, "Responding
// to an Interaction": the initial response is due within 3 s of receipt and
// the token works for 15 minutes.
/// When an interaction that has not been answered is deferred, counted from
/// its receipt: half a second before Discord's three-second limit.
pub const AUTO_DEFER_AFTER: Duration = Duration::from_millis(2500);

/// The shortest wait before an automatic defer, however old the
/// interaction already was when it arrived: enough for a handler that
/// answers at once to win, so a fast answer is never replaced by a
/// "thinking..." placeholder.
pub const MIN_AUTO_DEFER_AFTER: Duration = Duration::from_millis(50);

/// How long after receipt an unanswered interaction that was already
/// `age_at_receipt` old on arrival is deferred:
/// [`AUTO_DEFER_AFTER`] minus that age, but at least
/// [`MIN_AUTO_DEFER_AFTER`]. With an unknown age (`None`) the plain
/// [`AUTO_DEFER_AFTER`] applies.
///
/// ```
/// use rda::interaction::auto_defer_after;
/// use std::time::Duration;
///
/// assert_eq!(auto_defer_after(None), Duration::from_millis(2500));
/// assert_eq!(auto_defer_after(Some(Duration::from_millis(1000))), Duration::from_millis(1500));
/// assert_eq!(auto_defer_after(Some(Duration::from_secs(3))), Duration::from_millis(50));
/// ```
pub fn auto_defer_after(age_at_receipt: Option<Duration>) -> Duration {
    match age_at_receipt {
        Some(age) => AUTO_DEFER_AFTER
            .saturating_sub(age)
            .max(MIN_AUTO_DEFER_AFTER),
        None => AUTO_DEFER_AFTER,
    }
}

/// How long after receipt a failed initial response may be sent again.
const RETRY_BUDGET: Duration = Duration::from_millis(2800);

/// The wait before an initial response that never left is tried again.
const RECONNECT_WAIT: Duration = Duration::from_millis(200);

/// What the user sees when a handler fails without answering.
const FAILURE_TEXT: &str = "Something went wrong while handling this.";
const NO_RESPONSE_TEXT: &str = "Done, but there was nothing to show.";

/// How long an interaction token works.
const TOKEN_LIFETIME: Duration = Duration::from_secs(15 * 60);

use rda_http::error::codes::{
    INTERACTION_ALREADY_ACKNOWLEDGED as ALREADY_ACKNOWLEDGED, UNKNOWN_INTERACTION,
};

/// What kind of interaction a [`Responder`] answers; it decides which
/// responses are allowed.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum InteractionKind {
    /// A slash command or a context menu command.
    Command,
    /// A button or select menu.
    Component,
    /// A submitted modal.
    ModalSubmit,
    /// An autocomplete request: it can only be answered with choices.
    Autocomplete,
}

/// Where a [`Responder`] stands.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResponseState {
    /// Nothing was sent yet.
    Pending,
    /// Answered with a message.
    Replied {
        /// Whether the message is ephemeral.
        ephemeral: bool,
    },
    /// Deferred with a "thinking…" placeholder message.
    Deferred {
        /// Whether the placeholder is ephemeral.
        ephemeral: bool,
        /// Whether the placeholder was filled in already.
        filled: bool,
    },
    /// Deferred without a placeholder; the component's message can still
    /// be updated.
    DeferredUpdate,
    /// The component's message was updated.
    Updated,
    /// Answered with a modal.
    Modal,
    /// Answered with autocomplete choices.
    Autocomplete,
    /// Answered by launching the app's Activity.
    ActivityLaunched,
    /// The interaction expired: Discord no longer accepts anything for it.
    Expired,
}

/// Refuses an update of the clicked message by a handler that owes the user a
/// new one.
const NO_UPDATE_YET: ResponseError = ResponseError::InvalidResponse(
    "this handler defers with a new message (`defer = reply`, or `ctx.defer()`), so it has to \
     send that message before it can update the clicked one; to update the clicked one instead, \
     leave `defer = reply` out",
);

impl ResponseState {
    fn is_pending(self) -> bool {
        self == Self::Pending
    }
}

/// What went wrong with the first answer to an interaction, for the notice
/// the router logs (see [`notices`](super::notices)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Trouble {
    /// Discord no longer accepted it.
    Late {
        /// How long after the interaction arrived it was given up.
        after: Duration,
    },
    /// Someone else had answered: another process, or a request of the
    /// bot's own code past the responder.
    AnsweredElsewhere,
}

/// Why a [`Responder`] call failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum ResponseError {
    /// The response is not possible for this interaction or in its state,
    /// such as an update for a slash command.
    InvalidResponse(&'static str),
    /// A modal can only be the first response, and something was already
    /// sent (possibly the automatic defer). Open the modal as the first
    /// thing the handler does.
    #[non_exhaustive]
    ModalTooLate {
        /// How long after receipt the modal was requested.
        elapsed: Duration,
    },
    /// The interaction expired: its first response came too late, or its
    /// token is older than 15 minutes. Nothing can be shown to the user.
    Expired,
    /// A [`ReplyHandle`] was used after the interaction token expired (15
    /// minutes after the interaction arrived), and its message cannot be
    /// reached with the bot token instead: it is ephemeral, or its ID and
    /// channel were never returned. Change a reply within 15 minutes, or
    /// send a new message to the channel instead.
    TokenExpired,
    /// The message breaks one of Discord's limits; nothing was sent.
    Invalid(ValidationError),
    /// The request failed.
    Http(HttpError),
    /// The client is shutting down.
    Shutdown,
    /// An [outgoing middleware](crate::middleware::outgoing) returned this
    /// error (or panicked) instead of passing the message on; nothing was
    /// sent. Converted into an [`Error`](crate::Error) with `?`, it is
    /// this error again, so a user error stays one.
    Rejected(Box<crate::Error>),
}

impl fmt::Display for ResponseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidResponse(why) => write!(f, "invalid interaction response: {why}"),
            Self::ModalTooLate { elapsed } => write!(
                f,
                "a modal must be the first response, but the interaction was already \
                 answered {elapsed:?} after it arrived; open the modal first"
            ),
            Self::Expired => f.write_str("the interaction expired; nothing can be sent for it"),
            Self::TokenExpired => f.write_str(
                "the interaction token expired 15 minutes after the interaction arrived, and \
                 this reply cannot be reached with the bot token (it is ephemeral, or its \
                 message was never returned); change replies within 15 minutes, or send a new \
                 message to the channel instead",
            ),
            Self::Invalid(error) => write!(f, "the message is not valid: {error}"),
            Self::Http(error) => write!(f, "sending the interaction response failed: {error}"),
            Self::Shutdown => f.write_str("the client is shutting down"),
            Self::Rejected(error) => {
                write!(f, "an outgoing middleware stopped the message: {error}")
            }
        }
    }
}

impl std::error::Error for ResponseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Http(error) => Some(error),
            Self::Invalid(error) => Some(error),
            _ => None,
        }
    }
}

/// The identity of the interaction a [`Responder`] answers.
///
/// Its `Debug` output leaves the token out: the token lets anyone answer
/// the interaction for 15 minutes.
#[derive(Clone)]
#[non_exhaustive]
pub struct InteractionTarget {
    /// The interaction's ID.
    pub id: InteractionId,
    /// The ID of the application it belongs to.
    pub application_id: ApplicationId,
    /// The interaction token.
    pub token: String,
    /// Its kind.
    pub kind: InteractionKind,
    /// The message a component (or a modal opened from one) is on.
    pub source_message: Option<MessageId>,
    /// When it was received; its deadlines count from here.
    pub received_at: Mono,
    /// How old it already was when it arrived, by Discord's clock and
    /// corrected for clock skew (see
    /// [`ClockSkewTracker`](crate::skew::ClockSkewTracker)); `None` when
    /// that is unknown. The automatic defer comes that much earlier (see
    /// [`auto_defer_after`]).
    pub age_at_receipt: Option<Duration>,
}

impl std::fmt::Debug for InteractionTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InteractionTarget")
            .field("id", &self.id)
            .field("application_id", &self.application_id)
            .field("token", &format_args!("<redacted>"))
            .field("kind", &self.kind)
            .field("source_message", &self.source_message)
            .field("received_at", &self.received_at)
            .field("age_at_receipt", &self.age_at_receipt)
            .finish()
    }
}

impl InteractionTarget {
    /// A target with no source message.
    pub fn new(
        id: InteractionId,
        application_id: ApplicationId,
        token: impl Into<String>,
        kind: InteractionKind,
        received_at: Mono,
    ) -> Self {
        Self {
            id,
            application_id,
            token: token.into(),
            kind,
            source_message: None,
            received_at,
            age_at_receipt: None,
        }
    }

    /// Sets how old the interaction already was when it arrived (see
    /// [`age_at_receipt`](Self::age_at_receipt)).
    #[must_use]
    pub fn age_at_receipt(mut self, age: Duration) -> Self {
        self.age_at_receipt = Some(age);
        self
    }

    /// Sets the message the component, or the modal's component, is on.
    #[must_use]
    pub fn source_message(mut self, message: MessageId) -> Self {
        self.source_message = Some(message);
        self
    }
}

/// Answers one interaction. Cloning gives another handle to the same
/// responder.
///
/// Every call works out from the current state what to send, under one
/// lock, so concurrent calls (a handler and the automatic defer) never send
/// two initial responses: the second waits for the first and then goes the
/// follow-up way. In short:
///
/// | State | [`reply`](Self::reply) | [`followup`](Self::followup) | [`update`](Self::update) |
/// |---|---|---|---|
/// | pending | initial message | initial message | updates the component's message |
/// | deferred, placeholder not filled | fills the placeholder, which stays private if it was; an ephemeral reply deletes a public one and follows up | new message | error |
/// | deferred update | new message | new message | edits the component's message |
/// | answered | new message | new message | edits the component's message by ID |
///
/// The initial response runs in a task of its own, so it completes, and the
/// state stays right, even if the handler that sent it is cancelled.
/// Discord's "already acknowledged" error counts as success. An initial
/// response whose outcome is unknown (a server error or a dropped
/// connection) is sent once more if the interaction is less than 2.8 s old
/// (counted from receipt, plus its
/// [`age_at_receipt`](InteractionTarget::age_at_receipt) when known);
/// otherwise it is taken as sent.
///
/// For an interaction received over HTTP (see
/// [`http_mode`]) the initial response is not a REST
/// callback: it becomes the body of the HTTP response to Discord's request,
/// and Discord does not return the message it creates, so the
/// [`ReplyHandle`] of the first `reply` has no message yet
/// ([`ReplyHandle::message`] fetches it). Every later call works exactly
/// as above, over REST with the interaction token.
///
#[cfg_attr(feature = "http-mode", doc = "[`http_mode`]: crate::http_mode")]
#[cfg_attr(not(feature = "http-mode"), doc = "[`http_mode`]: crate#feature-flags")]
#[derive(Clone)]
pub struct Responder {
    inner: Arc<Inner>,
}

struct Inner {
    http: Http,
    target: InteractionTarget,
    clock: Arc<dyn Clock>,
    tracker: TaskTracker,
    state: Arc<Mutex<ResponseState>>,
    /// Cancelled once the state left `Pending`, so an armed automatic
    /// defer stops waiting; a child of the tracker's cancellation, so the
    /// tracker's shutdown cancels it too.
    answered: Cancellation,
    ephemeral: std::sync::atomic::AtomicBool,
    /// Whether the automatic defer is armed.
    armed: std::sync::atomic::AtomicBool,
    /// Whether the automatic defer of a click shows a new message, so its
    /// answer is one.
    defers_message: std::sync::atomic::AtomicBool,
    /// Whether the placeholder of the automatic defer is ephemeral.
    ephemeral_defer: std::sync::atomic::AtomicBool,
    /// Whether a message was sent after the initial response.
    followed_up: std::sync::atomic::AtomicBool,
    /// Whether the placeholder was deleted for an answer that could not be
    /// sent, so the next one is a message of its own.
    placeholder_gone: std::sync::atomic::AtomicBool,
    /// What the updates of the component's message set so far.
    updated: std::sync::OnceLock<Updated>,
    /// The outgoing middleware, set by the router; unset when there are
    /// none.
    outgoing: std::sync::OnceLock<Chain<point::Outgoing>>,
    /// The outgoing middleware of the handler whose wait took the
    /// interaction, in place of `outgoing`.
    taker_outgoing: std::sync::OnceLock<Chain<point::Outgoing>>,
    /// How the initial response travels.
    path: std::sync::Mutex<InitialPath>,
    /// What went wrong with the initial response, if anything did.
    trouble: std::sync::OnceLock<Trouble>,
    /// Set for an interaction the program made itself: its requests are
    /// answered by the program for as long as something can answer it.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    local: std::sync::OnceLock<rda_http::local::LocalToken>,
    /// The claim to take before the initial response, on a worker whose
    /// gateway proxy may defer interactions itself; unset otherwise.
    #[cfg(feature = "redis-broker")]
    claim: std::sync::OnceLock<ClaimHook>,
    /// Whether the claim was asked for already: it is taken once.
    #[cfg(feature = "redis-broker")]
    claimed: std::sync::atomic::AtomicBool,
}

/// What the updates of a component's message set.
#[derive(Debug, Default)]
struct Updated {
    components: std::sync::atomic::AtomicBool,
}

/// Who answered an interaction first, when a worker lost its claim.
#[cfg(feature = "redis-broker")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClaimedBy {
    /// A worker (this one before a restart, or another one, for a
    /// redelivered interaction).
    Worker,
    /// The gateway proxy, with a "thinking..." placeholder.
    Deferred { ephemeral: bool },
    /// The gateway proxy, with a deferred update of the component's
    /// message.
    DeferredUpdate,
}

/// What taking an interaction's claim found.
#[cfg(feature = "redis-broker")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Claim {
    /// This worker sends the initial response: it took the claim, or the
    /// claim could not be taken.
    Won,
    /// Answered first by someone else.
    Lost(ClaimedBy),
    /// The gateway proxy holds the claim and its defer is still on its
    /// way: the claim is confirmed once Discord accepted it, or released
    /// (and then free to take) when it failed.
    Sending(ClaimedBy),
}

/// Takes an interaction's claim. Called again to see whether a claim
/// being sent settled: once it was released, the call takes it.
#[cfg(feature = "redis-broker")]
pub(crate) type ClaimHook =
    Arc<dyn Fn(InteractionId) -> rda_base::rt::BoxFuture<'static, Claim> + Send + Sync>;

/// How long a worker waits for its claim before it answers anyway.
#[cfg(feature = "redis-broker")]
const CLAIM_WAIT: Duration = Duration::from_millis(500);

/// How long a worker waits at most for a proxy's defer that is still on
/// its way to be confirmed or released. The proxy sends no defer later
/// than 2.8 s after an interaction was published, and Discord refuses
/// any initial response after 3 s, so a claim still being sent this long
/// after the worker first saw it belongs to a proxy that could not
/// confirm it: the defer is then taken as sent.
#[cfg(feature = "redis-broker")]
const SENDING_WAIT: Duration = Duration::from_secs(3);

/// How often a worker looks again at a claim being sent.
#[cfg(feature = "redis-broker")]
const SENDING_POLL: Duration = Duration::from_millis(50);

/// How a [`Responder`] delivers the initial response.
enum InitialPath {
    /// `POST /interactions/{id}/{token}/callback`: the interaction came
    /// over the gateway.
    RestCallback,
    /// The body of the HTTP response to the request that carried the
    /// interaction: the HTTP endpoint waits on the receiving end. `None`
    /// once the response was handed over.
    HttpBody(Option<oneshot::Sender<InitialResponse>>),
}

/// An initial response to be written as an HTTP response body by an
/// endpoint that receives interactions over HTTP.
#[derive(Debug)]
#[cfg_attr(not(feature = "http-mode"), allow(dead_code))]
pub(crate) struct InitialResponse {
    /// The callback object.
    pub(crate) body: InteractionResponse,
    /// The files sent with it; they make the body `multipart/form-data`.
    pub(crate) files: Vec<Upload>,
    /// Sent by the endpoint once the response was delivered as the HTTP
    /// response body: by the built-in server after it wrote the response
    /// to the connection, by an `InteractionHandler` (an external server,
    /// a Cloudflare Worker) when it hands the encoded response over, as
    /// those cannot report their writes. Dropped without sending when it
    /// never will be (the body could not be encoded, the request went
    /// away, or the built-in server failed to write it): the responder
    /// then takes the interaction as expired. The responder holds its lock
    /// until then, so later answers over REST are sent after the body was
    /// delivered.
    pub(crate) ack: oneshot::Sender<()>,
}

impl fmt::Debug for Responder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Responder")
            .field("id", &self.inner.target.id)
            .field("kind", &self.inner.target.kind)
            .finish_non_exhaustive()
    }
}

impl Responder {
    /// The REST client it sends with.
    pub(crate) fn http(&self) -> &Http {
        &self.inner.http
    }

    /// The clock its deadlines are counted on.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn clock(&self) -> &dyn Clock {
        &*self.inner.clock
    }

    /// What went wrong with the first answer, if anything did.
    pub(crate) fn trouble(&self) -> Option<Trouble> {
        self.inner.trouble.get().copied()
    }

    /// The tracker its tasks run in: the worker's.
    pub(crate) fn tracker(&self) -> &TaskTracker {
        &self.inner.tracker
    }

    /// A responder for `target`, sending with `http`. Initial responses run
    /// in tasks of `tracker`.
    pub fn new(
        http: Http,
        target: InteractionTarget,
        clock: Arc<dyn Clock>,
        tracker: TaskTracker,
    ) -> Self {
        let answered = tracker.cancellation().child();
        Self {
            inner: Arc::new(Inner {
                http,
                target,
                clock,
                tracker,
                state: Arc::new(Mutex::new(ResponseState::Pending)),
                answered,
                ephemeral: std::sync::atomic::AtomicBool::new(false),
                armed: std::sync::atomic::AtomicBool::new(false),
                defers_message: std::sync::atomic::AtomicBool::new(false),
                ephemeral_defer: std::sync::atomic::AtomicBool::new(false),
                followed_up: std::sync::atomic::AtomicBool::new(false),
                placeholder_gone: std::sync::atomic::AtomicBool::new(false),
                updated: std::sync::OnceLock::new(),
                outgoing: std::sync::OnceLock::new(),
                taker_outgoing: std::sync::OnceLock::new(),
                path: std::sync::Mutex::new(InitialPath::RestCallback),
                trouble: std::sync::OnceLock::new(),
                #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
                local: std::sync::OnceLock::new(),
                #[cfg(feature = "redis-broker")]
                claim: std::sync::OnceLock::new(),
                #[cfg(feature = "redis-broker")]
                claimed: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    /// Keeps the interaction's token `token` local until the last clone of
    /// this responder is dropped.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn keep_local(&self, token: rda_http::local::LocalToken) {
        let _ = self.inner.local.set(token);
    }

    /// Whether the program made the interaction itself.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn is_local(&self) -> bool {
        self.inner.local.get().is_some()
    }

    /// Makes the initial response travel as the body of the HTTP response
    /// to the request that carried the interaction, instead of as a REST
    /// callback; the endpoint receives it from the returned channel. Every
    /// later response still goes over REST with the interaction token.
    ///
    /// Call it before anything is sent. The initial response completes
    /// when the endpoint sends its [`ack`](InitialResponse::ack). If the
    /// receiver is dropped before the initial response is ready, or the
    /// endpoint drops the response without acknowledging it, that
    /// response fails with [`ResponseError::Expired`]: Discord can no
    /// longer get it.
    pub(crate) fn initial_in_http_body(&self) -> oneshot::Receiver<InitialResponse> {
        let (sender, receiver) = oneshot::channel();
        *self
            .inner
            .path
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            InitialPath::HttpBody(Some(sender));
        receiver
    }

    /// Makes [`reply`](Self::reply) and [`followup`](Self::followup) send
    /// ephemeral messages (seen only by the user) by default. Set by the
    /// router for commands marked `ephemeral`.
    pub fn set_ephemeral_by_default(&self, ephemeral: bool) {
        self.inner
            .ephemeral
            .store(ephemeral, std::sync::atomic::Ordering::Relaxed);
    }

    /// Whether messages are ephemeral by default (see
    /// [`set_ephemeral_by_default`](Self::set_ephemeral_by_default)).
    pub fn is_ephemeral_by_default(&self) -> bool {
        self.inner
            .ephemeral
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Passes every later message through `chain`. Only the first call
    /// counts.
    pub(crate) fn set_outgoing(&self, chain: Chain<point::Outgoing>) {
        let _ = self.inner.outgoing.set(chain);
    }

    /// The outgoing middleware its messages pass, if any; the message
    /// helpers called with an interaction context use it too.
    pub(crate) fn outgoing_chain(&self) -> Option<&Chain<point::Outgoing>> {
        self.inner
            .taker_outgoing
            .get()
            .or_else(|| self.inner.outgoing.get())
    }

    /// Makes it answer like the handler whose wait took the interaction:
    /// ephemerally by default if `ephemeral`, also in the automatic defer,
    /// and through its outgoing middleware.
    #[cfg(feature = "gateway")]
    pub(crate) fn belong_to(&self, ephemeral: bool, outgoing: Option<&Chain<point::Outgoing>>) {
        self.set_ephemeral_by_default(ephemeral);
        self.inner
            .ephemeral_defer
            .store(ephemeral, std::sync::atomic::Ordering::Relaxed);
        if let Some(chain) = outgoing {
            let _ = self.inner.taker_outgoing.set(chain.clone());
        }
    }

    /// `reply` as the outgoing middleware leave it, for a send of `kind`.
    /// Runs before the state is locked: no lock is held while user code
    /// runs.
    async fn outgoing(&self, kind: OutgoingKind, reply: Reply) -> Result<Reply, ResponseError> {
        let Some(chain) = self.outgoing_chain() else {
            return Ok(reply);
        };
        chain
            .transform(kind, reply)
            .await
            .map_err(|error| ResponseError::Rejected(Box::new(error)))
    }

    fn with_default(&self, reply: Reply) -> Reply {
        if self.is_ephemeral_by_default() && !reply.is_ephemeral() {
            reply.ephemeral()
        } else {
            reply
        }
    }

    /// The current state. It may change right after this returns.
    pub async fn state(&self) -> ResponseState {
        *self.inner.state.lock().await
    }

    /// Answers with `reply` the way the state allows (see the
    /// [type docs](Self)). Returns a [`ReplyHandle`] to the message sent or
    /// filled in, to edit, delete or fetch it later.
    ///
    /// Files attached to `reply` ([`Reply::file`]) are sent with it in every
    /// state. When the reply fills in a deferred placeholder they become
    /// the message's attachments.
    ///
    /// # Errors
    ///
    /// [`ResponseError::Invalid`] when `reply` breaks one of Discord's
    /// limits, [`ResponseError::InvalidResponse`] for an autocomplete
    /// interaction, [`ResponseError::Expired`] when the interaction expired,
    /// [`ResponseError::Rejected`] when an outgoing middleware stopped the
    /// message, and [`ResponseError::Http`] when a request fails.
    pub async fn reply(&self, reply: Reply) -> Result<ReplyHandle, ResponseError> {
        if self.inner.target.kind == InteractionKind::Autocomplete {
            return Err(ResponseError::InvalidResponse(
                "an autocomplete interaction can only be answered with choices",
            ));
        }
        let mut reply = self
            .outgoing(OutgoingKind::InteractionResponse, self.with_default(reply))
            .await?;
        reply
            .validate_response_for(self.http())
            .map_err(ResponseError::Invalid)?;
        let files = reply.take_files();
        let wanted = reply.is_ephemeral();
        let mut state = self.lock().await?;
        match *state {
            ResponseState::Pending => {
                let message = self.send_message(state, reply, files).await?;
                Ok(ReplyHandle::original(self.clone(), wanted, message))
            }
            ResponseState::Autocomplete => Err(ResponseError::InvalidResponse(
                "an autocomplete interaction can only be answered with choices",
            )),
            ResponseState::Deferred {
                ephemeral,
                filled: false,
            } => {
                let http = &self.inner.http;
                let (application, token) = self.credentials()?;
                // Marked filled only once the placeholder is gone or filled:
                // after a failed request it still waits, so a retry fills it
                // and a failure note can still be shown.
                let filled = ResponseState::Deferred {
                    ephemeral,
                    filled: true,
                };
                let gone = &self.inner.placeholder_gone;
                if gone.load(std::sync::atomic::Ordering::Relaxed) {
                    let message = self.send_followup(reply, &files).await?;
                    *state = filled;
                    return Ok(ReplyHandle::webhook(self.clone(), wanted, message));
                }
                // A private placeholder stays private, whatever the reply says:
                // the handler promised it, and an answer meant for one user
                // must not become public.
                if ephemeral || !wanted {
                    // Discord takes a poll only for a placeholder, which it
                    // may no longer be the second time.
                    let repeatable = !reply.has_poll();
                    let message = http
                        .api()
                        .update_original_interaction_response(application, token, reply.into())
                        .idempotent_if(repeatable)
                        .files(&files)
                        .await
                        .map_err(ResponseError::Http)?;
                    *state = filled;
                    return Ok(ReplyHandle::original(
                        self.clone(),
                        ephemeral,
                        Some(message),
                    ));
                }
                // A public placeholder cannot become ephemeral: remove it and
                // send the reply as a new message.
                http.api()
                    .delete_original_interaction_response(application, token)
                    .await
                    .map_err(ResponseError::Http)?;
                gone.store(true, std::sync::atomic::Ordering::Relaxed);
                // Until it is sent the user has no answer, and may get the
                // note about a failed handler.
                let message = self.send_followup(reply, &files).await?;
                *state = filled;
                Ok(ReplyHandle::webhook(self.clone(), wanted, message))
            }
            _ => {
                let message = self.send_followup(reply, &files).await?;
                Ok(ReplyHandle::webhook(self.clone(), wanted, message))
            }
        }
    }

    /// Sends `reply` as a new message; as the initial response if nothing
    /// was sent yet.
    ///
    /// Right after a defer, Discord uses the first followup to fill in the
    /// placeholder, which keeps the defer's visibility.
    ///
    /// # Errors
    ///
    /// As for [`reply`](Self::reply).
    pub async fn followup(&self, reply: Reply) -> Result<ReplyHandle, ResponseError> {
        let mut reply = self
            .outgoing(OutgoingKind::InteractionResponse, self.with_default(reply))
            .await?;
        reply
            .validate_response_for(self.http())
            .map_err(ResponseError::Invalid)?;
        let files = reply.take_files();
        let wanted = reply.is_ephemeral();
        let mut state = self.lock().await?;
        match *state {
            ResponseState::Pending => {
                let message = self.send_message(state, reply, files).await?;
                Ok(ReplyHandle::original(self.clone(), wanted, message))
            }
            ResponseState::Autocomplete => Err(ResponseError::InvalidResponse(
                "an autocomplete interaction can only be answered with choices",
            )),
            ResponseState::Deferred { ephemeral, filled } => {
                let message = self.send_followup(reply, &files).await?;
                // Only a sent followup fills the placeholder.
                *state = ResponseState::Deferred {
                    ephemeral,
                    filled: true,
                };
                // discord: developers/interactions/receiving-and-responding.mdx,
                // "Create Followup Message": right after a deferred response
                // the followup edits the placeholder and keeps its
                // visibility.
                let gone = &self.inner.placeholder_gone;
                let edits = !filled && !gone.load(std::sync::atomic::Ordering::Relaxed);
                let ephemeral = if edits { ephemeral } else { wanted };
                Ok(ReplyHandle::webhook(self.clone(), ephemeral, message))
            }
            _ => {
                let message = self.send_followup(reply, &files).await?;
                Ok(ReplyHandle::webhook(self.clone(), wanted, message))
            }
        }
    }

    /// Changes the message the component is on (or, for a submitted modal,
    /// the message of the component that opened it).
    ///
    /// Files attached to `reply` ([`Reply::file`]) replace the message's
    /// attachments; without files the attachments are kept.
    ///
    /// A handler that defers with a new message
    /// ([`Defer::Reply`](super::command::Defer::Reply), or
    /// [`defer`](Self::defer)) has to send that message first. An update
    /// before it is an error, whether the handler deferred already or not, so
    /// it fails in the first test and not only when the handler is slow once.
    ///
    /// # Errors
    ///
    /// [`ResponseError::InvalidResponse`] for an interaction without a
    /// source message, and before the new message was sent as described
    /// above; otherwise as for [`reply`](Self::reply).
    pub async fn update(&self, reply: Reply) -> Result<ReplyHandle, ResponseError> {
        let components = reply.sets_components();
        let sent = self.send_update(reply).await?;
        let updated = self.inner.updated.get_or_init(Updated::default);
        if components {
            updated
                .components
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(sent)
    }

    /// Whether the component's message was updated through this responder,
    /// and if so, whether an update set its components.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn updated(&self) -> Option<bool> {
        let updated = self.inner.updated.get()?;
        Some(
            updated
                .components
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    async fn send_update(&self, reply: Reply) -> Result<ReplyHandle, ResponseError> {
        let mut reply = self
            .outgoing(OutgoingKind::InteractionUpdate, reply)
            .await?;
        reply
            .validate_edit_for(self.http())
            .map_err(ResponseError::Invalid)?;
        let files = reply.take_files();
        let Some(source) = self.inner.target.source_message else {
            return Err(ResponseError::InvalidResponse(
                "only a component, or a modal opened from one, has a message to update",
            ));
        };
        let mut state = self.lock().await?;
        let answers_with_message = self
            .inner
            .defers_message
            .load(std::sync::atomic::Ordering::Relaxed);
        match *state {
            ResponseState::Pending if answers_with_message => Err(NO_UPDATE_YET),
            ResponseState::Pending => {
                let data = reply.into();
                let body = UpdateMessageInteractionCallbackRequest::new(
                    InteractionCallbackType::UpdateMessage,
                )
                .data(data);
                let message = self
                    .send_initial(state, body.into(), ResponseState::Updated, true, files)
                    .await?;
                Ok(ReplyHandle::original(self.clone(), false, message))
            }
            ResponseState::Deferred { filled: false, .. } => Err(NO_UPDATE_YET),
            ResponseState::DeferredUpdate | ResponseState::Updated => {
                let (application, token) = self.credentials()?;
                *state = ResponseState::Updated;
                let message = self
                    .inner
                    .http
                    .api()
                    .update_original_interaction_response(application, token, reply.into())
                    .idempotent()
                    .files(&files)
                    .await
                    .map_err(ResponseError::Http)?;
                Ok(ReplyHandle::original(self.clone(), false, Some(message)))
            }
            _ => {
                // `@original` is now the response; edit the source by ID.
                let (application, token) = self.credentials()?;
                let message = self
                    .inner
                    .http
                    .api()
                    .update_followup_message(application, token, source, reply.into())
                    .idempotent()
                    .files(&files)
                    .await
                    .map_err(ResponseError::Http)?;
                Ok(ReplyHandle::webhook_id(self.clone(), source, Some(message)))
            }
        }
    }

    /// Defers with a "thinking…" placeholder, ephemeral if `ephemeral`. Does
    /// nothing if something was sent already.
    ///
    /// # Errors
    ///
    /// [`ResponseError::InvalidResponse`] for an autocomplete interaction;
    /// otherwise as for [`reply`](Self::reply).
    pub async fn defer(&self, ephemeral: bool) -> Result<(), ResponseError> {
        let state = self.lock().await?;
        if !state.is_pending() {
            return Ok(());
        }
        self.defer_message(state, ephemeral).await
    }

    /// Defers without a placeholder, keeping the component's message
    /// updatable. Does nothing if something was sent already.
    ///
    /// # Errors
    ///
    /// [`ResponseError::InvalidResponse`] for an interaction without a
    /// source message; otherwise as for [`reply`](Self::reply).
    pub async fn defer_update(&self) -> Result<(), ResponseError> {
        if self.inner.target.source_message.is_none() {
            return Err(ResponseError::InvalidResponse(
                "only a component, or a modal opened from one, can defer an update",
            ));
        }
        let state = self.lock().await?;
        if !state.is_pending() {
            return Ok(());
        }
        let body = CreateMessageInteractionCallbackRequest::new(
            InteractionCallbackType::DeferredUpdateMessage,
        );
        self.send_initial(
            state,
            body.into(),
            ResponseState::DeferredUpdate,
            false,
            Vec::new(),
        )
        .await
        .map(drop)
    }

    /// Answers with a modal.
    ///
    /// # Errors
    ///
    /// [`ResponseError::Invalid`] if the modal breaks one of Discord's
    /// limits, [`ResponseError::ModalTooLate`] if something was sent
    /// already, [`ResponseError::InvalidResponse`] for a submitted modal or
    /// an autocomplete interaction; otherwise as for [`reply`](Self::reply).
    pub async fn modal(&self, modal: Form) -> Result<(), ResponseError> {
        modal.validate().map_err(ResponseError::Invalid)?;
        if matches!(
            self.inner.target.kind,
            InteractionKind::ModalSubmit | InteractionKind::Autocomplete
        ) {
            return Err(ResponseError::InvalidResponse(
                "a submitted modal or an autocomplete request cannot open a modal",
            ));
        }
        let state = self.lock().await?;
        if !state.is_pending() {
            let elapsed = self
                .inner
                .clock
                .mono()
                .saturating_duration_since(self.inner.target.received_at);
            return Err(ResponseError::ModalTooLate { elapsed });
        }
        let body = ModalInteractionCallbackRequest::from(modal);
        self.send_initial(state, body.into(), ResponseState::Modal, false, Vec::new())
            .await
            .map(drop)
    }

    /// Answers by launching the app's Activity (the `LAUNCH_ACTIVITY`
    /// callback), usually from the handler of an
    /// [entry point command](rda_model::command::CommandSpec::entry_point).
    /// It must be the first answer. Discord accepts it only for apps with
    /// Activities enabled. Followups can still be sent afterwards.
    ///
    /// # Errors
    ///
    /// [`ResponseError::InvalidResponse`] for an autocomplete request or
    /// when something was sent already; otherwise as for
    /// [`reply`](Self::reply), including when Discord refuses it because
    /// the app has no Activity.
    pub async fn launch_activity(&self) -> Result<(), ResponseError> {
        self.launch(false).await.map(drop)
    }

    /// [`launch_activity`](Self::launch_activity), and returns the ID of the
    /// Activity instance that the user launched or joined.
    ///
    /// Everyone who plays together is in the same instance, so the ID is the
    /// key for what they share, such as the state of a game. The Activity
    /// itself knows it as `discordSdk.instanceId`. Who is in the instance is
    /// told by
    /// [`Api::get_application_activity_instance`](rda_http::client::Api::get_application_activity_instance).
    ///
    /// `None` when Discord launched the Activity without telling the ID: the
    /// answer went out in the body of an HTTP interaction (Discord answers
    /// nothing to that), or the connection broke before Discord's answer
    /// came.
    ///
    /// # Errors
    ///
    /// As for [`launch_activity`](Self::launch_activity).
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Callback Activity Instance Resource"; developers/
    // resources/application.mdx, "Get Application Activity Instance"
    pub async fn launch_activity_instance(&self) -> Result<Option<String>, ResponseError> {
        Ok(match self.launch(true).await? {
            Some(InteractionCallbackResource::LaunchActivity(launched)) => {
                Some(launched.activity_instance.id.to_string())
            }
            _ => None,
        })
    }

    /// Launches the Activity; Discord's answer comes back only when `wanted`.
    async fn launch(
        &self,
        wanted: bool,
    ) -> Result<Option<InteractionCallbackResource>, ResponseError> {
        if self.inner.target.kind == InteractionKind::Autocomplete {
            return Err(ResponseError::InvalidResponse(
                "an autocomplete request cannot launch an activity",
            ));
        }
        let state = self.lock().await?;
        if !state.is_pending() {
            return Err(ResponseError::InvalidResponse(
                "an activity can only be launched as the first answer",
            ));
        }
        // discord: interactions/receiving-and-responding.mdx, "Interaction
        // Callback Type": LAUNCH_ACTIVITY (12).
        let body = LaunchActivityInteractionCallbackRequest::new();
        let next = ResponseState::ActivityLaunched;
        self.send_callback(state, body.into(), next, wanted, Vec::new())
            .await
    }

    /// Answers an autocomplete request with `choices`.
    ///
    /// # Errors
    ///
    /// [`ResponseError::InvalidResponse`] for other interactions or a second
    /// answer; otherwise as for [`reply`](Self::reply).
    pub async fn autocomplete(
        &self,
        choices: AutocompleteInteractionCallbackRequest,
    ) -> Result<(), ResponseError> {
        if self.inner.target.kind != InteractionKind::Autocomplete {
            return Err(ResponseError::InvalidResponse(
                "only an autocomplete request takes choices",
            ));
        }
        let state = self.lock().await?;
        if !state.is_pending() {
            return Err(ResponseError::InvalidResponse(
                "the choices were sent already",
            ));
        }
        self.send_initial(
            state,
            choices.into(),
            ResponseState::Autocomplete,
            false,
            Vec::new(),
        )
        .await
        .map(drop)
    }

    /// Defers the interaction in the way its kind calls for, if nothing was
    /// sent yet: a component (or a modal opened from one) without a
    /// placeholder, anything else with one, ephemeral if `ephemeral`.
    /// Autocomplete requests cannot be deferred. Returns whether it
    /// deferred.
    ///
    /// # Errors
    ///
    /// As for [`reply`](Self::reply).
    pub async fn auto_defer(&self, ephemeral: bool) -> Result<bool, ResponseError> {
        self.auto_defer_as(ephemeral, false).await
    }

    /// [`auto_defer`](Self::auto_defer), with a new message instead of a
    /// silent acknowledgement on a component when `reply` is set.
    async fn auto_defer_as(&self, ephemeral: bool, reply: bool) -> Result<bool, ResponseError> {
        if self.inner.target.kind == InteractionKind::Autocomplete {
            return Ok(false);
        }
        let state = self.lock().await?;
        if !state.is_pending() {
            return Ok(false);
        }
        if self.inner.target.source_message.is_some() && !reply {
            drop(state);
            self.defer_update().await?;
        } else {
            self.defer_message(state, ephemeral).await?;
        }
        Ok(true)
    }

    /// Starts a task that calls [`auto_defer`](Self::auto_defer) when
    /// [`AUTO_DEFER_AFTER`] has passed since receipt, or earlier for an
    /// interaction that was already old when it arrived (see
    /// [`auto_defer_after`]).
    pub fn arm_auto_defer(&self, ephemeral: bool) {
        self.arm(ephemeral, false);
    }

    /// [`arm_auto_defer`](Self::arm_auto_defer), deferring with a new
    /// "thinking…" message even for a component click
    /// ([`Defer::Reply`](super::command::Defer::Reply)).
    pub fn arm_auto_defer_reply(&self, ephemeral: bool) {
        self.arm(ephemeral, true);
    }

    /// Whether an automatic defer was armed, also one that is over.
    pub(crate) fn is_armed(&self) -> bool {
        self.inner.armed.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn arm(&self, ephemeral: bool, reply: bool) {
        use std::sync::atomic::Ordering;
        // All of them are due at the same time, so only the first counts.
        if !self.inner.armed.swap(true, Ordering::Relaxed) {
            self.inner
                .ephemeral_defer
                .store(ephemeral, Ordering::Relaxed);
            self.inner.defers_message.store(reply, Ordering::Relaxed);
        }
        let responder = self.clone();
        let target = &self.inner.target;
        let deadline = target
            .received_at
            .saturating_add(auto_defer_after(target.age_at_receipt));
        // Ends early when the interaction is answered (or the tracker
        // shuts down), so a handler that answered in time leaves no task
        // waiting for the deadline.
        let answered = self.inner.answered.clone();
        drop(self.inner.tracker.spawn(async move {
            let sleep = responder.inner.clock.sleep_until(deadline);
            if answered.run_until_cancelled(sleep).await.is_some() {
                // Read only now: a wait that took the interaction may have
                // changed it.
                let ephemeral = responder.inner.ephemeral_defer.load(Ordering::Relaxed);
                // A failure here shows up again on the handler's next call.
                match responder.auto_defer_as(ephemeral, reply).await {
                    Ok(true) => {
                        crate::observe::count(
                            &responder.inner.http,
                            rda_base::metrics::INTERACTIONS_AUTODEFERRED_TOTAL,
                        );
                        tracing::debug!(
                            interaction = responder.inner.target.id.get(),
                            "deferred the interaction: the handler had not answered in time"
                        );
                    }
                    Ok(false) => {}
                    Err(error) => tracing::debug!(
                        interaction = responder.inner.target.id.get(),
                        %error,
                        "the automatic defer failed"
                    ),
                }
            }
        }));
    }

    /// Tells the user that handling failed, if they were told nothing yet:
    /// called after the handler panicked or timed out, or when no error
    /// handler answered. Autocomplete requests are left alone (choices are
    /// the only possible answer). Returns whether the answer was missing.
    pub(crate) async fn answer_failure(&self, translator: &crate::texts::Translator) -> bool {
        if self.inner.target.kind == InteractionKind::Autocomplete {
            return false;
        }
        let state = self.state().await;
        if matches!(
            state,
            ResponseState::Pending | ResponseState::Deferred { filled: false, .. }
        ) {
            let text = translator.show_key(crate::texts::HANDLING_FAILED, FAILURE_TEXT);
            let reply = Reply::new().content(text).ephemeral();
            // Nothing more can be done if this fails too.
            if let Err(error) = self.reply(reply).await {
                tracing::debug!(%error, "the note about a failed handler could not be sent");
            }
            return true;
        }
        false
    }

    /// Resolves an interaction its handler returned from without
    /// answering: a short ephemeral note if nothing was sent, or the
    /// removal of an unfilled "thinking..." placeholder. An answer that got
    /// lost after the placeholder made way for it leaves a note too. Returns
    /// whether the answer was missing.
    pub(crate) async fn answer_missing(&self, translator: &crate::texts::Translator) -> bool {
        if self.inner.target.kind == InteractionKind::Autocomplete {
            return false;
        }
        let Ok(mut state) = self.lock().await else {
            return false;
        };
        match *state {
            ResponseState::Pending => {
                drop(state);
                let text = translator.show_key(crate::texts::NOTHING_TO_SHOW, NO_RESPONSE_TEXT);
                let reply = Reply::new().content(text).ephemeral();
                if let Err(error) = self.reply(reply).await {
                    tracing::debug!(%error, "the note about a missing answer could not be sent");
                }
                true
            }
            ResponseState::Deferred { filled: false, .. }
                if self
                    .inner
                    .placeholder_gone
                    .load(std::sync::atomic::Ordering::Relaxed) =>
            {
                // It went for an answer that did not arrive.
                drop(state);
                self.answer_failure(translator).await
            }
            ResponseState::Deferred { filled: false, .. } => {
                self.remove_placeholder(&mut state).await;
                true
            }
            _ => false,
        }
    }

    /// Deletes the "thinking..." placeholder, if it is still there.
    async fn remove_placeholder(&self, state: &mut ResponseState) {
        let ResponseState::Deferred {
            ephemeral,
            filled: false,
        } = *state
        else {
            return;
        };
        let Ok((application, token)) = self.credentials() else {
            return;
        };
        let gone = &self.inner.placeholder_gone;
        let deleted = gone.load(std::sync::atomic::Ordering::Relaxed)
            || self
                .inner
                .http
                .api()
                .delete_original_interaction_response(application, token)
                .await
                .is_ok();
        if deleted {
            *state = ResponseState::Deferred {
                ephemeral,
                filled: true,
            };
        }
    }

    /// Whether the user still waits for an answer: nothing was sent, or
    /// only a "thinking..." placeholder.
    pub(crate) async fn is_unanswered(&self) -> bool {
        matches!(
            self.state().await,
            ResponseState::Pending | ResponseState::Deferred { filled: false, .. }
        )
    }

    /// Whether a message was sent after the initial response.
    pub(crate) fn has_followed_up(&self) -> bool {
        self.inner
            .followed_up
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Ends an unanswered interaction without telling the user anything,
    /// for one whose answer they got elsewhere.
    pub(crate) async fn dismiss(&self) {
        if self.inner.target.kind == InteractionKind::Autocomplete {
            return;
        }
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Callback Type": without a source message only a
        // message can answer it, so a placeholder comes and goes.
        if let Err(error) = self.auto_defer(true).await {
            tracing::debug!(%error, "an interaction answered elsewhere was not acknowledged");
            return;
        }
        if let Ok(mut state) = self.lock().await {
            self.remove_placeholder(&mut state).await;
        }
    }

    /// Locks the state, failing if the interaction expired. While nothing
    /// was sent, the interaction's claim is taken first, when there is one
    /// to take (see [`set_claim`](Self::set_claim)).
    async fn lock(&self) -> Result<OwnedMutexGuard<ResponseState>, ResponseError> {
        #[cfg_attr(not(feature = "redis-broker"), allow(unused_mut))]
        let mut state = self.inner.state.lock_arc().await;
        if *state == ResponseState::Expired {
            return Err(ResponseError::Expired);
        }
        #[cfg(feature = "redis-broker")]
        if state.is_pending() {
            self.take_claim(&mut state).await;
        }
        Ok(state)
    }

    /// Makes the responder take the interaction's claim with `claim`
    /// before its initial response; a worker whose gateway proxy may defer
    /// interactions sets it. Only the first call counts.
    #[cfg(feature = "redis-broker")]
    pub(crate) fn set_claim(&self, claim: ClaimHook) {
        let _ = self.inner.claim.set(claim);
    }

    /// Takes the claim, once, under the state lock. Lost to the gateway
    /// proxy, the state becomes the defer it sent, so the caller goes the
    /// deferred way. Autocomplete requests are never claimed: the proxy never
    /// defers them.
    ///
    /// A proxy's defer still on its way is waited for (see
    /// [`SENDING_WAIT`]): once the proxy released the claim because its
    /// defer failed, this worker takes it and sends the initial response
    /// itself; once the proxy confirmed it, the worker goes the deferred
    /// way.
    #[cfg(feature = "redis-broker")]
    async fn take_claim(&self, state: &mut ResponseState) {
        use std::sync::atomic::Ordering;
        let inner = &self.inner;
        if inner.target.kind == InteractionKind::Autocomplete {
            return;
        }
        let Some(claim) = inner.claim.get() else {
            return;
        };
        if inner.claimed.swap(true, Ordering::AcqRel) {
            return;
        }
        // Redis that does not answer must not cost the 3-second window:
        // the proxy cannot claim through it either.
        let mut found = tokio::select! {
            found = claim(inner.target.id) => found,
            () = inner.clock.sleep(CLAIM_WAIT) => Claim::Won,
        };
        let give_up = inner.clock.mono().saturating_add(SENDING_WAIT);
        let holder = loop {
            match found {
                Claim::Won => return,
                Claim::Lost(holder) => break holder,
                Claim::Sending(holder) => {
                    if inner.clock.mono() >= give_up {
                        break holder;
                    }
                    inner.clock.sleep(SENDING_POLL).await;
                    // A look that Redis does not answer in time finds
                    // the claim as it was.
                    found = tokio::select! {
                        found = claim(inner.target.id) => found,
                        () = inner.clock.sleep(CLAIM_WAIT) => Claim::Sending(holder),
                    };
                }
            }
        };
        let next = match holder {
            // Another worker claimed it first: a redelivered interaction.
            // Its initial response may or may not have gone out, so this
            // one is sent as before, and Discord's "already acknowledged"
            // counts as success.
            ClaimedBy::Worker => return,
            ClaimedBy::Deferred { ephemeral } => ResponseState::Deferred {
                ephemeral,
                filled: false,
            },
            ClaimedBy::DeferredUpdate => ResponseState::DeferredUpdate,
        };
        crate::observe::count(
            &inner.http,
            rda_base::metrics::INTERACTION_CLAIMS_LOST_TOTAL,
        );
        tracing::debug!(
            interaction = inner.target.id.get(),
            ?holder,
            "the interaction was answered elsewhere first; continuing on the deferred path"
        );
        *state = next;
        inner.answered.cancel();
    }

    /// The application and token while the token works; `None` once it
    /// expired.
    pub(crate) fn live_credentials(&self) -> Option<(ApplicationId, &str)> {
        self.credentials().ok()
    }

    /// The application and token for a request after the initial response,
    /// failing once the token is too old.
    fn credentials(&self) -> Result<(ApplicationId, &str), ResponseError> {
        let target = &self.inner.target;
        let age = self
            .inner
            .clock
            .mono()
            .saturating_duration_since(target.received_at);
        if age >= TOKEN_LIFETIME {
            return Err(ResponseError::Expired);
        }
        Ok((target.application_id, &target.token))
    }

    async fn send_followup(
        &self,
        reply: Reply,
        files: &[Upload],
    ) -> Result<Message, ResponseError> {
        let (application, token) = self.credentials()?;
        let message = self
            .inner
            .http
            .api()
            .create_followup_message(application, token, reply.into())
            .files(files)
            .await
            .map_err(ResponseError::Http)?;
        self.inner
            .followed_up
            .store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(message)
    }

    async fn send_message(
        &self,
        state: OwnedMutexGuard<ResponseState>,
        reply: Reply,
        files: Vec<Upload>,
    ) -> Result<Option<Message>, ResponseError> {
        let ephemeral = reply.is_ephemeral();
        let data: CreateMessageInteractionCallbackData = reply.into();
        let body = CreateMessageInteractionCallbackRequest::new(
            InteractionCallbackType::ChannelMessageWithSource,
        )
        .data(data);
        self.send_initial(
            state,
            body.into(),
            ResponseState::Replied { ephemeral },
            true,
            files,
        )
        .await
    }

    async fn defer_message(
        &self,
        state: OwnedMutexGuard<ResponseState>,
        ephemeral: bool,
    ) -> Result<(), ResponseError> {
        let mut body = CreateMessageInteractionCallbackRequest::new(
            InteractionCallbackType::DeferredChannelMessageWithSource,
        );
        if ephemeral {
            body = body
                .data(CreateMessageInteractionCallbackData::new().flags(MessageFlags::EPHEMERAL));
        }
        let next = ResponseState::Deferred {
            ephemeral,
            filled: false,
        };
        self.send_initial(state, body.into(), next, false, Vec::new())
            .await
            .map(drop)
    }

    /// [`send_callback`](Self::send_callback) for a response that may
    /// create a message, which it returns.
    async fn send_initial(
        &self,
        state: OwnedMutexGuard<ResponseState>,
        body: InteractionResponse,
        next: ResponseState,
        want_message: bool,
        files: Vec<Upload>,
    ) -> Result<Option<Message>, ResponseError> {
        let created = self
            .send_callback(state, body, next, want_message, files)
            .await?;
        Ok(match created {
            Some(InteractionCallbackResource::ChannelMessageWithSource(created)) => {
                Some(created.message)
            }
            Some(InteractionCallbackResource::UpdateMessage(updated)) => Some(updated.message),
            _ => None,
        })
    }

    /// Sends the initial response `body` with `files` in a task of its own,
    /// holding the state lock until it completes; on success the state
    /// becomes `next`. Returns what the response created, if that is
    /// `wanted` and Discord told it.
    async fn send_callback(
        &self,
        mut state: OwnedMutexGuard<ResponseState>,
        body: InteractionResponse,
        next: ResponseState,
        wanted: bool,
        files: Vec<Upload>,
    ) -> Result<Option<InteractionCallbackResource>, ResponseError> {
        let inner = Arc::clone(&self.inner);
        let (sender, receiver) = oneshot::channel();
        drop(self.inner.tracker.spawn(async move {
            let result = inner.callback(&body, wanted, &files).await;
            inner.record(&result);
            match &result {
                Ok(_) => *state = next,
                Err(ResponseError::Expired) => *state = ResponseState::Expired,
                Err(_) => {}
            }
            if !state.is_pending() {
                inner.answered.cancel();
            }
            drop(state);
            let _ = sender.send(result);
        }));
        receiver.await.unwrap_or(Err(ResponseError::Shutdown))
    }
}

impl Inner {
    /// Reports the outcome of an initial response: how long after receipt
    /// it was acknowledged, or that it came too late or failed.
    fn record<T>(&self, result: &Result<T, ResponseError>) {
        let http = &self.http;
        match result {
            Ok(_) => crate::observe::duration(
                http,
                rda_base::metrics::INTERACTION_ACK_LATENCY_SECONDS,
                &[crate::observe::interaction_kind(self.target.kind)],
                self.clock
                    .mono()
                    .saturating_duration_since(self.target.received_at),
            ),
            Err(ResponseError::Expired) => {
                crate::observe::count(http, rda_base::metrics::INTERACTIONS_EXPIRED_TOTAL);
                // Late suggestions are normal: the user typed on.
                if self.target.kind != InteractionKind::Autocomplete {
                    let after = self
                        .clock
                        .mono()
                        .saturating_duration_since(self.target.received_at);
                    let _ = self.trouble.set(Trouble::Late { after });
                }
            }
            Err(_) => {
                crate::observe::count(http, rda_base::metrics::INTERACTION_CALLBACK_FAILURES_TOTAL)
            }
        }
    }

    /// Posts the initial response with `files`: once more if its outcome is
    /// unknown and there is time, and until the time is up while no
    /// connection can be made, since then nothing was sent. A retry sends
    /// the same body, since the multipart encoding depends only on the
    /// message and the files.
    async fn callback(
        &self,
        body: &InteractionResponse,
        wanted: bool,
        files: &[Upload],
    ) -> Result<Option<InteractionCallbackResource>, ResponseError> {
        if let Some(delivered) = self.deliver_in_http_body(body, files).await {
            return delivered;
        }
        let (id, token) = (self.target.id, self.target.token.as_str());
        let mut retried = false;
        loop {
            let result = if wanted {
                self.http
                    .api()
                    .__interaction_callback::<InteractionCallback>(id, token, body, true)
                    .callback_files(files)
                    .await
                    .map(|callback| callback.resource)
            } else {
                self.http
                    .api()
                    .__interaction_callback::<()>(id, token, body, false)
                    .callback_files(files)
                    .await
                    .map(|()| None)
            };
            let error = match result {
                Ok(created) => return Ok(created),
                // A success whose body did not parse: the response was
                // accepted, only what it created is unknown.
                Err(HttpError::Json { .. }) => return Ok(None),
                Err(error) => error,
            };
            match error.code() {
                Some(ALREADY_ACKNOWLEDGED) => {
                    // After a retry it is this bot's own first attempt that
                    // arrived; before one, someone else answered.
                    if !retried && !self.may_be_redelivered() {
                        let _ = self.trouble.set(Trouble::AnsweredElsewhere);
                    }
                    return Ok(None);
                }
                Some(UNKNOWN_INTERACTION) => return Err(ResponseError::Expired),
                _ => {}
            }
            let never_sent = matches!(
                &error,
                HttpError::Transport { source, .. } if !source.maybe_applied()
            );
            if !never_sent && !is_ambiguous(&error) {
                return Err(ResponseError::Http(error));
            }
            // Discord's deadline counts from when it created the
            // interaction, so the time it spent on the way counts too.
            let age = self
                .clock
                .mono()
                .saturating_duration_since(self.target.received_at)
                .saturating_add(self.target.age_at_receipt.unwrap_or_default());
            if never_sent {
                if age.saturating_add(RECONNECT_WAIT) > RETRY_BUDGET {
                    return Err(ResponseError::Http(error));
                }
                self.clock.sleep(RECONNECT_WAIT).await;
                continue;
            }
            if retried || age > RETRY_BUDGET {
                // Too late to know: assume it arrived, so later answers go
                // the follow-up way.
                tracing::warn!(
                    interaction = id.get(),
                    %error,
                    "whether Discord got the response to an interaction is unknown; going on as \
                     if it did (if not, the user sees that the application did not respond)"
                );
                return Ok(None);
            }
            retried = true;
        }
    }
}

impl Inner {
    /// Whether another worker may rightly have answered this interaction:
    /// a broker can deliver one again.
    fn may_be_redelivered(&self) -> bool {
        #[cfg(feature = "redis-broker")]
        return self.claim.get().is_some();
        #[cfg(not(feature = "redis-broker"))]
        false
    }

    /// Hands the initial response to the HTTP endpoint when it travels in
    /// the HTTP response body and waits until the endpoint made it the
    /// body; `None` when it goes over REST. Discord does not return the
    /// message (or Activity instance) for a body response, so a delivered
    /// one gives `Ok(None)`.
    async fn deliver_in_http_body(
        &self,
        body: &InteractionResponse,
        files: &[Upload],
    ) -> Option<Result<Option<InteractionCallbackResource>, ResponseError>> {
        let sender = {
            let mut path = self
                .path
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let InitialPath::HttpBody(sender) = &mut *path else {
                return None;
            };
            sender.take()
        };
        let (ack, acked) = oneshot::channel();
        let response = InitialResponse {
            body: body.clone(),
            files: files.to_vec(),
            ack,
        };
        // No sender left, or the endpoint stopped waiting (its budget ran
        // out or the connection closed): Discord never gets this response.
        let handed_over = sender.is_some_and(|sender| sender.send(response).is_ok());
        // The endpoint drops the acknowledgement when the response cannot
        // become the body after all.
        let delivered = handed_over && acked.await.is_ok();
        Some(if delivered {
            Ok(None)
        } else {
            Err(ResponseError::Expired)
        })
    }
}

/// Whether the request may have reached Discord although it failed. A
/// connection that could not be made is told apart before.
fn is_ambiguous(error: &HttpError) -> bool {
    match error {
        HttpError::Transport { .. } => true,
        HttpError::Status { status, .. } => *status >= 500,
        _ => false,
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use rda_base::time::Wall;
    use rda_model::secret::Token;
    use rda_rt::test::TestClock;
    use rda_rt::tokio::{RealClock, TokioRuntime};
    use rda_test::mock::MockDiscord;

    /// A responder for a slash command whose initial response travels in
    /// an HTTP body.
    fn http_body_responder(
        discord: &MockDiscord,
    ) -> (Responder, oneshot::Receiver<InitialResponse>) {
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
        let (responder, asked) =
            claimed_responder(&discord, InteractionKind::Command, false, holder);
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
        let choices = AutocompleteInteractionCallbackRequest::new(
            rda_model::raw::RawValue::Object(Vec::new()),
        );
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
}
