//! Scopes: error handlers and middleware that apply only to the
//! interactions one command, group or plugin owns.
//!
//! Every handled interaction belongs to a stack of scopes, from the
//! outside in:
//!
//! 1. the **global** scope: what is registered on the
//!    [`ClientBuilder`] or the
//!    [`Router`](super::router::Router) directly;
//! 2. the **plugin** that registered the command, component or modal
//!    (see [`App`]), and the plugins around it when
//!    plugins add plugins;
//! 3. each **group** on the subcommand path (`#[group]`,
//!    [`GroupBuilder`](super::builder::GroupBuilder)), the outermost
//!    first;
//! 4. the **command** itself (`#[command]`,
//!    [`CommandBuilder`](super::builder::CommandBuilder)).
//!
//! # Middleware order
//!
//! Middleware run outside-in in that order: the global ones first, then
//! the plugin's, the groups', and the command's last, closest to the
//! handler. Within one scope they run in registration order. The
//! command's built-in guards (permissions, checks, cooldown, concurrency
//! limit) run inside all of them. A scope's
//! [command](crate::middleware::point::Command) middleware run around
//! its commands (prefix uses included), its
//! [component](crate::middleware::point::Component) middleware around its
//! routed component clicks, its [modal](crate::middleware::point::Modal)
//! middleware around its routed modal submissions, its
//! [autocomplete](crate::middleware::point::Autocomplete) middleware
//! around its commands' autocomplete requests, and its
//! [outgoing](crate::middleware::point::Outgoing) middleware around the
//! messages sent while answering its interactions.
//!
//! # Error handler order
//!
//! A handler's error goes the other way, inside-out: to the command's
//! error handler, then each group's (the innermost first), then the
//! plugin's, then the global one, and finally the default presentation
//! ([`present_error`](super::router::present_error)). Scopes without an
//! error handler are skipped. The first error handler that returns `Ok`
//! ends the chain; one that returns
//! [`ErrorCtx::propagate`](super::router::ErrorCtx::propagate) (or any
//! error made from [`ErrorCtx::into_error`](super::router::ErrorCtx::into_error))
//! hands the error to the next.
//!
//! An error handler that fails by itself (returns an error of its own
//! without propagating) or panics is logged, and the original error goes
//! on to the next handler, so a bug in one error handler never leaves the
//! user without an answer.
//!
#![cfg_attr(
    feature = "gateway",
    doc = "[`ClientBuilder`]: crate::client::ClientBuilder"
)]
#![cfg_attr(
    not(feature = "gateway"),
    doc = "[`ClientBuilder`]: crate#feature-flags"
)]
//!
#![cfg_attr(feature = "gateway", doc = "[`App`]: crate::plugin::App")]
#![cfg_attr(not(feature = "gateway"), doc = "[`App`]: crate#feature-flags")]

use std::fmt;
use std::sync::Arc;

use super::router::ErrorHandler;
use crate::middleware::{Chain, Invocation, Middleware, Middlewares, ScopedInvocation};

/// The error handler and middleware of one command, group or plugin. See
/// the [module documentation](self) for the order they run in.
///
/// Build one with [`new`](Self::new) and the chain methods; commands and
/// groups get theirs from the `on_error` and `middleware` keys or their
/// builders, plugins from [`App::on_error`]
/// and [`App::middleware`]. Cloning is
/// cheap: the handler and middleware are shared.
///
/// ```
/// use rda::interaction::ctx::Ctx;
/// use rda::interaction::router::ErrorCtx;
/// use rda::interaction::scope::Scope;
/// use rda::middleware;
///
/// let scope = Scope::new()
///     .on_error(async |ctx: ErrorCtx| {
///         if ctx.error().is_user() {
///             return ctx.propagate();
///         }
///         ctx.reply_default().await;
///         Ok(())
///     })
///     .middleware(middleware::command(async |ctx: Ctx, next| next.run(ctx).await));
/// assert!(!scope.is_empty());
/// ```
///
#[cfg_attr(
    feature = "gateway",
    doc = "[`App::on_error`]: crate::plugin::App::on_error"
)]
#[cfg_attr(
    not(feature = "gateway"),
    doc = "[`App::on_error`]: crate#feature-flags"
)]
#[cfg_attr(
    feature = "gateway",
    doc = "[`App::middleware`]: crate::plugin::App::middleware"
)]
#[cfg_attr(
    not(feature = "gateway"),
    doc = "[`App::middleware`]: crate#feature-flags"
)]
#[derive(Clone, Default)]
#[must_use]
pub struct Scope {
    on_error: Option<Arc<dyn ErrorHandler>>,
    middlewares: Middlewares,
    /// Whether any middleware was added, so empty scopes are skipped.
    has_middleware: bool,
}

impl fmt::Debug for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scope")
            .field("on_error", &self.on_error.is_some())
            .field("middlewares", &self.middlewares)
            .finish()
    }
}

impl Scope {
    /// An empty scope: no error handler, no middleware.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the scope's error handler, replacing an earlier one. It gets
    /// the errors of the interactions the scope owns before the error
    /// handlers of the scopes around it.
    pub fn on_error(mut self, handler: impl ErrorHandler) -> Self {
        self.set_on_error(handler);
        self
    }

    /// Adds a middleware after the scope's earlier ones of its point. It
    /// runs only for the interactions the scope owns, inside the
    /// middleware of the scopes around it.
    ///
    /// Event middleware cannot be scoped: events belong to no command, so
    /// [`point::Event`](crate::middleware::point::Event) is not accepted
    /// here.
    pub fn middleware<I: ScopedInvocation>(mut self, middleware: impl Middleware<I>) -> Self {
        self.add_middleware(middleware);
        self
    }

    /// Whether the scope has neither an error handler nor middleware.
    pub fn is_empty(&self) -> bool {
        self.on_error.is_none() && !self.has_middleware
    }

    /// [`on_error`](Self::on_error) through `&mut`.
    pub(crate) fn set_on_error(&mut self, handler: impl ErrorHandler) {
        self.on_error = Some(Arc::new(handler));
    }

    /// [`middleware`](Self::middleware) through `&mut`.
    pub(crate) fn add_middleware<I: ScopedInvocation>(&mut self, middleware: impl Middleware<I>) {
        self.add_any_middleware(middleware);
    }

    /// Adds a middleware of any point; the caller makes sure it is one
    /// that can be scoped (event middleware runs only in the scope of a
    /// plugin).
    pub(crate) fn add_any_middleware<I: Invocation>(&mut self, middleware: impl Middleware<I>) {
        self.middlewares.add(middleware);
        self.has_middleware = true;
    }

    /// The error handler, if one is set.
    pub(crate) fn error_handler(&self) -> Option<&Arc<dyn ErrorHandler>> {
        self.on_error.as_ref()
    }

    /// The event middleware, which only the scope of a plugin can have.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(crate) fn event_chain(&self) -> Chain<crate::middleware::point::Event> {
        self.middlewares.chain()
    }

    /// The scope's middleware of point `I`.
    pub(crate) fn chain<I: ScopedInvocation>(&self) -> Chain<I> {
        self.middlewares.chain()
    }
}
