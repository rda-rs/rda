//! Event handlers that run only where something, such as a plugin, is on.

use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_gateway::dispatch::Payload;
use rda_model::id::GuildId;

use super::owned::Registered;
use super::{
    Erased, ErasedPayload, ErasedSignal, Event, EventCtx, EventFn, EventImpl, Handlers,
    OversizedEvent,
};
use crate::error::Result;
use crate::setup::Owner;

/// Whether a handler runs for an event of the guild, or of none.
pub(crate) type Gate =
    Arc<dyn Fn(EventCtx, Option<GuildId>) -> BoxFuture<'static, Result<bool>> + Send + Sync>;

impl Handlers {
    /// [`add_from`](Self::add_from)s `handler`, which `gate` is asked about
    /// for every event that would run it.
    pub(crate) fn add_gated<E: Event, M>(
        &mut self,
        handler: impl EventFn<E, M>,
        owner: Owner,
        gate: &Gate,
    ) {
        let mut added = Self::default();
        added.add_from(handler, owner);
        for (kind, handlers) in added.by_kind {
            let gated = handlers.into_iter().map(|handler| gated(handler, gate));
            self.by_kind.entry(kind).or_default().extend(gated);
        }
        self.any
            .extend(added.any.into_iter().map(|handler| gated(handler, gate)));
        for Registered { call, source } in added.other {
            let gate = Arc::clone(gate);
            let gated: ErasedPayload = Arc::new(move |payload, ctx| {
                let work = call(payload, ctx.clone())?;
                Some(run(&gate, ctx, guild_of(payload), work))
            });
            self.other.push(Registered {
                call: gated,
                source,
            });
        }
        for Registered { call, source } in added.signals {
            let gate = Arc::clone(gate);
            let gated: ErasedSignal = Arc::new(move |signal, ctx| {
                let work = call(signal, ctx.clone())?;
                Some(run(&gate, ctx, None, work))
            });
            self.signals.push(Registered {
                call: gated,
                source,
            });
        }
        self.intents |= added.intents;
        self.intent_sources.extend(&added.intent_sources);
    }
}

fn gated(handler: Registered<Erased>, gate: &Gate) -> Registered<Erased> {
    let gate = Arc::clone(gate);
    let Registered { call, source } = handler;
    let call: Erased = Arc::new(move |envelope, ctx| {
        let work = call(envelope, ctx.clone())?;
        Some(run(&gate, ctx, guild_of(&envelope.payload), work))
    });
    Registered { call, source }
}

/// Runs `work`, a handler's future that has not started, if `gate` lets it.
fn run(
    gate: &Gate,
    ctx: EventCtx,
    guild: Option<GuildId>,
    work: BoxFuture<'static, Result>,
) -> BoxFuture<'static, Result> {
    let asked = gate(ctx, guild);
    Box::pin(async move { if asked.await? { work.await } else { Ok(()) } })
}

/// The guild an event belongs to, when it names one.
fn guild_of(payload: &Payload) -> Option<GuildId> {
    match payload {
        Payload::Event(dispatch) => dispatch.guild_id(),
        Payload::ParseError(failed) => failed.guild_id(),
        #[cfg(feature = "cache")]
        Payload::Cache(event) => Some(event.guild_id()),
        Payload::Lifecycle(_) => OversizedEvent::from_payload(payload)?.guild_id(),
        _ => None,
    }
}
