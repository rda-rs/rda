//! Middleware: code that runs around every event, command, component
//! click or outgoing message, in one place instead of in each handler.
//!
//! A middleware gets the input of one call and a [`Next`]. It can look at
//! the input, do something before, call [`Next::run`] to go on to the next
//! middleware (and finally the handler), do something after, or not call
//! it at all to stop the call. Register one with
//! [`ClientBuilder::middleware`]
//! (or [`Router::middleware`](crate::interaction::router::Router::middleware)
//! for a bare router):
//!
//! ```
//! use rda::client::Client;
//! use rda::interaction::ctx::Ctx;
//! use rda::middleware;
//! use rda_model::secret::Token;
//!
//! let client = Client::builder(Token::new("token").unwrap())
//!     // Runs around every command: slash, context menu and prefix.
//!     .middleware(middleware::command(async |ctx: Ctx, next| {
//!         let name = ctx.command_name().map(str::to_owned);
//!         let result = next.run(ctx).await;
//!         if result.is_err() {
//!             // log `name` here
//!         }
//!         let _ = name;
//!         result
//!     }))
//!     // Changes every message the bot sends before it is sent.
//!     .middleware(middleware::outgoing(async |reply: rda::builders::Reply, next| {
//!         next.run(reply.content("Sent by the bot")).await
//!     }))
//!     .build()
//!     .unwrap();
//! # let _ = client;
//! ```
//!
//! # Points
//!
//! There is one middleware chain per point; each point is a type in
//! [`point`]:
//!
//! | Point | Constructor | Input | Runs around |
//! |---|---|---|---|
//! | [`point::Event`] | [`event`] | [`AnyEvent`] and [`EventCtx`] | the handlers of one gateway event |
//! | [`point::Command`] | [`command`] | [`Ctx`] | a slash, context-menu or prefix command |
//! | [`point::Component`] | [`component`] | [`ComponentCtx`] | a routed component click |
//! | [`point::Modal`] | [`modal`] | [`ModalCtx`] | a routed modal submission |
//! | [`point::Autocomplete`] | [`autocomplete`] | [`AutocompleteCtx`] | a routed autocomplete request |
//! | [`point::Interaction`] | [`interaction`] | [`Ctx`] | everything a user does with the bot: all of the four above, and what Views and waiting handlers take |
//! | [`point::Outgoing`] | [`outgoing`] | [`Reply`] | each message the bot sends or edits, before it is sent |
//!
//! # Order
//!
//! Middleware of one point run in registration order: the first one
//! registered is the outermost, so it sees the input first and the result
//! last. Command middleware run outside the command's own checks,
//! cooldown and concurrency limit, so they also see the uses those
//! reject. Interaction middleware run outside the ones of the four other
//! kinds of use.
//!
//! Middleware can also be registered on one command, group or plugin;
//! they then run only for the interactions it owns, inside the global
//! ones: global, then plugin, then group, then command. See
//! [`scope`](crate::interaction::scope) for the full order.
//!
//! # Stopping a call
//!
//! A middleware that returns without calling [`Next::run`] stops the call:
//! the later middleware and the handler do not run. What happens then
//! depends on what it returns:
//!
//! - `Err(error)`: the error goes where a handler's error goes. For a
//!   command or click, the [error handler]
//!   or the default answer, so a user error such as
//!   `Err(Error::user("Commands are paused."))` is shown to the user. For
//!   an event, [`on_event_error`].
//!   For an outgoing message, the message is not sent and the call that
//!   sent it fails with the error.
//! - `Ok(..)`: the call ends quietly. A command or click that was not
//!   answered gets the same short note as a handler that returned without
//!   answering.
//!
//! A middleware that panics is treated like a handler that panics.
//!
#![cfg_attr(
    feature = "gateway",
    doc = "[`ClientBuilder::middleware`]: crate::client::ClientBuilder::middleware"
)]
#![cfg_attr(
    not(feature = "gateway"),
    doc = "[`ClientBuilder::middleware`]: crate#feature-flags"
)]
//!
#![cfg_attr(not(feature = "gateway"), doc = "[`event`]: crate#feature-flags")]
#![cfg_attr(not(feature = "gateway"), doc = "[`AnyEvent`]: crate#feature-flags")]
#![cfg_attr(not(feature = "gateway"), doc = "[`EventCtx`]: crate#feature-flags")]
#![cfg_attr(
    feature = "gateway",
    doc = "[error handler]: crate::client::ClientBuilder::on_error"
)]
#![cfg_attr(not(feature = "gateway"), doc = "[error handler]: crate#feature-flags")]
#![cfg_attr(
    feature = "gateway",
    doc = "[`on_event_error`]: crate::client::ClientBuilder::on_event_error"
)]
#![cfg_attr(
    not(feature = "gateway"),
    doc = "[`on_event_error`]: crate#feature-flags"
)]

mod builtin;

#[cfg(feature = "gateway")]
pub use self::builtin::IgnoreBots;
pub use self::builtin::{LogCommands, Timeout};
use std::any::TypeId;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_http::builders::Reply;

use crate::error::Result;
#[cfg(feature = "gateway")]
use crate::event::{AnyEvent, EventCtx};
use crate::interaction::autocomplete::AutocompleteCtx;
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::Ctx;
use crate::interaction::modal::ModalCtx;
use crate::sync::{SendFnOnce, SharedAny, SharedFn2};

/// The points a middleware can run at, one type each. They are only used
/// as type parameters: [`Middleware<point::Command>`](Middleware) is a
/// command middleware, [`Next<point::Command>`](Next) its way on.
pub mod point {
    /// Around the handlers of each gateway event. Input: the event as an
    /// [`AnyEvent`] and its
    /// [`EventCtx`]; output: nothing.
    ///
    /// The chain runs once per event that has at least one handler, around
    /// all of that event's handlers, so stopping it skips them all. It
    /// does not run for the bot's own messages (which reach no handler by
    /// default), for events made by the cache
    /// ([`ChannelHidden`],
    /// [`ChannelRevealed`]) or for
    /// [`UnknownEvent`]. Event streams, waits
    /// and collectors see events before middleware do and are not
    /// affected by them.
    ///
    /// The handlers always get the event Discord sent: the value a
    /// middleware passes to [`Next::run`](super::Next::run) only reaches
    /// the later middleware.
    ///
    #[cfg_attr(feature = "gateway", doc = "[`AnyEvent`]: crate::event::AnyEvent")]
    #[cfg_attr(not(feature = "gateway"), doc = "[`AnyEvent`]: crate#feature-flags")]
    #[cfg_attr(feature = "gateway", doc = "[`EventCtx`]: crate::event::EventCtx")]
    #[cfg_attr(not(feature = "gateway"), doc = "[`EventCtx`]: crate#feature-flags")]
    #[cfg_attr(
        all(feature = "gateway", feature = "cache"),
        doc = "[`ChannelHidden`]: crate::event::ChannelHidden"
    )]
    #[cfg_attr(
        not(all(feature = "gateway", feature = "cache")),
        doc = "[`ChannelHidden`]: crate#feature-flags"
    )]
    #[cfg_attr(
        all(feature = "gateway", feature = "cache"),
        doc = "[`ChannelRevealed`]: crate::event::ChannelRevealed"
    )]
    #[cfg_attr(
        not(all(feature = "gateway", feature = "cache")),
        doc = "[`ChannelRevealed`]: crate#feature-flags"
    )]
    #[cfg_attr(
        feature = "gateway",
        doc = "[`UnknownEvent`]: crate::event::UnknownEvent"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`UnknownEvent`]: crate#feature-flags"
    )]
    #[derive(Debug)]
    pub enum Event {}

    /// Around each slash or context-menu command, and each use of a
    /// prefix command from a message. Input: the command's
    /// [`Ctx`](crate::interaction::ctx::Ctx); output: nothing.
    ///
    /// Runs outside the command's checks, cooldown and concurrency limit.
    /// Does not run for autocomplete requests.
    ///
    /// A prefix use has no interaction
    /// ([`Ctx::interaction`](crate::interaction::ctx::Ctx::interaction) is
    /// `None`): read the input through methods that work for both, such as
    /// [`Ctx::command_name`](crate::interaction::ctx::Ctx::command_name)
    /// and [`Ctx::user_id`](crate::interaction::ctx::Ctx::user_id), or
    /// match on [`Ctx::origin`](crate::interaction::ctx::Ctx::origin).
    #[derive(Debug)]
    pub enum Command {}

    /// Around each routed component click (a `#[component]` handler or a
    /// [`Router::component`](crate::interaction::router::Router::component)
    /// route). Input: the click's
    /// [`ComponentCtx`](crate::interaction::component::ComponentCtx);
    /// output: nothing.
    ///
    /// Clicks taken by a [`View`](crate::interaction::view) or by a
    /// handler waiting for them do not pass through it; they pass through
    /// [`Interaction`].
    #[derive(Debug)]
    pub enum Component {}

    /// Around each routed modal submission (a `#[modal]` handler or a
    /// [`Router::modal`](crate::interaction::router::Router::modal)
    /// route). Input: the submission's
    /// [`ModalCtx`](crate::interaction::modal::ModalCtx); output: nothing.
    ///
    /// Submissions taken by a handler waiting for them
    /// (`Ctx::modal`) do not pass through it; they pass through
    /// [`Interaction`].
    #[derive(Debug)]
    pub enum Modal {}

    /// Around each routed autocomplete request: a command's completers,
    /// or a [`Router::autocomplete`](crate::interaction::router::Router::autocomplete)
    /// route. Input: the request's
    /// [`AutocompleteCtx`](crate::interaction::autocomplete::AutocompleteCtx);
    /// output: nothing.
    ///
    /// A middleware that stops the request leaves it unanswered, so
    /// Discord shows no suggestions; errors reach the error handlers
    /// like other errors, but no error message can be shown for an
    /// autocomplete request. Keep these middleware fast: an autocomplete
    /// request must be answered within Discord's 3 seconds, and a late
    /// answer is dropped.
    #[derive(Debug)]
    pub enum Autocomplete {}

    /// Around everything a user does with the bot: each interaction, before
    /// it is known who takes it, and each prefix command from a message.
    /// Input: its [`Ctx`](crate::interaction::ctx::Ctx); output: nothing.
    ///
    /// It is the place for a rule that must hold everywhere, such as a list
    /// of blocked users or a maintenance mode. The other points leave out
    /// what does not reach a route of theirs; this one also sees the clicks
    /// and forms taken by a [`View`](crate::interaction::view), by a
    /// confirmation or paginator, or by a handler waiting for them
    /// ([`Ctx::wait_for_component`], `Ctx::modal`).
    ///
    /// Runs outside the middleware of the other points, for the whole bot:
    /// it cannot be limited to a plugin or a command.
    ///
    /// - [`Next::run`](super::Next::run) comes back when the handler has
    ///   ended, or at once when a waiting handler took the interaction. The
    ///   handler's error is handled by then, so for an interaction the
    ///   result is `Ok`; for a prefix command it is the handler's result.
    /// - An `Err` of the middleware goes to the bot's error handler, or is
    ///   shown to the user like any error.
    /// - Stopping an interaction without an answer gives the user the same
    ///   short note as a handler that did not answer. A prefix command is
    ///   then ignored without a word.
    /// - `Ctx::extension` values stored here reach the handler, also one
    ///   that waited for the click.
    ///
    /// Discord gives an interaction three seconds for the first answer, and
    /// the time this middleware takes counts. The automatic defer runs
    /// meanwhile, so a command is not lost, but a deferred command can no
    /// longer open a form, and an autocomplete request cannot be deferred.
    /// Read from memory or a cache. Autocomplete requests can only be
    /// answered with choices: `ctx.interaction()` tells the kind.
    ///
    #[cfg_attr(
        feature = "gateway",
        doc = "[`Ctx::wait_for_component`]: crate::interaction::ctx::Ctx::wait_for_component"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`Ctx::wait_for_component`]: crate#feature-flags"
    )]
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Responding to an Interaction": the first answer is due in 3 seconds.
    #[derive(Debug)]
    pub enum Interaction {}

    /// Around each message the bot sends or edits, before it is checked
    /// against Discord's limits and sent. Input and output: the
    /// [`Reply`](crate::builders::Reply), so a middleware can change it
    /// and pass the changed reply on. [`Next::kind`](super::Next::kind)
    /// tells what kind of send it is ([`OutgoingKind`](super::OutgoingKind)).
    ///
    /// Covers:
    ///
    /// - every message an interaction's
    ///   [`Responder`](crate::interaction::Responder) sends with `reply`,
    ///   `followup` or `update`: what handlers send through their context,
    ///   the default error answers and the automatic notes;
    /// - messages sent with the message helpers through a handler context
    ///   ([`EventCtx`],
    ///   [`Ctx`](crate::interaction::ctx::Ctx) and the other interaction
    ///   contexts) or through the context of a task or job the client
    ///   runs: [`ChannelIdExt::send`](crate::ext::ChannelIdExt::send),
    ///   [`UserIdExt::send`](crate::ext::UserIdExt::send),
    ///   [`ChannelIdExt::create_post`](crate::ext::ChannelIdExt::create_post)
    ///   and [`MessageExt::edit`](crate::ext::MessageExt::edit);
    /// - replies to gateway messages with
    ///   [`MessageCreate::reply`].
    ///
    /// It does not see calls made on the [`Http`](rda_http::client::Http)
    /// client directly (`ctx.http().api().create_message(..)`), nor helpers
    /// called with the `Http` client instead of a context
    /// (`channel.send(&http, ..)`): `Http` is the transport layer, shared
    /// by every client and usable without one, so it does not know any
    /// client's middleware. Forwards
    /// ([`MessageExt::forward`](crate::ext::MessageExt::forward)) and
    /// [`suppress_embeds`](crate::ext::MessageExt::suppress_embeds) carry
    /// no [`Reply`](crate::builders::Reply) and do not pass through it
    /// either.
    ///
    #[cfg_attr(feature = "gateway", doc = "[`EventCtx`]: crate::event::EventCtx")]
    #[cfg_attr(not(feature = "gateway"), doc = "[`EventCtx`]: crate#feature-flags")]
    #[cfg_attr(
        feature = "gateway",
        doc = "[`MessageCreate::reply`]: crate::event::MessageCreate::reply"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`MessageCreate::reply`]: crate#feature-flags"
    )]
    #[derive(Debug)]
    pub enum Outgoing {}
}

mod sealed {
    /// Keeps the set of points closed: only the types in `point` are
    /// points. Also names what a chain of the point carries besides its
    /// input, which [`Next`](super::Next) hands to the middleware.
    #[allow(unreachable_pub)]
    pub trait Sealed {
        /// What every call of the point carries besides the input.
        type Context: Copy + rda_base::rt::MaybeSend + rda_base::rt::MaybeSync + 'static;
    }

    #[cfg(feature = "gateway")]
    impl Sealed for super::point::Event {
        type Context = ();
    }
    impl Sealed for super::point::Command {
        type Context = ();
    }
    impl Sealed for super::point::Component {
        type Context = ();
    }
    impl Sealed for super::point::Modal {
        type Context = ();
    }
    impl Sealed for super::point::Autocomplete {
        type Context = ();
    }
    impl Sealed for super::point::Interaction {
        type Context = ();
    }
    impl Sealed for super::point::Outgoing {
        type Context = super::OutgoingKind;
    }
}

/// What kind of send an [outgoing middleware](point::Outgoing) sees; ask
/// [`Next::kind`]. New kinds may be added, so match with a `_` arm.
///
/// ```
/// use rda::builders::Reply;
/// use rda::middleware::{self, OutgoingKind};
///
/// // Signs new messages, but leaves edits as they are.
/// let signed = middleware::outgoing(async |reply: Reply, next| {
///     let reply = match next.kind() {
///         OutgoingKind::InteractionUpdate | OutgoingKind::MessageEdit => reply,
///         _ => reply.content("Sent by the bot"),
///     };
///     next.run(reply).await
/// });
/// # let _ = signed;
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OutgoingKind {
    /// A message answering an interaction:
    /// [`Responder::reply`](crate::interaction::Responder::reply) or
    /// [`followup`](crate::interaction::Responder::followup), and so
    /// every `reply`/`followup` of a context, the default error answers
    /// and the automatic notes.
    InteractionResponse,
    /// A change of the message a component is on:
    /// [`Responder::update`](crate::interaction::Responder::update).
    InteractionUpdate,
    /// A new message in a channel or a DM:
    /// [`ChannelIdExt::send`](crate::ext::ChannelIdExt::send),
    /// [`UserIdExt::send`](crate::ext::UserIdExt::send),
    /// [`MessageCreate::reply`] or the first message of a forum post
    /// ([`ChannelIdExt::create_post`](crate::ext::ChannelIdExt::create_post)).
    ///
    #[cfg_attr(
        feature = "gateway",
        doc = "[`MessageCreate::reply`]: crate::event::MessageCreate::reply"
    )]
    #[cfg_attr(
        not(feature = "gateway"),
        doc = "[`MessageCreate::reply`]: crate#feature-flags"
    )]
    ChannelMessage,
    /// An edit of a message the bot sent:
    /// [`MessageExt::edit`](crate::ext::MessageExt::edit) or
    /// [`ReplyHandle::edit`](crate::interaction::ReplyHandle::edit).
    MessageEdit,
}

/// A point a middleware can run at: what goes into the chain and what
/// comes out. Implemented by the types in [`point`] only.
pub trait Invocation: sealed::Sealed + MaybeSend + MaybeSync + 'static {
    /// What each middleware and finally the handler get.
    type Input: MaybeSend + 'static;
    /// What the chain gives back on success.
    type Output: MaybeSend + 'static;
}

#[cfg(feature = "gateway")]
impl Invocation for point::Event {
    type Input = (AnyEvent, EventCtx);
    type Output = ();
}

impl Invocation for point::Command {
    type Input = Ctx;
    type Output = ();
}

impl Invocation for point::Component {
    type Input = ComponentCtx;
    type Output = ();
}

impl Invocation for point::Modal {
    type Input = ModalCtx;
    type Output = ();
}

impl Invocation for point::Autocomplete {
    type Input = AutocompleteCtx;
    type Output = ();
}

impl Invocation for point::Interaction {
    type Input = Ctx;
    type Output = ();
}

impl Invocation for point::Outgoing {
    type Input = Reply;
    type Output = Reply;
}

/// A point whose middleware can be limited to one command, group or
/// plugin (see [`Scope`](crate::interaction::scope::Scope)):
/// [`point::Command`], [`point::Component`], [`point::Modal`],
/// [`point::Autocomplete`] and [`point::Outgoing`]. Event and interaction
/// middleware always apply to the whole bot.
pub trait ScopedInvocation: Invocation {}

impl ScopedInvocation for point::Command {}
impl ScopedInvocation for point::Component {}
impl ScopedInvocation for point::Modal {}
impl ScopedInvocation for point::Autocomplete {}
impl ScopedInvocation for point::Outgoing {}

/// Code that runs around the calls of one point `I` (see [`point`]).
///
/// Most middleware are closures made into one with [`event`], [`command`],
/// [`component`], [`modal`], [`autocomplete`], [`interaction`] or
/// [`outgoing`]. Implement the trait for a type that
/// carries configuration:
///
/// ```
/// use rda::interaction::ctx::Ctx;
/// use rda::middleware::{Middleware, Next, point};
///
/// /// Lets only the listed users use commands.
/// struct Allowlist(Vec<u64>);
///
/// impl Middleware<point::Command> for Allowlist {
///     async fn call(&self, ctx: Ctx, next: Next<point::Command>) -> rda::Result {
///         if !self.0.contains(&ctx.user_id().get()) {
///             return Err(rda::Error::user("You can't use this bot."));
///         }
///         next.run(ctx).await
///     }
/// }
/// ```
///
#[cfg_attr(not(feature = "gateway"), doc = "[`event`]: crate#feature-flags")]
pub trait Middleware<I: Invocation>: MaybeSend + MaybeSync + 'static {
    /// Handles one call: usually does its work and calls
    /// [`next.run(input)`](Next::run) once; returning without calling it
    /// stops the call (see the [module docs](self)).
    ///
    /// # Errors
    ///
    /// Any [`Error`](crate::Error); it goes where a handler's error goes
    /// for this point.
    fn call(
        &self,
        input: I::Input,
        next: Next<I>,
    ) -> impl Future<Output = Result<I::Output>> + MaybeSend;
}

/// One step of a chain, type-erased.
type Layer<I> = Arc<
    dyn SharedFn2<
            <I as Invocation>::Input,
            Next<I>,
            BoxFuture<'static, Result<<I as Invocation>::Output>>,
        >,
>;

/// What runs after the last middleware: the handler.
type End<I> = Box<
    dyn SendFnOnce<<I as Invocation>::Input, BoxFuture<'static, Result<<I as Invocation>::Output>>>,
>;

/// The rest of a middleware chain: the later middleware, then the
/// handler. A middleware gets one with each call and goes on with
/// [`run`](Self::run).
///
/// `run` takes `self`, so the rest of the chain runs at most once per
/// call. Dropping a `Next` without running it stops the call.
#[must_use = "the handler runs only when `next.run(..)` is called"]
pub struct Next<I: Invocation> {
    layers: Arc<[Layer<I>]>,
    index: usize,
    end: End<I>,
    context: <I as sealed::Sealed>::Context,
}

impl<I: Invocation> Next<I> {
    /// Runs the rest of the chain with `input`: the next middleware, or
    /// the handler after the last one. Await it for the handler's result
    /// (for [`point::Outgoing`], the reply as the later middleware left
    /// it).
    ///
    /// # Errors
    ///
    /// Whatever a later middleware or the handler returns.
    pub fn run(self, input: I::Input) -> BoxFuture<'static, Result<I::Output>> {
        let Some(layer) = self.layers.get(self.index).map(Arc::clone) else {
            return (self.end)(input);
        };
        layer(
            input,
            Self {
                layers: self.layers,
                index: self.index + 1,
                end: self.end,
                context: self.context,
            },
        )
    }

    /// How many middleware are left before the handler.
    pub fn remaining(&self) -> usize {
        self.layers.len().saturating_sub(self.index)
    }
}

impl Next<point::Outgoing> {
    /// What kind of send the message is: an interaction response, a new
    /// channel message, an edit (see [`OutgoingKind`]).
    pub fn kind(&self) -> OutgoingKind {
        self.context
    }
}

impl<I: Invocation> fmt::Debug for Next<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Next")
            .field("remaining", &self.remaining())
            .finish_non_exhaustive()
    }
}

/// The registered middleware of one point `I`, in order.
///
/// The client builds one chain per point from what was registered with
/// [`ClientBuilder::middleware`].
/// The type has no public methods: it is public so that a context can
/// hand the client's outgoing chain to the message helpers through
/// [`AsHttp::outgoing_middleware`](crate::ext::AsHttp::outgoing_middleware),
/// also from a type of your own that wraps a context. Cloning is cheap
/// (the middleware are shared); the default chain is empty.
///
#[cfg_attr(
    feature = "gateway",
    doc = "[`ClientBuilder::middleware`]: crate::client::ClientBuilder::middleware"
)]
#[cfg_attr(
    not(feature = "gateway"),
    doc = "[`ClientBuilder::middleware`]: crate#feature-flags"
)]
pub struct Chain<I: Invocation> {
    layers: Arc<[Layer<I>]>,
}

impl<I: Invocation> fmt::Debug for Chain<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Chain")
            .field("point", &std::any::type_name::<I>())
            .field("middleware", &self.layers.len())
            .finish()
    }
}

impl<I: Invocation> Clone for Chain<I> {
    fn clone(&self) -> Self {
        Self {
            layers: Arc::clone(&self.layers),
        }
    }
}

impl<I: Invocation> Default for Chain<I> {
    fn default() -> Self {
        Self {
            layers: Arc::default(),
        }
    }
}

/// The client's [outgoing middleware](point::Outgoing), kept among the
/// shared values so that contexts built from them alone (task and job
/// contexts) run it too. Only the gateway client stores it.
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
pub(crate) struct OutgoingMiddleware(pub(crate) Chain<point::Outgoing>);

// Read only by task and job contexts, which exist with the gateway client
// natively and with the Workers jobs drain on wasm32.
#[cfg_attr(
    not(any(
        all(feature = "gateway", not(target_arch = "wasm32")),
        all(feature = "worker-09", target_arch = "wasm32")
    )),
    allow(dead_code)
)]
impl OutgoingMiddleware {
    /// The outgoing middleware stored in `states`; `None` when there is
    /// none to run.
    pub(crate) fn from_states(
        states: &crate::interaction::ctx::States,
    ) -> Option<Chain<point::Outgoing>> {
        states
            .get::<Self>()
            .ok()
            .map(|state| state.0.0.clone())
            .filter(|chain| !chain.is_empty())
    }
}

impl<I: Invocation> Chain<I> {
    /// Whether no middleware is registered (callers skip the chain then).
    pub(crate) fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    /// `chains` one after the other: the middleware of the first chain
    /// outermost.
    pub(crate) fn concat(chains: impl IntoIterator<Item = Self>) -> Self {
        let mut chains = chains.into_iter().filter(|chain| !chain.is_empty());
        let Some(first) = chains.next() else {
            return Self::default();
        };
        let mut layers = first.layers.to_vec();
        for chain in chains {
            layers.extend(chain.layers.iter().cloned());
        }
        Self {
            layers: layers.into(),
        }
    }

    /// Runs the chain with `input`, ending in `end`, for points that carry
    /// no context.
    pub(crate) fn run(
        &self,
        input: I::Input,
        end: impl FnOnce(I::Input) -> BoxFuture<'static, Result<I::Output>> + MaybeSend + 'static,
    ) -> BoxFuture<'static, Result<I::Output>>
    where
        I: sealed::Sealed<Context = ()>,
    {
        self.run_with((), input, end)
    }

    /// Runs the chain with `input` and the call's `context`, ending in
    /// `end`.
    pub(crate) fn run_with(
        &self,
        context: <I as sealed::Sealed>::Context,
        input: I::Input,
        end: impl FnOnce(I::Input) -> BoxFuture<'static, Result<I::Output>> + MaybeSend + 'static,
    ) -> BoxFuture<'static, Result<I::Output>> {
        Next {
            layers: Arc::clone(&self.layers),
            index: 0,
            end: Box::new(end),
            context,
        }
        .run(input)
    }
}

impl Chain<point::Outgoing> {
    /// `reply` as the outgoing middleware leave it, for a send of `kind`.
    /// A middleware's error comes back as it is; a panic becomes an
    /// internal error. No middleware: `reply` unchanged.
    pub(crate) async fn transform(&self, kind: OutgoingKind, reply: Reply) -> Result<Reply> {
        if self.is_empty() {
            return Ok(reply);
        }
        let run = self.run_with(kind, reply, |reply| Box::pin(async move { Ok(reply) }));
        match crate::unwind::CatchPanic(run).await {
            Ok(result) => result,
            Err(panic) => Err(crate::error::Error::internal(format!(
                "an outgoing middleware panicked{panic}"
            ))),
        }
    }
}

/// Every registered middleware, by point.
#[derive(Clone, Default)]
pub(crate) struct Middlewares(HashMap<TypeId, Arc<SharedAny>>);

impl Middlewares {
    /// Adds `middleware` after the ones of its point registered so far.
    pub(crate) fn add<I: Invocation>(&mut self, middleware: impl Middleware<I>) {
        let middleware = Arc::new(middleware);
        let layer: Layer<I> = Arc::new(move |input, next| {
            let middleware = Arc::clone(&middleware);
            Box::pin(async move { middleware.call(input, next).await })
        });
        let mut layers = self.chain::<I>().layers.to_vec();
        layers.push(layer);
        let chain = Chain::<I> {
            layers: layers.into(),
        };
        self.0.insert(TypeId::of::<I>(), Arc::new(chain));
    }

    /// The chain of point `I` (empty if none was registered).
    pub(crate) fn chain<I: Invocation>(&self) -> Chain<I> {
        self.0
            .get(&TypeId::of::<I>())
            .and_then(|chain| chain.downcast_ref::<Chain<I>>())
            .cloned()
            .unwrap_or_default()
    }
}

impl fmt::Debug for Middlewares {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Middlewares")
            .field("points", &self.0.len())
            .finish_non_exhaustive()
    }
}

/// A middleware made from a closure by [`event`], [`command`],
/// [`component`], [`modal`], [`autocomplete`], [`interaction`] or
/// [`outgoing`]; `I` is its point.
///
#[cfg_attr(not(feature = "gateway"), doc = "[`event`]: crate#feature-flags")]
pub struct FromFn<I, F> {
    f: F,
    point: PhantomData<fn() -> I>,
}

impl<I, F> fmt::Debug for FromFn<I, F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FromFn")
            .field("point", &std::any::type_name::<I>())
            .finish_non_exhaustive()
    }
}

fn from_fn<I, F>(f: F) -> FromFn<I, F> {
    FromFn {
        f,
        point: PhantomData,
    }
}

/// An event middleware from an async closure taking the event, its
/// context and the [`Next`]; see [`point::Event`] for when it runs.
///
/// ```
/// use rda::event::{AnyEvent, EventCtx};
/// use rda::middleware::{self, Next, point};
/// use rda_model::gateway::DispatchEvent;
///
/// // Hides messages from other bots from every handler.
/// let ignore_bots = middleware::event(
///     async |event: AnyEvent, ctx: EventCtx, next: Next<point::Event>| {
///         if let DispatchEvent::MessageCreate(message) = &*event
///             && message.author.is_bot()
///         {
///             return Ok(());
///         }
///         next.run((event, ctx)).await
///     },
/// );
/// # let _ = ignore_bots;
/// ```
#[cfg(feature = "gateway")]
pub fn event<F, Fut>(f: F) -> FromFn<point::Event, F>
where
    F: Fn(AnyEvent, EventCtx, Next<point::Event>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    from_fn(f)
}

#[cfg(feature = "gateway")]
impl<F, Fut> Middleware<point::Event> for FromFn<point::Event, F>
where
    F: Fn(AnyEvent, EventCtx, Next<point::Event>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    fn call(
        &self,
        (event, ctx): (AnyEvent, EventCtx),
        next: Next<point::Event>,
    ) -> impl Future<Output = Result> + MaybeSend {
        (self.f)(event, ctx, next)
    }
}

/// A command middleware from an async closure taking the command's
/// [`Ctx`] and the [`Next`]; see [`point::Command`] for when it runs.
///
/// ```
/// use rda::interaction::ctx::Ctx;
/// use rda::middleware;
///
/// let guild_only = middleware::command(async |ctx: Ctx, next| {
///     if ctx.guild_id().is_err() {
///         return Err(rda::Error::user("Commands work only in servers."));
///     }
///     next.run(ctx).await
/// });
/// # let _ = guild_only;
/// ```
///
/// A closure that needs a captured value (a counter, a database pool)
/// clones it into each call's future:
///
/// ```
/// use std::sync::Arc;
/// use std::sync::atomic::{AtomicU64, Ordering};
///
/// use rda::interaction::ctx::Ctx;
/// use rda::middleware::{self, Next, point};
///
/// let uses = Arc::new(AtomicU64::new(0));
/// let count = middleware::command(move |ctx: Ctx, next: Next<point::Command>| {
///     let uses = Arc::clone(&uses);
///     async move {
///         uses.fetch_add(1, Ordering::Relaxed);
///         next.run(ctx).await
///     }
/// });
/// # let _ = count;
/// ```
pub fn command<F, Fut>(f: F) -> FromFn<point::Command, F>
where
    F: Fn(Ctx, Next<point::Command>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    from_fn(f)
}

impl<F, Fut> Middleware<point::Command> for FromFn<point::Command, F>
where
    F: Fn(Ctx, Next<point::Command>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    fn call(
        &self,
        ctx: Ctx,
        next: Next<point::Command>,
    ) -> impl Future<Output = Result> + MaybeSend {
        (self.f)(ctx, next)
    }
}

/// A component middleware from an async closure taking the click's
/// [`ComponentCtx`] and the [`Next`]; see [`point::Component`] for when
/// it runs.
///
/// ```
/// use rda::interaction::component::ComponentCtx;
/// use rda::middleware;
///
/// // Buttons whose ID ends in `:locked` do nothing.
/// let locked = middleware::component(async |ctx: ComponentCtx, next| {
///     if ctx.custom_id().ends_with(":locked") {
///         return Err(rda::Error::user("This button is locked."));
///     }
///     next.run(ctx).await
/// });
/// # let _ = locked;
/// ```
pub fn component<F, Fut>(f: F) -> FromFn<point::Component, F>
where
    F: Fn(ComponentCtx, Next<point::Component>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    from_fn(f)
}

impl<F, Fut> Middleware<point::Component> for FromFn<point::Component, F>
where
    F: Fn(ComponentCtx, Next<point::Component>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    fn call(
        &self,
        ctx: ComponentCtx,
        next: Next<point::Component>,
    ) -> impl Future<Output = Result> + MaybeSend {
        (self.f)(ctx, next)
    }
}

/// A modal middleware from an async closure taking the submission's
/// [`ModalCtx`] and the [`Next`]; see [`point::Modal`] for when it runs.
///
/// ```
/// use rda::interaction::modal::ModalCtx;
/// use rda::middleware;
///
/// // Forms whose ID starts with `report:` need a server.
/// let reports = middleware::modal(async |ctx: ModalCtx, next| {
///     let report = ctx.data().is_some_and(|data| data.custom_id.starts_with("report:"));
///     if report && ctx.guild_id().is_err() {
///         return Err(rda::Error::user("Reports work only in servers."));
///     }
///     next.run(ctx).await
/// });
/// # let _ = reports;
/// ```
pub fn modal<F, Fut>(f: F) -> FromFn<point::Modal, F>
where
    F: Fn(ModalCtx, Next<point::Modal>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    from_fn(f)
}

impl<F, Fut> Middleware<point::Modal> for FromFn<point::Modal, F>
where
    F: Fn(ModalCtx, Next<point::Modal>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    fn call(
        &self,
        ctx: ModalCtx,
        next: Next<point::Modal>,
    ) -> impl Future<Output = Result> + MaybeSend {
        (self.f)(ctx, next)
    }
}

/// An autocomplete middleware from an async closure taking the request's
/// [`AutocompleteCtx`] and the [`Next`]; see [`point::Autocomplete`] for
/// when it runs.
///
/// ```
/// use rda::interaction::autocomplete::AutocompleteCtx;
/// use rda::middleware;
///
/// // No suggestions outside servers.
/// let servers_only = middleware::autocomplete(async |ctx: AutocompleteCtx, next| {
///     if ctx.guild_id().is_err() {
///         return Ok(());
///     }
///     next.run(ctx).await
/// });
/// # let _ = servers_only;
/// ```
pub fn autocomplete<F, Fut>(f: F) -> FromFn<point::Autocomplete, F>
where
    F: Fn(AutocompleteCtx, Next<point::Autocomplete>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    from_fn(f)
}

impl<F, Fut> Middleware<point::Autocomplete> for FromFn<point::Autocomplete, F>
where
    F: Fn(AutocompleteCtx, Next<point::Autocomplete>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    fn call(
        &self,
        ctx: AutocompleteCtx,
        next: Next<point::Autocomplete>,
    ) -> impl Future<Output = Result> + MaybeSend {
        (self.f)(ctx, next)
    }
}

/// An interaction middleware from an async closure taking the [`Ctx`] of
/// the use and the [`Next`]: it runs around every command (slash, context
/// menu and prefix), click, form and autocomplete request, whoever takes it;
/// see [`point::Interaction`].
///
/// ```
/// use rda::interaction::ctx::{Ctx, State};
/// use rda::middleware;
///
/// struct Blocked(Vec<u64>);
///
/// // Blocked users can use nothing of the bot, not even an open menu.
/// let blocklist = middleware::interaction(async |ctx: Ctx, next| {
///     let State(blocked) = ctx.state::<Blocked>()?;
///     if blocked.0.contains(&ctx.user_id().get()) {
///         return Err(rda::Error::user("You can't use this bot."));
///     }
///     next.run(ctx).await
/// });
/// # let _ = blocklist;
/// ```
pub fn interaction<F, Fut>(f: F) -> FromFn<point::Interaction, F>
where
    F: Fn(Ctx, Next<point::Interaction>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    from_fn(f)
}

impl<F, Fut> Middleware<point::Interaction> for FromFn<point::Interaction, F>
where
    F: Fn(Ctx, Next<point::Interaction>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result> + MaybeSend + 'static,
{
    fn call(
        &self,
        ctx: Ctx,
        next: Next<point::Interaction>,
    ) -> impl Future<Output = Result> + MaybeSend {
        (self.f)(ctx, next)
    }
}

/// An outgoing middleware from an async closure taking the [`Reply`] and
/// the [`Next`], returning the reply to send; see [`point::Outgoing`] for
/// what it covers.
///
/// ```
/// use rda::builders::{Embed, Reply};
/// use rda::middleware;
///
/// // Adds an embed with a footer to every message.
/// let signed = middleware::outgoing(async |reply: Reply, next| {
///     next.run(reply.embed(Embed::new().footer("Sent by the bot"))).await
/// });
/// # let _ = signed;
/// ```
///
/// [`Next::kind`] tells what kind of send it is. Returning an error
/// instead stops the message: nothing is sent, and the call that sent it
/// (`reply`, `followup`, `update`, `send`, `edit`) fails with that error.
pub fn outgoing<F, Fut>(f: F) -> FromFn<point::Outgoing, F>
where
    F: Fn(Reply, Next<point::Outgoing>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result<Reply>> + MaybeSend + 'static,
{
    from_fn(f)
}

impl<F, Fut> Middleware<point::Outgoing> for FromFn<point::Outgoing, F>
where
    F: Fn(Reply, Next<point::Outgoing>) -> Fut + MaybeSend + MaybeSync + 'static,
    Fut: Future<Output = Result<Reply>> + MaybeSend + 'static,
{
    fn call(
        &self,
        reply: Reply,
        next: Next<point::Outgoing>,
    ) -> impl Future<Output = Result<Reply>> + MaybeSend {
        (self.f)(reply, next)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::error::Error;

    type Log = Arc<Mutex<Vec<String>>>;

    fn logging(log: &Log, name: &'static str) -> impl Middleware<point::Outgoing> {
        let log = Arc::clone(log);
        outgoing(move |reply: Reply, next: Next<point::Outgoing>| {
            let log = Arc::clone(&log);
            async move {
                log.lock().unwrap().push(format!("{name} before"));
                let reply = next.run(reply).await;
                log.lock().unwrap().push(format!("{name} after"));
                reply
            }
        })
    }

    fn end(
        log: &Log,
    ) -> impl FnOnce(Reply) -> BoxFuture<'static, Result<Reply>> + MaybeSend + 'static {
        let log = Arc::clone(log);
        move |reply| {
            Box::pin(async move {
                log.lock().unwrap().push("end".to_owned());
                Ok(reply)
            })
        }
    }

    #[tokio::test]
    async fn middleware_run_in_registration_order_around_the_end() {
        let log = Log::default();
        let mut middlewares = Middlewares::default();
        middlewares.add(logging(&log, "first"));
        middlewares.add(logging(&log, "second"));
        let chain = middlewares.chain::<point::Outgoing>();
        assert!(!chain.is_empty());
        assert!(middlewares.chain::<point::Command>().is_empty());

        let reply = chain
            .run_with(OutgoingKind::ChannelMessage, Reply::new(), end(&log))
            .await
            .unwrap();
        assert_eq!(reply, Reply::new());
        assert_eq!(
            *log.lock().unwrap(),
            [
                "first before",
                "second before",
                "end",
                "second after",
                "first after"
            ]
        );
    }

    #[tokio::test]
    async fn each_middleware_changes_what_the_next_one_gets() {
        let mut middlewares = Middlewares::default();
        middlewares.add(outgoing(async |reply: Reply, next| {
            next.run(reply.content("changed")).await
        }));
        middlewares.add(outgoing(async |reply: Reply, next| {
            // The kind given to the chain reaches every middleware.
            assert_eq!(next.kind(), OutgoingKind::MessageEdit);
            next.run(reply.ephemeral()).await
        }));
        let reply = middlewares
            .chain::<point::Outgoing>()
            .run_with(
                OutgoingKind::MessageEdit,
                Reply::new().content("original"),
                |reply| Box::pin(async move { Ok(reply) }),
            )
            .await
            .unwrap();
        assert_eq!(reply, Reply::new().content("changed").ephemeral());
    }

    #[tokio::test]
    async fn a_middleware_that_does_not_call_next_stops_the_chain() {
        let log = Log::default();
        let mut middlewares = Middlewares::default();
        middlewares.add(logging(&log, "outer"));
        middlewares.add(outgoing(async |_: Reply, next| {
            assert_eq!(next.remaining(), 1);
            Err(Error::user("Not now."))
        }));
        middlewares.add(logging(&log, "inner"));
        let error = middlewares
            .chain::<point::Outgoing>()
            .run_with(OutgoingKind::ChannelMessage, Reply::new(), end(&log))
            .await
            .unwrap_err();
        assert_eq!(error.user_message(), Some("Not now."));
        assert_eq!(*log.lock().unwrap(), ["outer before", "outer after"]);
    }

    #[tokio::test]
    async fn an_empty_chain_runs_the_end_only() {
        let log = Log::default();
        let chain = Middlewares::default().chain::<point::Outgoing>();
        assert!(chain.is_empty());
        let reply = chain
            .run_with(OutgoingKind::ChannelMessage, Reply::new(), end(&log))
            .await
            .unwrap();
        assert_eq!(reply, Reply::new());
        assert_eq!(*log.lock().unwrap(), ["end"]);
    }
}
