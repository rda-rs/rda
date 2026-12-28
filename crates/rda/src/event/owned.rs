//! Whose an event handler is: the plugin that registered it is named in
//! reports, its middleware runs around the handler, and it hears of the
//! handler's errors first.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::Arc;

use rda_base::rt::BoxFuture;

use super::{AnyEvent, EventCtx, Handlers};
use crate::error::{Error, Result};
use crate::interaction::router::Router;
use crate::middleware::{Chain, point};
use crate::setup::Owner;

/// Where a handler comes from.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Source {
    pub(super) owner: Owner,
    /// The type name of the handler, which has its function's path.
    pub(super) handler: &'static str,
}

/// A registered handler.
#[derive(Clone)]
pub(super) struct Registered<F> {
    pub(super) call: F,
    pub(super) source: Source,
}

impl<F> Registered<F> {
    /// What to run: `run`, made by this handler for an event it takes.
    pub(super) fn work(&self, run: Option<BoxFuture<'static, Result>>) -> Option<Work> {
        let source = self.source;
        run.map(|run| Work { run, source })
    }
}

/// A handler that is about to run.
pub(super) struct Work {
    pub(super) run: BoxFuture<'static, Result>,
    pub(super) source: Source,
}

/// Hears of the errors of event handlers.
pub(crate) type OnFailure = Arc<dyn Fn(EventErrorCtx) -> BoxFuture<'static, Result> + Send + Sync>;

/// `handler` as an [`OnFailure`].
pub(crate) fn on_failure<F, Fut>(handler: F) -> OnFailure
where
    F: Fn(EventErrorCtx) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result> + Send + 'static,
{
    Arc::new(move |ctx| Box::pin(handler(ctx)))
}

/// What applies to the handlers of a plugin.
#[derive(Default)]
struct Around {
    /// The middleware of the plugin, inside those of the plugins around it.
    middleware: Chain<point::Event>,
    /// Who hears of errors, the innermost first, the bot last.
    failures: Vec<OnFailure>,
}

/// What applies to the handlers, by the plugin scope they are from.
#[derive(Clone, Default)]
pub(super) struct Surroundings(Arc<HashMap<Option<usize>, Around>>);

impl Surroundings {
    /// Who hears of an error of `source`, in order.
    pub(super) fn failures(&self, source: Source) -> &[OnFailure] {
        self.0
            .get(&source.owner.scope)
            .map_or(&[][..], |around| around.failures.as_slice())
    }

    fn middleware(&self, source: Source) -> Option<&Chain<point::Event>> {
        let around = self.0.get(&source.owner.scope)?;
        (!around.middleware.is_empty()).then_some(&around.middleware)
    }

    /// Whether a middleware of a plugin runs around one of `work`.
    pub(super) fn have_middleware(&self, work: &[Work]) -> bool {
        !self.0.is_empty()
            && work
                .iter()
                .any(|work| self.middleware(work.source).is_some())
    }

    /// Puts `work` inside the middleware of its plugin, which gets `input`.
    pub(super) fn wrap(&self, work: Work, input: &(AnyEvent, EventCtx)) -> Work {
        let Some(middleware) = self.middleware(work.source) else {
            return work;
        };
        let handler = work.run;
        Work {
            // As with the bot's middleware, the handler gets the event as
            // Discord sent it.
            run: middleware.run(input.clone(), move |_| handler),
            source: work.source,
        }
    }
}

impl Handlers {
    /// Makes `handler` hear of the errors of the handlers of `scope` and
    /// what is inside it; `None` is the bot. A second one replaces it: `true`.
    pub(crate) fn set_on_failure(&mut self, scope: Option<usize>, handler: OnFailure) -> bool {
        self.failures.insert(scope, handler).is_some()
    }

    /// Works out what applies to each plugin's handlers, now that every
    /// plugin is set up in `router`.
    pub(crate) fn settle(&mut self, router: &Router) {
        let mut surroundings = HashMap::new();
        for scope in std::iter::once(None).chain(router.plugin_indexes().map(Some)) {
            let path = router.scope_path(scope);
            let inside_out = path.iter().rev().copied().map(Some).chain([None]);
            let around = Around {
                failures: inside_out
                    .filter_map(|scope| self.failures.get(&scope).cloned())
                    .collect(),
                middleware: router.plugin_event_chain(&path),
            };
            if !around.failures.is_empty() || !around.middleware.is_empty() {
                surroundings.insert(scope, around);
            }
        }
        self.surroundings = Surroundings(Arc::new(surroundings));
    }
}

/// An error of an event handler, for
/// [`ClientBuilder::on_event_error`](crate::client::ClientBuilder::on_event_error)
/// and [`App::on_event_error`](crate::plugin::App::on_event_error).
///
/// The handler may have returned the error, panicked or run longer than its
/// [limit](crate::client::ClientBuilder::event_handler_timeout); the last
/// one is an [`ErrorKind::HandlerTimeout`](crate::error::ErrorKind::HandlerTimeout).
pub struct EventErrorCtx {
    pub(super) error: Error,
    pub(super) event: Arc<str>,
    pub(super) source: Source,
    pub(super) ctx: EventCtx,
}

impl EventErrorCtx {
    /// The error.
    pub fn error(&self) -> &Error {
        &self.error
    }

    /// The event's Discord name, such as `MESSAGE_CREATE`. The client's own
    /// events have a name in the same style.
    pub fn event(&self) -> &str {
        &self.event
    }

    /// The [name](crate::plugin::Plugin::name) of the plugin that registered
    /// the handler; `None` for the bot's own handlers and for an event
    /// middleware.
    pub fn plugin(&self) -> Option<&'static str> {
        self.source.owner.plugin
    }

    /// The type name of the handler, which has the path of its function,
    /// such as `my_bot::levels::count_message`; for a closure that of the
    /// function around it, and `{{closure}}`. Empty for an event middleware.
    ///
    /// It is meant for people: how it looks can change with the Rust
    /// version.
    pub fn handler(&self) -> &'static str {
        self.source.handler
    }

    /// The context the handler had: the shared values and the REST client.
    /// Pass it to the message helpers, as in `channel.send(ctx.ctx(), ..)`.
    pub fn ctx(&self) -> &EventCtx {
        &self.ctx
    }

    /// Hands the error on, as if this handler were not there: `return
    /// ctx.propagate()` for an error it does not deal with. The plugin
    /// around this one hears of it next, then the bot, and last it is
    /// logged.
    ///
    /// # Errors
    ///
    /// Always: the error itself.
    pub fn propagate(self) -> Result {
        Err(self.error)
    }

    /// The error, to hand on with more
    /// [context](crate::error::ResultExt) or to keep.
    pub fn into_error(self) -> Error {
        self.error
    }
}

impl fmt::Debug for EventErrorCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventErrorCtx")
            .field("error", &self.error)
            .field("event", &self.event)
            .field("plugin", &self.plugin())
            .field("handler", &self.handler())
            .finish_non_exhaustive()
    }
}
