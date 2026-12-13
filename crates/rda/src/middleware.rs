//! Middleware: code that runs around every event, command, component
//! click or outgoing reply, in one place instead of in each handler.
//!
//! A middleware gets the input of one call and a [`Next`]. It can look at
//! the input, do something before, call [`Next::run`] to go on to the next
//! middleware (and finally the handler), do something after, or not call
//! it at all to stop the call. Register one with
//! [`ClientBuilder::middleware`](crate::client::ClientBuilder::middleware)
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
//!     // Runs around every slash and context-menu command.
//!     .middleware(middleware::command(async |ctx: Ctx, next| {
//!         let name = ctx.interaction().core.name.clone();
//!         let result = next.run(ctx).await;
//!         if result.is_err() {
//!             // log `name` here
//!         }
//!         let _ = name;
//!         result
//!     }))
//!     // Changes every interaction reply before it is sent.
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
//! | [`point::Command`] | [`command`] | [`Ctx`] | a slash or context-menu command |
//! | [`point::Component`] | [`component`] | [`ComponentCtx`] | a routed component click |
//! | [`point::Outgoing`] | [`outgoing`] | [`Reply`] | each interaction reply, before it is sent |
//!
//! # Order
//!
//! Middleware of one point run in registration order: the first one
//! registered is the outermost, so it sees the input first and the result
//! last. Command middleware run outside the command's own checks,
//! cooldown and concurrency limit, so they also see the uses those
//! reject.
//!
//! # Stopping a call
//!
//! A middleware that returns without calling [`Next::run`] stops the call:
//! the later middleware and the handler do not run. What happens then
//! depends on what it returns:
//!
//! - `Err(error)`: the error goes where a handler's error goes. For a
//!   command or click, the [error handler](crate::client::ClientBuilder::on_error)
//!   or the default answer, so a user error such as
//!   `Err(Error::user("Commands are paused."))` is shown to the user. For
//!   an event, [`on_event_error`](crate::client::ClientBuilder::on_event_error).
//!   For an outgoing reply, the reply is not sent and the call that sent
//!   it fails with the error.
//! - `Ok(..)`: the call ends quietly. A command or click that was not
//!   answered gets the same short note as a handler that returned without
//!   answering.
//!
//! A middleware that panics is treated like a handler that panics.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::marker::PhantomData;
use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_http::builders::Reply;

use crate::error::Result;
use crate::event::{AnyEvent, EventCtx};
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::Ctx;

/// The points a middleware can run at, one type each. They are only used
/// as type parameters: [`Middleware<point::Command>`](Middleware) is a
/// command middleware, [`Next<point::Command>`](Next) its way on.
pub mod point {
    /// Around the handlers of each gateway event. Input: the event as an
    /// [`AnyEvent`](crate::event::AnyEvent) and its
    /// [`EventCtx`](crate::event::EventCtx); output: nothing.
    ///
    /// The chain runs once per event that has at least one handler, around
    /// all of that event's handlers, so stopping it skips them all. It
    /// does not run for the bot's own messages (which reach no handler by
    /// default), for events made by the cache
    /// ([`ChannelHidden`](crate::event::ChannelHidden),
    /// [`ChannelRevealed`](crate::event::ChannelRevealed)) or for
    /// [`UnknownEvent`](crate::event::UnknownEvent). Event streams, waits
    /// and collectors see events before middleware do and are not
    /// affected by them.
    ///
    /// The handlers always get the event Discord sent: the value a
    /// middleware passes to [`Next::run`](super::Next::run) only reaches
    /// the later middleware.
    #[derive(Debug)]
    pub enum Event {}

    /// Around each slash or context-menu command. Input: the command's
    /// [`Ctx`](crate::interaction::ctx::Ctx); output: nothing.
    ///
    /// Runs outside the command's checks, cooldown and concurrency limit.
    /// Does not run for autocomplete requests.
    #[derive(Debug)]
    pub enum Command {}

    /// Around each routed component click (a `#[component]` handler or a
    /// [`Router::component`](crate::interaction::router::Router::component)
    /// route). Input: the click's
    /// [`ComponentCtx`](crate::interaction::component::ComponentCtx);
    /// output: nothing.
    ///
    /// Clicks taken by a [`View`](crate::interaction::view) or by a
    /// handler waiting for them do not pass through it.
    #[derive(Debug)]
    pub enum Component {}

    /// Around each interaction reply, before it is checked against
    /// Discord's limits and sent. Input and output: the
    /// [`Reply`](crate::builders::Reply), so a middleware can change it
    /// and pass the changed reply on.
    ///
    /// Covers every message an interaction's
    /// [`Responder`](crate::interaction::Responder) sends with `reply`,
    /// `followup` or `update`: what handlers send through their context,
    /// the default error answers and the automatic notes. Messages sent
    /// to a channel by ID or as a reply to a gateway message do not pass
    /// through it.
    #[derive(Debug)]
    pub enum Outgoing {}
}

mod sealed {
    /// Keeps the set of points closed: only the types in `point` are
    /// points.
    #[allow(unreachable_pub)]
    pub trait Sealed {}

    impl Sealed for super::point::Event {}
    impl Sealed for super::point::Command {}
    impl Sealed for super::point::Component {}
    impl Sealed for super::point::Outgoing {}
}

/// A point a middleware can run at: what goes into the chain and what
/// comes out. Implemented by the types in [`point`] only.
pub trait Invocation: sealed::Sealed + Send + Sync + 'static {
    /// What each middleware and finally the handler get.
    type Input: Send + 'static;
    /// What the chain gives back on success.
    type Output: Send + 'static;
}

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

impl Invocation for point::Outgoing {
    type Input = Reply;
    type Output = Reply;
}

/// Code that runs around the calls of one point `I` (see [`point`]).
///
/// Most middleware are closures made into one with [`event`], [`command`],
/// [`component`] or [`outgoing`]. Implement the trait for a type that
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
pub trait Middleware<I: Invocation>: Send + Sync + 'static {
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
    ) -> impl Future<Output = Result<I::Output>> + Send;
}

/// One step of a chain, type-erased.
type Layer<I> = Arc<
    dyn Fn(
            <I as Invocation>::Input,
            Next<I>,
        ) -> BoxFuture<'static, Result<<I as Invocation>::Output>>
        + Send
        + Sync,
>;

/// What runs after the last middleware: the handler.
type End<I> = Box<
    dyn FnOnce(<I as Invocation>::Input) -> BoxFuture<'static, Result<<I as Invocation>::Output>>
        + Send,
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
            },
        )
    }

    /// How many middleware are left before the handler.
    pub fn remaining(&self) -> usize {
        self.layers.len().saturating_sub(self.index)
    }
}

impl<I: Invocation> fmt::Debug for Next<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Next")
            .field("remaining", &self.remaining())
            .finish_non_exhaustive()
    }
}

/// The registered middleware of one point, in order.
pub(crate) struct Chain<I: Invocation> {
    layers: Arc<[Layer<I>]>,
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

impl<I: Invocation> Chain<I> {
    /// Whether no middleware is registered (callers skip the chain then).
    pub(crate) fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    /// Runs the chain with `input`, ending in `end`.
    pub(crate) fn run(
        &self,
        input: I::Input,
        end: impl FnOnce(I::Input) -> BoxFuture<'static, Result<I::Output>> + Send + 'static,
    ) -> BoxFuture<'static, Result<I::Output>> {
        Next {
            layers: Arc::clone(&self.layers),
            index: 0,
            end: Box::new(end),
        }
        .run(input)
    }
}

/// Every registered middleware, by point.
#[derive(Clone, Default)]
pub(crate) struct Middlewares(HashMap<TypeId, Arc<dyn Any + Send + Sync>>);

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
/// [`component`] or [`outgoing`]; `I` is its point.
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
///             && message.author.bot == Some(true)
///         {
///             return Ok(());
///         }
///         next.run((event, ctx)).await
///     },
/// );
/// # let _ = ignore_bots;
/// ```
pub fn event<F, Fut>(f: F) -> FromFn<point::Event, F>
where
    F: Fn(AnyEvent, EventCtx, Next<point::Event>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result> + Send + 'static,
{
    from_fn(f)
}

impl<F, Fut> Middleware<point::Event> for FromFn<point::Event, F>
where
    F: Fn(AnyEvent, EventCtx, Next<point::Event>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result> + Send + 'static,
{
    fn call(
        &self,
        (event, ctx): (AnyEvent, EventCtx),
        next: Next<point::Event>,
    ) -> impl Future<Output = Result> + Send {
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
    F: Fn(Ctx, Next<point::Command>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result> + Send + 'static,
{
    from_fn(f)
}

impl<F, Fut> Middleware<point::Command> for FromFn<point::Command, F>
where
    F: Fn(Ctx, Next<point::Command>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result> + Send + 'static,
{
    fn call(&self, ctx: Ctx, next: Next<point::Command>) -> impl Future<Output = Result> + Send {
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
    F: Fn(ComponentCtx, Next<point::Component>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result> + Send + 'static,
{
    from_fn(f)
}

impl<F, Fut> Middleware<point::Component> for FromFn<point::Component, F>
where
    F: Fn(ComponentCtx, Next<point::Component>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result> + Send + 'static,
{
    fn call(
        &self,
        ctx: ComponentCtx,
        next: Next<point::Component>,
    ) -> impl Future<Output = Result> + Send {
        (self.f)(ctx, next)
    }
}

/// An outgoing middleware from an async closure taking the [`Reply`] and
/// the [`Next`], returning the reply to send; see [`point::Outgoing`] for
/// what it covers.
///
/// ```
/// use rda::builders::Reply;
/// use rda::middleware;
/// use rda_http::api::{RichEmbed, RichEmbedFooter};
///
/// // Adds an embed with a footer to every message.
/// let signed = middleware::outgoing(async |reply: Reply, next| {
///     let footer = RichEmbedFooter::new().text("Sent by the bot");
///     next.run(reply.embed(RichEmbed::new().footer(footer))).await
/// });
/// # let _ = signed;
/// ```
///
/// Returning an error instead stops the reply: nothing is sent, and the
/// `reply`, `followup` or `update` call fails with that error.
pub fn outgoing<F, Fut>(f: F) -> FromFn<point::Outgoing, F>
where
    F: Fn(Reply, Next<point::Outgoing>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Reply>> + Send + 'static,
{
    from_fn(f)
}

impl<F, Fut> Middleware<point::Outgoing> for FromFn<point::Outgoing, F>
where
    F: Fn(Reply, Next<point::Outgoing>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Reply>> + Send + 'static,
{
    fn call(
        &self,
        reply: Reply,
        next: Next<point::Outgoing>,
    ) -> impl Future<Output = Result<Reply>> + Send {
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

    fn end(log: &Log) -> impl FnOnce(Reply) -> BoxFuture<'static, Result<Reply>> + Send + 'static {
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

        let reply = chain.run(Reply::new(), end(&log)).await.unwrap();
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
            next.run(reply.ephemeral()).await
        }));
        let reply = middlewares
            .chain::<point::Outgoing>()
            .run(Reply::new().content("original"), |reply| {
                Box::pin(async move { Ok(reply) })
            })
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
            .run(Reply::new(), end(&log))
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
        let reply = chain.run(Reply::new(), end(&log)).await.unwrap();
        assert_eq!(reply, Reply::new());
        assert_eq!(*log.lock().unwrap(), ["end"]);
    }
}
