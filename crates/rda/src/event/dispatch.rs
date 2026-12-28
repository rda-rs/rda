//! Handing an event to its handlers, the waiters and the flows.

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_gateway::dispatch::{Envelope, Lifecycle, Payload};
use rda_http::client::Http;
use rda_model::gateway::{DedupKey, DispatchEvent, EventKind};
use rda_model::id::UserId;
use tokio::sync::mpsc::UnboundedSender;
use tracing::Instrument as _;

use super::left::GuildLeft;
use super::owned::{EventErrorCtx, Source, Surroundings, Work};
use super::sealed::{ClientSignal, EventImpl};
use super::{
    AnyEvent, Event, EventCtx, EventStream, EventWaiters, Handlers, audit, end_waits_on_deleted,
    event_in, run, shard,
};
use crate::departures::{Note, Told};
use crate::error::{Error, Result};
use crate::executor::EventHandler;
use crate::interaction::ctx::{State, States};
use crate::middleware::{Chain, point};

/// Runs the handlers for each event the executor hands over.
pub(crate) struct Dispatcher {
    handlers: Handlers,
    http: Option<Http>,
    states: States,
    own: OwnMessages,
    /// What bounds the handlers of this run; `None` before one starts.
    limits: Option<run::Limits>,
    /// Hears when the handlers are done with a guild the bot left.
    guild_notes: Option<UnboundedSender<Note>>,
    /// The event middleware.
    middleware: Chain<point::Event>,
    /// The outgoing middleware, for the message helpers of contexts and
    /// events.
    outgoing: Chain<point::Outgoing>,
    /// The open [`EventStream`]s; each returns `false` once closed.
    streams: Arc<std::sync::Mutex<Vec<Sink>>>,
    /// The kinds of events that failed to parse at least once, so each is
    /// logged at WARN only the first time.
    parse_failure_kinds: Arc<std::sync::Mutex<HashSet<EventKind>>>,
    /// How many known dispatches failed to parse.
    parse_failures: Arc<AtomicU64>,
}

/// Gets each event, and whether it is a message of the bot itself that the
/// client leaves out.
type Sink = Box<dyn Fn(&Envelope, bool, &Http, &Chain<point::Outgoing>) -> bool + Send + Sync>;

/// How many events an [`EventStream`] holds before it drops new ones.
pub const STREAM_CAPACITY: usize = 256;

impl Dispatcher {
    pub(crate) fn new(
        handlers: Handlers,
        states: States,
        include_own_messages: bool,
        middleware: Chain<point::Event>,
        outgoing: Chain<point::Outgoing>,
    ) -> Self {
        Self {
            handlers,
            http: None,
            states,
            own: OwnMessages {
                included: include_own_messages,
                bot: Arc::default(),
                application: Arc::default(),
            },
            limits: None,
            guild_notes: None,
            middleware,
            outgoing,
            streams: Arc::default(),
            parse_failures: Arc::default(),
            parse_failure_kinds: Arc::default(),
        }
    }

    /// Whether the client has to keep its guilds in the store for a handler.
    pub(crate) fn stores_guilds(&self) -> bool {
        self.handlers.stores_guilds
    }

    /// A dispatcher for one run, answering with `http`.
    pub(crate) fn with_http(&self, http: Http) -> Self {
        Self {
            handlers: self.handlers.clone(),
            http: Some(http),
            states: self.states.clone(),
            own: self.own.clone(),
            limits: self.limits.clone(),
            guild_notes: self.guild_notes.clone(),
            middleware: self.middleware.clone(),
            outgoing: self.outgoing.clone(),
            streams: Arc::clone(&self.streams),
            parse_failures: Arc::clone(&self.parse_failures),
            parse_failure_kinds: Arc::clone(&self.parse_failure_kinds),
        }
    }

    /// This dispatcher with what bounds its handlers.
    pub(crate) fn with_limits(self, limits: run::Limits) -> Self {
        Self {
            limits: Some(limits),
            ..self
        }
    }

    /// This dispatcher, telling `notes` when the handlers of
    /// [`GuildLeft`] are done.
    pub(crate) fn with_guild_notes(self, notes: UnboundedSender<Note>) -> Self {
        Self {
            guild_notes: Some(notes),
            ..self
        }
    }

    /// Which messages are the bot's own and left out.
    pub(crate) fn own_messages(&self) -> &OwnMessages {
        &self.own
    }

    /// How long all handlers of one event may take together when each may
    /// work for `limit`, with the same time for the middleware.
    pub(crate) fn longest_event(&self, limit: Duration) -> Duration {
        let handlers = &self.handlers;
        let most = handlers.by_kind.values().map(Vec::len).max().unwrap_or(0);
        let most = (most + handlers.any.len()).max(handlers.other.len());
        limit.saturating_mul(u32::try_from(most).unwrap_or(u32::MAX).saturating_add(1))
    }

    /// Logs an event that did not parse: WARN the first time for its kind,
    /// DEBUG afterwards, so a Discord change that breaks one event does not
    /// flood the log. The payload is not logged; it may hold message text.
    fn log_parse_failure(&self, shard: u32, failure: &rda_gateway::dispatch::DispatchParseError) {
        let first = self
            .parse_failure_kinds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(failure.kind);
        let event = failure.kind.name();
        if first {
            tracing::warn!(
                shard,
                seq = failure.seq,
                event,
                error = %failure.error,
                "an event did not parse and was skipped; later failures of this event are \
                 logged at DEBUG"
            );
        } else {
            tracing::debug!(
                shard,
                seq = failure.seq,
                event,
                error = %failure.error,
                "an event did not parse"
            );
        }
    }

    /// Opens a stream of `E`.
    pub(crate) fn subscribe<E: Event + Sync>(&self) -> EventStream<E> {
        let (sender, receiver) = tokio::sync::mpsc::channel(STREAM_CAPACITY);
        let dropped = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&dropped);
        let sink: Sink = Box::new(move |envelope, own, http, outgoing| {
            if sender.is_closed() {
                return false;
            }
            if (!own || E::OWN_MESSAGES)
                && let Some(event) = event_in::<E>(envelope, http, outgoing)
                && sender.try_send(event).is_err()
            {
                // Full: the reader is behind; the event is dropped.
                counter.fetch_add(1, Ordering::Relaxed);
            }
            true
        });
        self.streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(sink);
        EventStream { receiver, dropped }
    }

    /// Runs the handlers of `signal` in registration order, outside the
    /// event middleware; `None` when it has none or the client is not
    /// running.
    pub(crate) fn signal(&self, signal: ClientSignal) -> Option<BoxFuture<'static, ()>> {
        let http = self.http.as_ref()?;
        let ctx = EventCtx {
            http: http.clone(),
            states: self.states.clone(),
            shard: 0,
            outgoing: self.outgoing.clone(),
            bot: self.own.bot(),
            application: self.own.application(),
            own_message: false,
            event: audit::EventMark {
                shard: 0,
                seq: None,
                received_at: http.clock().mono(),
            },
            replay: false,
            dedup: None,
        };
        let work: Vec<_> = self
            .handlers
            .signals
            .iter()
            .filter_map(|handler| handler.work((handler.call)(signal, ctx.clone())))
            .collect();
        if work.is_empty() {
            return None;
        }
        let report = Report {
            name: signal.name().into(),
            // The client stops: nothing bounds these handlers.
            limits: None,
            told: None,
            ctx,
            surroundings: self.handlers.surroundings.clone(),
        };
        Some(Box::pin(async move {
            for handler in work {
                // A panic of one must not keep the next from saving its
                // data.
                run_handler(handler, &report).await;
            }
        }))
    }

    /// How many known dispatches failed to parse, over every run.
    pub(crate) fn parse_failures(&self) -> u64 {
        self.parse_failures.load(Ordering::Relaxed)
    }

    /// Ends every open stream (the client stopped).
    pub(crate) fn close_streams(&self) {
        self.streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// The context for the handlers of `envelope`.
    fn ctx(&self, envelope: &Envelope, http: &Http) -> EventCtx {
        let token = envelope.seq_token.as_ref();
        EventCtx {
            http: http.clone(),
            states: self.states.clone(),
            shard: envelope.shard,
            outgoing: self.outgoing.clone(),
            bot: self.own.bot(),
            application: self.own.application(),
            own_message: self.own.leaves_out(&envelope.payload),
            event: audit::EventMark {
                shard: envelope.shard,
                seq: envelope.seq,
                received_at: envelope.received_at,
            },
            replay: token.is_some_and(|token| token.is_replay()),
            dedup: token.and_then(|token| {
                Some(DedupKey::Seq {
                    shard: envelope.shard,
                    session: token.session()?,
                    seq: token.seq(),
                })
            }),
        }
    }

    /// The futures of the handlers of events that are not one parsed
    /// dispatch.
    fn other_work(&self, envelope: &Envelope, ctx: &EventCtx) -> Vec<Work> {
        self.handlers
            .other
            .iter()
            .filter_map(|handler| handler.work((handler.call)(envelope, ctx.clone())))
            .collect()
    }

    /// Offers `envelope` to every open stream: parsed dispatches, unknown
    /// dispatches, parse failures, the cache's events and the state of the
    /// shards alike, so streams of [`UnknownEvent`], [`EventParseError`],
    /// [`OversizedEvent`], [`ChannelHidden`], [`ChannelRevealed`] and
    /// [`ShardDisconnected`] work.
    fn feed_streams(&self, envelope: &Envelope, own: bool, http: &Http) {
        let mut streams = self
            .streams
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !streams.is_empty() {
            streams.retain(|sink| sink(envelope, own, http, &self.outgoing));
        }
    }
}

impl Dispatcher {
    /// Runs `before` in order, then the handlers' `work` in order, inside the
    /// event middleware when `input` is set, then completes the event of
    /// `envelope`. Its payload is freed at once: the handlers have their own.
    fn run(
        &self,
        before: Vec<Work>,
        work: Vec<Work>,
        name: Cow<'static, str>,
        envelope: Envelope,
        ctx: EventCtx,
        input: Option<(AnyEvent, EventCtx)>,
    ) -> BoxFuture<'static, ()> {
        // Only the handlers in `before` take `GuildLeft`.
        let told = match (&self.guild_notes, GuildLeft::from_envelope(&envelope)) {
            (Some(notes), Some(left)) if !before.is_empty() => {
                Some(Told::new(notes.clone(), left.guild_id, before.len()))
            }
            _ => None,
        };
        let Envelope {
            seq_token, charge, ..
        } = envelope;
        let middleware = self.middleware.clone();
        let mut report = Report {
            name: name.into(),
            limits: self.limits.clone(),
            told,
            ctx,
            surroundings: self.handlers.surroundings.clone(),
        };
        Box::pin(async move {
            for handler in before {
                run_handler(handler, &report).await;
            }
            report.told = None;
            let handlers = {
                let report = report.clone();
                async move {
                    // Handlers of one event run in registration order.
                    for handler in work {
                        run_handler(handler, &report).await;
                    }
                    Ok(())
                }
            };
            let result = match input {
                // The handlers run on the event as Discord sent it,
                // whatever the middleware pass on.
                Some(input) => middleware.run(input, move |_| Box::pin(handlers)).await,
                None => handlers.await,
            };
            if let Err(error) = result {
                report.error(error, Source::default()).await;
            }
            // This completes the event's sequence number when the handlers
            // are done, or wait.
            drop(seq_token);
            drop(charge);
        })
    }
}

/// Which messages are the bot's own, and whether the client leaves them out.
#[derive(Clone)]
pub(crate) struct OwnMessages {
    /// Whether the client asked for them.
    pub(super) included: bool,
    /// The bot's user ID, learned from `READY`; 0 until then.
    pub(super) bot: Arc<AtomicU64>,
    /// The bot's application ID, learned from `READY`; 0 until then.
    pub(super) application: Arc<AtomicU64>,
}

impl OwnMessages {
    fn application(&self) -> Option<rda_model::id::ApplicationId> {
        rda_model::id::ApplicationId::new(self.application.load(Ordering::Relaxed))
    }

    fn bot(&self) -> Option<UserId> {
        UserId::new(self.bot.load(Ordering::Relaxed))
    }

    /// Whether `payload` is a message the bot sent itself and the client
    /// did not ask for those.
    fn leaves_out(&self, payload: &Payload) -> bool {
        match payload {
            Payload::Event(DispatchEvent::MessageCreate(message)) if !self.included => {
                message.author.id.get() == self.bot.load(Ordering::Relaxed)
            }
            _ => false,
        }
    }
}

impl EventHandler for Dispatcher {
    fn handle(&self, envelope: Envelope) -> BoxFuture<'static, ()> {
        if let Payload::ParseError(failure) = &envelope.payload {
            self.log_parse_failure(envelope.shard, failure);
        }
        if let Some(http) = &self.http {
            match &envelope.payload {
                Payload::Unknown(_) => {
                    crate::observe::count(http, rda_base::metrics::EVENTS_UNKNOWN_TOTAL);
                }
                Payload::ParseError(failed) => crate::observe::count_with(
                    http,
                    rda_base::metrics::EVENTS_PARSE_FAILED_TOTAL,
                    &[failed.kind.name()],
                ),
                _ => {}
            }
        }
        let name: Option<Cow<'static, str>> = match &envelope.payload {
            #[cfg(feature = "cache")]
            Payload::Cache(_) => Some(EventKind::ChannelUpdate.name().into()),
            Payload::Unknown(raw) => Some(raw.t.clone().into()),
            Payload::ParseError(failed) => {
                self.parse_failures.fetch_add(1, Ordering::Relaxed);
                Some(failed.kind.name().into())
            }
            Payload::Lifecycle(Lifecycle::Oversized(dropped)) => Some(
                dropped
                    .event
                    .map_or("oversized message", EventKind::name)
                    .into(),
            ),
            // The other lifecycle notices are for the client itself, not
            // for handlers.
            Payload::Lifecycle(notice) => shard::notice_name(notice).map(Cow::Borrowed),
            _ => None,
        };
        if let (Some(name), Some(http)) = (name, &self.http) {
            let ctx = self.ctx(&envelope, http);
            self.feed_streams(&envelope, false, http);
            let work = self.other_work(&envelope, &ctx);
            return self.run(work, Vec::new(), name, envelope, ctx, None);
        }
        let (Payload::Event(dispatch), Some(http)) = (&envelope.payload, &self.http) else {
            return Box::pin(async {});
        };
        if let DispatchEvent::Ready(ready) = dispatch {
            self.own.bot.store(ready.user.id.get(), Ordering::Relaxed);
            let application = ready.application.id.get();
            self.own.application.store(application, Ordering::Relaxed);
        }
        let kind = dispatch.kind();
        let ctx = self.ctx(&envelope, http);
        self.feed_streams(&envelope, ctx.own_message, http);
        // A new or resumed session is also an event about the shard, and a
        // `GUILD_CREATE` may mean that the bot was added to a guild, a
        // `GUILD_DELETE` that it left one. The handlers of these run first
        // and, like those of every event the client makes itself, outside
        // the event middleware.
        let also = match dispatch {
            DispatchEvent::Ready(_) | DispatchEvent::Resumed | DispatchEvent::GuildDelete(_) => {
                true
            }
            _ => envelope.joined,
        };
        let before = if also {
            self.other_work(&envelope, &ctx)
        } else {
            Vec::new()
        };
        let handlers = self.handlers.by_kind.get(&kind).into_iter().flatten();
        let mut work: Vec<Work> = handlers
            .chain(&self.handlers.any)
            .filter_map(|handler| handler.work((handler.call)(&envelope, ctx.clone())))
            .collect();
        let surroundings = &self.handlers.surroundings;
        let inside = surroundings.have_middleware(&work);
        // The middleware run only around actual handlers, and copy the
        // event only when there are middleware.
        let input = (inside || (!work.is_empty() && !self.middleware.is_empty()))
            .then(|| (AnyEvent(envelope.shared.dispatch(dispatch)), ctx.clone()));
        if let Some(input) = input.as_ref().filter(|_| inside) {
            work = work
                .into_iter()
                .map(|work| surroundings.wrap(work, input))
                .collect();
        }
        self.run(before, work, kind.name().into(), envelope, ctx, input)
    }
}

/// Runs `handler` to its end, or until it waits: the rest then runs in a
/// task of its own, so that the event is done and the next one of its key
/// can run.
async fn run_handler(work: Work, report: &Report) {
    let Work { run, source } = work;
    let Some(limits) = &report.limits else {
        let ended = report.bounded(run).await;
        report.ended(ended, source).await;
        return;
    };
    let mut run = run::Run::new(run, limits);
    if let Some(ended) = run.until_wait().await {
        report.ended(ended, source).await;
        return;
    }
    let limits = limits.clone();
    let report = report.clone();
    let cancel = limits.tracker.cancellation().clone();
    let trace = rda_base::trace::current();
    let rest = async move {
        let ended = run.finish(&cancel).await;
        report.ended(ended, source).await;
    };
    let rest = rest.in_current_span();
    drop(match trace {
        Some(trace) => limits.tracker.spawn(trace.scope(rest)),
        None => limits.tracker.spawn(rest),
    });
}

/// Where the errors of an event's handlers go.
#[derive(Clone)]
struct Report {
    /// The event's name.
    name: Arc<str>,
    /// What bounds the handlers; `None` outside a run.
    limits: Option<run::Limits>,
    /// Hears of each handler that ends well.
    told: Option<Arc<Told>>,
    ctx: EventCtx,
    surroundings: Surroundings,
}

impl Report {
    /// Runs `handler` to its end, within the limit if there is one.
    async fn bounded(&self, handler: BoxFuture<'static, Result>) -> run::Ended {
        match &self.limits {
            Some(limits) => {
                let run = run::Run::new(handler, limits);
                run.finish(limits.tracker.cancellation()).await
            }
            None => match crate::unwind::CatchUnwind(handler).await {
                Ok(result) => run::Ended::Returned(result),
                Err(()) => run::Ended::Panicked,
            },
        }
    }

    /// Reports how the handler of `source` ended.
    async fn ended(&self, ended: run::Ended, source: Source) {
        match ended {
            run::Ended::Returned(Ok(())) => {
                if let Some(told) = &self.told {
                    told.succeeded();
                }
            }
            run::Ended::Returned(Err(error)) => self.error(error, source).await,
            run::Ended::Panicked => {
                crate::observe::handler_panic(&self.ctx.http, &self.name);
                let error = Error::internal(format!("a handler of `{}` panicked", self.name));
                self.error(error, source).await;
            }
            run::Ended::TimedOut => {
                let limit = self.limits.as_ref().map(|limits| limits.limit);
                let error = Error::timeout(limit.unwrap_or_default());
                self.error(error, source).await;
            }
            run::Ended::Stopped => tracing::debug!(
                event = &*self.name,
                "a handler that waited was dropped because the client stopped"
            ),
        }
    }

    /// Gives `error` to the plugin of `source`, those around it and the bot,
    /// until one deals with it. An error nobody dealt with is logged.
    async fn error(&self, mut error: Error, source: Source) {
        crate::observe::handler_error(&self.ctx.http, &self.name, &error);
        for on_failure in self.surroundings.failures(source) {
            // The failure handler takes the error, and may be dropped with
            // it.
            let text = error.to_string();
            let ctx = EventErrorCtx {
                error,
                event: Arc::clone(&self.name),
                source,
                ctx: self.ctx.clone(),
            };
            // Made inside the boundary: the call itself can panic too.
            let on_failure = Arc::clone(on_failure);
            let handler = Box::pin(async move { on_failure(ctx).await });
            error = match self.bounded(handler).await {
                run::Ended::Returned(Ok(())) => return,
                run::Ended::Returned(Err(error)) => error,
                run::Ended::Panicked => Error::internal(format!(
                    "an `on_event_error` handler panicked while it dealt with: {text}"
                )),
                run::Ended::TimedOut | run::Ended::Stopped => Error::internal(format!(
                    "an `on_event_error` handler did not end while it dealt with: {text}"
                )),
            };
        }
        let label = match source.owner.plugin {
            Some(plugin) => format!("{} of the plugin `{plugin}`", self.name),
            None => self.name.as_ref().to_owned(),
        };
        // Fields of a span, so that whatever is logged about the error has
        // them.
        let span = tracing::error_span!(
            "event.handler",
            plugin = source.owner.plugin,
            function = source.handler,
        );
        span.in_scope(|| crate::interaction::router::log_handler_error(Some(&label), &error));
    }
}

/// The executor behind a gate that feeds the waits first.
pub(crate) struct WaitingDispatch {
    pub(crate) waiters: State<EventWaiters>,
    /// Which messages the client leaves out.
    pub(crate) own: OwnMessages,
    /// The waits for clicks, which end when their message is deleted.
    pub(crate) components: rda_gateway::waiter::Registry<crate::interaction::IncomingInteraction>,
    pub(crate) http: Http,
    /// The outgoing middleware, for the helpers of the events waits take.
    pub(crate) outgoing: Chain<point::Outgoing>,
    /// The executor (in tests, any dispatcher).
    pub(crate) executor: Arc<dyn rda_gateway::dispatch::Dispatch>,
}

impl rda_gateway::dispatch::Dispatch for WaitingDispatch {
    fn try_dispatch(
        &self,
        envelope: Envelope,
    ) -> std::result::Result<(), rda_gateway::dispatch::Overflow> {
        // An envelope the executor handed back is offered again; the waits
        // took their copy the first time.
        let own = self.own.leaves_out(&envelope.payload);
        self.waiters
            .feed_once(&envelope, own, &self.http, &self.outgoing);
        if !self.components.is_empty() {
            end_waits_on_deleted(&envelope.payload, &self.components);
        }
        self.executor
            .try_dispatch(envelope)
            .map_err(|rda_gateway::dispatch::Overflow(envelope)| {
                self.waiters.handed_back(&envelope);
                rda_gateway::dispatch::Overflow(envelope)
            })
    }

    fn abandon_heaviest_key(&self) -> usize {
        self.executor.abandon_heaviest_key()
    }
}
