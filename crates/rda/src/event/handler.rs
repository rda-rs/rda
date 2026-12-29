//! What can handle an event.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_gateway::dispatch::{Envelope, Payload};
use rda_http::client::Http;
use rda_model::gateway::{EventKind, Intents};

use super::owned::{self, Registered, Source, Surroundings};
use super::sealed::ClientSignal;
use super::{Event, EventCtx, event_name, intents_of};
use crate::context::FromContext;
use crate::error::{Error, Result};
use crate::interaction::ctx::States;
use crate::interaction::needs::{Needs, StateNeeds};
use crate::middleware::{Chain, point};
use crate::setup::Owner;

/// A value an event handler can take after the event: [`EventCtx`],
/// [`State<T>`], [`Http`], a type of your own that implements
/// [`FromContext`], or `Option` of one of these. Implement this trait only for a value that needs the
/// [`EventCtx`] itself, such as its shard, or that makes a request.
///
/// [`State<T>`]: crate::interaction::ctx::State
#[diagnostic::on_unimplemented(
    message = "an event handler can't take `{Self}`",
    label = "not available in an event handler",
    note = "after the event, a handler takes up to six of `EventCtx`, `State<T>`, `Http`, and with the \
            `cache` feature `Arc<Cache>` and `Resolver`; `Ctx` is only for commands. Implement \
            `FromContext` for a type of your own"
)]
pub trait FromEventCtx: Sized + Send {
    /// Builds the value for one event.
    ///
    /// # Errors
    ///
    /// Any [`Error`]; the handler does not run, and the error goes to
    /// [`on_event_error`](crate::client::ClientBuilder::on_event_error).
    fn from_event_ctx(ctx: &EventCtx) -> impl Future<Output = Result<Self>> + Send;

    /// Names the shared values the parameter cannot do without, for the
    /// warning when the bot is built. Not a public API.
    #[doc(hidden)]
    fn needs_states(needs: &mut StateNeeds) {
        let _ = needs;
    }
}

impl FromEventCtx for EventCtx {
    async fn from_event_ctx(ctx: &EventCtx) -> Result<Self> {
        Ok(ctx.clone())
    }
}

/// What every context has: [`State<T>`], the REST client, the cache, the
/// resolver and your own [`FromContext`] types.
///
/// [`State<T>`]: crate::interaction::ctx::State
impl<T: FromContext + Send> FromEventCtx for T {
    async fn from_event_ctx(ctx: &EventCtx) -> Result<Self> {
        T::from_context(ctx)
    }

    fn needs_states(needs: &mut StateNeeds) {
        <T as FromContext>::needs_states(needs);
    }
}

/// `None` when there is no such value, as `Option<State<T>>` is when no `T`
/// was provided.
impl<T: FromEventCtx> FromEventCtx for Option<T> {
    async fn from_event_ctx(ctx: &EventCtx) -> Result<Self> {
        T::from_event_ctx(ctx)
            .await
            .map(Some)
            .or_else(Error::absent)
    }
}

/// An async function usable as an event handler: an [`Event`] followed by
/// up to six [`FromEventCtx`] values, returning [`Result`]. `Marker` tells
/// the forms apart and is inferred.
#[diagnostic::on_unimplemented(
    message = "this is not an event handler",
    label = "expected `async |event: SomeEvent, ..| -> Result`",
    note = "an event handler is an async function or closure that takes the event first, such as \
            `message: MessageCreate`, then up to six values such as `EventCtx` or `State<T>`, and \
            returns `Result` (end it with `Ok(())`)"
)]
pub trait EventFn<E: Event, Marker>: Send + Sync + 'static {
    /// Builds the parameters and runs the handler.
    fn call(self: Arc<Self>, event: E, ctx: EventCtx) -> BoxFuture<'static, Result>;

    /// Names the shared values the handler cannot run without, for the
    /// warning when the bot is built. Not a public API.
    #[doc(hidden)]
    fn needs_states(needs: &mut StateNeeds)
    where
        Self: Sized,
    {
        let _ = needs;
    }
}

/// What `_handler` cannot run without.
fn needs_of<E: Event, M, H: EventFn<E, M>>(_handler: &H) -> StateNeeds {
    let mut needs = StateNeeds::of("");
    H::needs_states(&mut needs);
    needs
}

macro_rules! event_fn {
    ($($param:ident),*) => {
        impl<E, F, Fut, $($param,)*> EventFn<E, fn(E, $($param,)*)> for F
        where
            E: Event,
            F: Fn(E, $($param,)*) -> Fut + Send + Sync + 'static,
            Fut: Future<Output = Result> + Send + 'static,
            $($param: FromEventCtx + 'static,)*
        {
            #[allow(non_snake_case, unused_variables)]
            fn call(self: Arc<Self>, event: E, ctx: EventCtx) -> BoxFuture<'static, Result> {
                Box::pin(async move {
                    $(let $param = <$param as FromEventCtx>::from_event_ctx(&ctx).await?;)*
                    self(event, $($param,)*).await
                })
            }

            #[allow(unused_variables)]
            fn needs_states(needs: &mut StateNeeds) {
                $(<$param as FromEventCtx>::needs_states(needs);)*
            }
        }
    };
}

event_fn!();

event_fn!(A);

event_fn!(A, B);

event_fn!(A, B, C);

event_fn!(A, B, C, D);

event_fn!(A, B, C, D, G);

event_fn!(A, B, C, D, G, H);

/// The `E` in `envelope`, if it holds one, with the client's parts.
pub(super) fn event_in<E: Event>(
    envelope: &Envelope,
    http: &Http,
    outgoing: &Chain<point::Outgoing>,
) -> Option<E> {
    Some(E::from_envelope(envelope)?.with_http(http, outgoing))
}

pub(super) type Erased =
    Arc<dyn Fn(&Envelope, EventCtx) -> Option<BoxFuture<'static, Result>> + Send + Sync>;

/// The registered event handlers, by event kind.
#[derive(Clone, Default)]
pub(crate) struct Handlers {
    pub(super) by_kind: HashMap<EventKind, Vec<Registered<Erased>>>,
    pub(super) any: Vec<Registered<Erased>>,
    /// The kinds with a handler whose event can carry the value before it.
    with_old: HashSet<EventKind>,
    /// Handlers of events made from other payloads (cache events,
    /// unknown dispatches).
    pub(super) other: Vec<Registered<Erased>>,
    /// Handlers of the client's own signals.
    pub(super) signals: Vec<Registered<ErasedSignal>>,
    pub(super) intents: Intents,
    /// Which handlers asked for the privileged intents.
    pub(super) intent_sources: crate::client::intent_sources::IntentSources,
    /// Who hears of the handlers' errors, by plugin scope.
    pub(super) failures: HashMap<Option<usize>, owned::OnFailure>,
    /// What applies to the handlers of each plugin; empty before
    /// [`settle`](Self::settle).
    pub(super) surroundings: Surroundings,
    /// The shared values the handlers cannot run without.
    needs: Needs,
    /// Whether a handler takes `GuildLeft`.
    pub(super) stores_guilds: bool,
}

pub(super) type ErasedSignal =
    Arc<dyn Fn(ClientSignal, EventCtx) -> Option<BoxFuture<'static, Result>> + Send + Sync>;

impl Handlers {
    /// Whether there are none.
    #[cfg(feature = "http-mode")]
    pub(crate) fn is_empty(&self) -> bool {
        self.by_kind.is_empty()
            && self.any.is_empty()
            && self.other.is_empty()
            && self.signals.is_empty()
    }

    /// Adds a handler of the bot itself.
    pub(crate) fn add<E: Event, M>(&mut self, handler: impl EventFn<E, M>) {
        self.add_from(handler, Owner::default());
    }

    /// Adds a handler that `owner` registered.
    pub(crate) fn add_from<E: Event, M>(&mut self, handler: impl EventFn<E, M>, owner: Owner) {
        let source = Source {
            owner,
            handler: std::any::type_name_of_val(&handler),
        };
        self.needs.add(needs_of::<E, M, _>(&handler), |_| {
            let event = event_name::<E>();
            format!("the `{event}` handler `{}`", source.handler)
        });
        let handler = Arc::new(handler);
        let of_plugin = owner
            .plugin
            .map_or_else(String::new, |plugin| format!(" of the plugin `{plugin}`"));
        self.intent_sources.add(
            intents_of::<E>(),
            format!("the `{}` handler{of_plugin}", event_name::<E>()),
        );
        self.stores_guilds |= E::STORES_GUILDS;
        if !E::DISPATCH {
            let for_signals = Arc::clone(&handler);
            let call: ErasedSignal = Arc::new(move |signal, ctx| {
                let event = E::from_client(signal)?.with_http(&ctx.http, &ctx.outgoing);
                Some(Arc::clone(&for_signals).call(event, ctx))
            });
            self.signals.push(Registered { call, source });
            let call: Erased = Arc::new(move |envelope, ctx| {
                let event = event_in::<E>(envelope, &ctx.http, &ctx.outgoing)?;
                Some(Arc::clone(&handler).call(event, ctx))
            });
            self.other.push(Registered { call, source });
            self.intents |= intents_of::<E>();
            return;
        }
        let call: Erased = Arc::new(move |envelope: &Envelope, ctx: EventCtx| {
            let Payload::Event(dispatch) = &envelope.payload else {
                return None;
            };
            if ctx.own_message && !E::OWN_MESSAGES {
                return None;
            }
            let event =
                E::from_shared(dispatch, &envelope.shared)?.with_http(&ctx.http, &ctx.outgoing);
            #[cfg(feature = "cache")]
            let event = match &envelope.old {
                Some(old) => event.with_old(old),
                None => event,
            };
            Some(Arc::clone(&handler).call(event, ctx))
        });
        let erased = Registered { call, source };
        if E::KINDS.is_empty() {
            self.any.push(erased);
        } else {
            if E::HAS_OLD {
                self.with_old.extend(E::KINDS);
            }
            for kind in E::KINDS {
                self.by_kind.entry(*kind).or_default().push(erased.clone());
            }
            self.intents |= intents_of::<E>();
        }
    }

    /// Which handlers asked for the privileged intents.
    pub(crate) fn intent_sources(&self) -> &crate::client::intent_sources::IntentSources {
        &self.intent_sources
    }

    /// A warning for each handler that takes a `State<T>` not in `states`.
    pub(crate) fn missing_states(&self, states: &States) -> Vec<String> {
        self.needs.missing(states)
    }

    /// The intents the handlers need.
    pub(crate) fn intents(&self) -> Intents {
        self.intents
    }

    /// Whether a handler for dispatches of `kind` is registered (handlers
    /// of every dispatch, [`AnyEvent`], do not count).
    #[cfg_attr(not(feature = "cache"), allow(dead_code))]
    pub(crate) fn handles(&self, kind: EventKind) -> bool {
        self.by_kind.contains_key(&kind)
    }

    /// Whether a handler for dispatches of `kind` is registered whose event
    /// can carry the value before it.
    #[cfg(feature = "cache")]
    pub(crate) fn takes_old(&self, kind: EventKind) -> bool {
        self.with_old.contains(&kind)
    }
}
