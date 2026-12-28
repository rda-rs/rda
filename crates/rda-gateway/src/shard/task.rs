//! The IO task of one shard: the socket, connected to the session state
//! machine and the reconnect governor.
//!
//! The task never waits on the code that consumes its events: dispatches go
//! out with `try_send`, and a full channel replaces the connection with a
//! resume (Discord replays what was missed) instead of blocking the socket
//! and starving the heartbeat.
//!
//! A panic while a connection is served ends that connection only: the
//! shard keeps its session and resumes it on a new one
//! ([`Failure::Panicked`]). The event it was busy with was not handed on, so
//! Discord sends it again; an event that brings the panic back is left out.

use std::any::Any;
use std::fmt;
use std::future::{Future, poll_fn};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use bytes::Bytes;
use futures_core::Stream;
use futures_sink::Sink;
use rda_base::metrics::{self, MetricsSink};
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, ClockJumps, JumpKind, Mono};
use rda_base::trace::TraceContext;
use rda_model::gateway::EventKind;
use rda_rt::proxy::NetworkProxy;
use rda_rt::tokio::Cancellation;
use rda_store::identify::{IdentifyQueue, IdentifyRequest};
use tokio::sync::mpsc;
use tokio_websockets::{CloseCode, Message};

use super::close::{CloseAction, FatalReason};
use super::command::BotPresence;
#[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
use super::compress::{Decompressor, Inflated, Scheme};
use super::connect::{ConnectError, Socket, connect, proxy_of};
use super::control::{self, CommandKind, Reconnect, Request, ShardControl};
use super::governor::{Failure, Governor, Plan};
use super::identify::{SessionStartGate, StartRefused, describe_wait};
use super::interaction::{InteractionFrame, InteractionSender};
use super::outbound::GatewayCommandError;
use super::outbox::{Next, Outbox, Reply};
use super::overlap::FrameFilter;
use super::peek::{self, peek};
use super::session::{Phase, SUSPENDED_AFTER, Session, SessionConfig, Step};
use crate::persist::{ParkedSession, SessionPark, StoredSession};
use crate::pipeline::budget::{self, Charge, ShardBudget};
use crate::pipeline::watermark::{DEFAULT_RING_SLOTS, SeqToken, Watermark};
use crate::shard::heartbeat::SeqCheck;

/// The longest a shard stays offline waiting for the budget to drain after
/// a backpressure close; it resumes then even if the budget is still high.
const MAX_BACKPRESSURE_OFFLINE: Duration = Duration::from_secs(60);

/// How long the event channel or the byte budget may stay full before the
/// shard gives up on its consumer and closes the connection.
///
/// A burst fills them faster than the consumer, which may run on the same
/// thread, can empty them: many small events the channel, and the
/// `GUILD_CREATE`s of a start the budget. The shard then only stops reading the socket;
/// Discord's messages wait in the network buffers meanwhile. The wait is far
/// shorter than a heartbeat interval, and heartbeats are still sent.
const ROOM_PATIENCE: Duration = Duration::from_secs(2);

/// How long connecting (TCP, TLS and the upgrade) may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one write may block before the connection counts as dead.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait for the close frame to go out.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// The largest message accepted by default (after decompression).
pub const DEFAULT_MAX_MESSAGE: usize = 32 * 1024 * 1024;

/// How to run a shard.
#[derive(Debug)]
#[non_exhaustive]
pub struct ShardOptions {
    /// The session's identity and intents.
    pub session: SessionConfig,
    /// The gateway URL from `GET /gateway/bot`, without query.
    pub gateway_url: String,
    /// The transport compression; `None` sends uncompressed text frames.
    #[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
    pub compression: Option<Scheme>,
    /// Messages larger than this many bytes (decompressed) are dropped.
    ///
    /// A dropped message is logged, counted in
    /// `rda_gateway_oversized_total`, reported as
    /// [`ShardEvent::Oversized`], and its event is lost; the connection and
    /// the session go on. With compression the limit applies to the
    /// decompressed output, whatever the size of the compressed frames.
    ///
    /// Without compression a message is one WebSocket message, which has to
    /// be received whole before it can be dropped. The WebSocket layer
    /// accepts messages up to twice this limit for that (the same memory an
    /// accepted message at the limit needs, as its bytes are copied once);
    /// a larger one cannot be read at all. The shard then ends the
    /// connection and starts a new session, because a resume would make
    /// Discord replay the same message: the session's events up to the new
    /// `READY` are lost, as after any new session. If that keeps happening,
    /// the governor pauses the shard (see
    /// [`Failure::Oversized`]).
    pub max_message: usize,
    /// The byte budget dispatches are charged to. By default the shard gets
    /// a budget of its own the size of the default shard cap (64 MiB); give
    /// all shards of a process shares of one [`ByteBudget`] instead.
    ///
    /// [`ByteBudget`]: crate::pipeline::budget::ByteBudget
    pub budget: ShardBudget,
    /// Where `INTERACTION_CREATE` frames go, apart from the byte budget and
    /// the event channel. `None` (the default) sends them down the event
    /// channel like any other dispatch.
    pub interactions: Option<InteractionSender>,
    /// Where requests from a [`ShardHandle`](super::control::ShardHandle)
    /// arrive, such as a forced reconnect or a presence update; make the
    /// pair with
    /// [`control::channel`]. `None` (the default)
    /// takes no requests.
    pub control: Option<ShardControl>,
    /// A session from an earlier process to resume instead of
    /// identifying (see [`persist`](crate::persist)). `None` (the
    /// default) identifies. If Discord no longer knows the session, the
    /// shard identifies after all. A stored resume URL is only used when it
    /// is `wss://` on Discord's gateway domain (`discord.gg`) or on the same
    /// origin as [`gateway_url`](Self::gateway_url); otherwise the shard
    /// identifies, since a resume sends the token to that URL.
    pub resume: Option<StoredSession>,
    /// Where the shard leaves its session when it is cancelled while the
    /// session is resumable, so it can be stored for the next process
    /// (see [`persist`](crate::persist)). `None` (the default) leaves
    /// nothing: a cancelled shard then ends its session (close code 1000),
    /// so the bot goes offline at once.
    pub park: Option<SessionPark>,
    /// Where the shard reports its metrics: heartbeat latency
    /// (`rda_gateway_latency_seconds`), reconnects by close code and kind
    /// (`rda_gateway_reconnects_total`), zombie connections
    /// (`rda_gateway_zombie_total`), reconnect budgets used up
    /// (`rda_gateway_reconnect_budget_exhausted_total`) and dispatches by
    /// event name (`rda_gateway_events_total`). `None` (the default)
    /// reports nothing.
    pub metrics: Option<Arc<dyn MetricsSink>>,
    /// Sees every dispatch frame the shard accepts, decompressed, before it
    /// is processed, and every Reconnect and Invalid Session frame: for a
    /// recorder of the gateway stream. `None` (the default) shows the
    /// frames to no one.
    pub tap: Option<Arc<dyn FrameTap>>,
    /// Decides which dispatch frames the shard passes on; refused frames
    /// are dropped as handled. For two generations of shards running side
    /// by side while a bot is resharded, give both the same
    /// [`Overlap`](super::overlap::Overlap). `None` (the default) passes
    /// every frame.
    pub filter: Option<Arc<dyn FrameFilter>>,
    /// The session epoch the shard counts up from (default 0): its first
    /// session has epoch `epoch_base + 1`. Event positions in the cache
    /// order by `(epoch, seq)`, so a generation of shards that replaces
    /// another starts above every epoch the old generation reached, and
    /// the new generation's events are never mistaken for older ones.
    /// Ignored when [`resume`](Self::resume) restores a stored session.
    pub epoch_base: u64,
    /// The process's session start count (see [`SessionStartGate`]): the
    /// shard takes a start from it before every IDENTIFY, waits offline
    /// while none is left, and stops with
    /// [`FatalReason::SessionStartsExhausted`] when a mass identify would
    /// use the reserve. Give all shards of a process the same gate.
    /// `None` (the default) counts nothing.
    pub session_starts: Option<Arc<SessionStartGate>>,
    /// How many identify buckets the bot has (`max_concurrency` from
    /// `GET /gateway/bot`, default 1), for the shard's requests to the
    /// [`IdentifyQueue`]. Not used with [`session_starts`](Self::session_starts),
    /// which knows the value of Discord's last answer.
    pub max_concurrency: u16,
    /// The outbound HTTP proxy the shard reaches a `wss://` gateway
    /// through, resume URLs included. The default is the one of the
    /// environment (`HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`). The connection
    /// is a tunnel the proxy cannot read; a `ws://` gateway is always
    /// reached directly. See [`rda_rt::proxy`].
    ///
    /// A proxy that refuses the tunnel is a failed connection like any
    /// other: the shard keeps trying with its usual backoff, and logs once,
    /// at `ERROR`, what the proxy said.
    pub network_proxy: NetworkProxy,
}

/// Sees the dispatch frames of a shard, for example to record them.
///
/// [`dispatch`](Self::dispatch) runs on the shard's IO task for every
/// dispatch (opcode 0) frame the shard accepts, `READY`, `RESUMED` and
/// `INTERACTION_CREATE` included, in the order they arrived and before
/// they are processed. Frames the shard drops (too large, not JSON, or
/// shed under backpressure before the session counted them) are not shown.
///
/// The call must be quick and must never block: the shard's heartbeats
/// wait for it. Clone the frame (cheap: [`Bytes`] is shared) into a
/// bounded queue and do the work elsewhere; drop frames when the queue is
/// full rather than wait.
pub trait FrameTap: fmt::Debug + Send + Sync + 'static {
    /// Shard `shard` accepted the dispatch `frame` (the whole gateway
    /// payload, `{"op":0,"t":..,"s":..,"d":..}`).
    fn dispatch(&self, shard: u32, frame: &Bytes);

    /// Shard `shard` received a Reconnect (`{"op":7,"d":null}`) or an
    /// Invalid Session (`{"op":9,"d":<resumable>}`) `frame`, the two
    /// frames with which Discord ends a session or a connection. Runs on
    /// the IO task before the shard acts on the frame, in arrival order
    /// with the dispatches, under the same rules as
    /// [`dispatch`](Self::dispatch).
    ///
    /// The default does nothing, so a tap that only wants dispatches
    /// implements [`dispatch`](Self::dispatch) alone.
    fn control(&self, shard: u32, frame: &Bytes) {
        let _ = (shard, frame);
    }
}

impl ShardOptions {
    /// Options with the default compression (zlib-stream when the
    /// `compress-zlib` feature is on) and the default message limit.
    pub fn new(session: SessionConfig, gateway_url: impl Into<String>) -> Self {
        Self {
            session,
            gateway_url: gateway_url.into(),
            #[cfg(feature = "compress-zlib")]
            compression: Some(Scheme::Zlib),
            #[cfg(all(not(feature = "compress-zlib"), feature = "compress-zstd"))]
            compression: None,
            max_message: DEFAULT_MAX_MESSAGE,
            budget: budget::standalone(DEFAULT_MAX_MESSAGE),
            interactions: None,
            control: None,
            resume: None,
            park: None,
            metrics: None,
            tap: None,
            filter: None,
            epoch_base: 0,
            session_starts: None,
            max_concurrency: 1,
            network_proxy: NetworkProxy::from_env(),
        }
    }
}

/// What the shard reports to its consumer.
#[derive(Debug)]
#[non_exhaustive]
pub enum ShardEvent {
    /// A dispatch (opcode 0) frame, decompressed, including `READY` and
    /// `RESUMED`.
    #[non_exhaustive]
    Dispatch {
        /// The whole frame.
        frame: Bytes,
        /// Its charge to the byte budget; keep it as long as the frame
        /// waits for processing, and drop it when done.
        charge: Charge,
        /// Completes the frame's sequence number when dropped: drop it once
        /// the event is fully handled (or abandoned). `None` for a dispatch
        /// without a sequence number.
        seq: Option<SeqToken>,
        /// When the frame was received.
        received_at: Mono,
        /// The trace the event belongs to, when its source carried one
        /// (an event from a broker); `None` for a shard's own frames.
        trace: Option<TraceContext>,
    },
    /// The connection ended; `code` is Discord's close code if it sent one.
    #[non_exhaustive]
    Disconnected {
        /// The close code, if any.
        code: Option<u16>,
        /// Whether the shard will reconnect.
        will_reconnect: bool,
    },
    /// The same failure kept repeating until the shard's reconnect budget
    /// ran out (see [`governor`](super::governor)): the shard stays offline
    /// for `retry_after` (30 minutes), then starts over with a new session.
    /// Sent after the [`Disconnected`](Self::Disconnected) event of
    /// the connection that used the budget up. The shard does not stop;
    /// the next `READY` shows that it recovered.
    #[non_exhaustive]
    ReconnectBudgetExhausted {
        /// How long the shard stays offline.
        retry_after: Duration,
    },
    /// A message larger than [`ShardOptions::max_message`] was dropped;
    /// its event is lost. Sent in place of the message, in order with the
    /// dispatches, when the channel has room (it is not waited for).
    Oversized(OversizedMessage),
    /// The session ended although the shard goes on: Discord refused to
    /// resume it, closed the connection in a way that ends it, or the shard
    /// gave it up. The shard starts a new session, and the events Discord
    /// did not deliver on the old one are lost. Sent right after the
    /// [`Disconnected`](Self::Disconnected) event of the connection that
    /// ended it; not sent when there was no session yet, or when the shard
    /// stops for good.
    SessionInvalidated,
}

impl ShardEvent {
    /// A [`Dispatch`](Self::Dispatch) without a trace context, for feeding a
    /// pipeline from something else than a shard, such as a test.
    pub fn dispatch(
        frame: Bytes,
        charge: Charge,
        seq: Option<SeqToken>,
        received_at: Mono,
    ) -> Self {
        Self::Dispatch {
            frame,
            charge,
            seq,
            received_at,
            trace: None,
        }
    }
}

/// A gateway message the shard dropped because it was larger than
/// [`ShardOptions::max_message`]. The connection and the session go on;
/// the message's event is lost.
///
/// What is known about the message depends on how it arrived. An
/// uncompressed message is received whole before it is dropped, so its
/// event name is read, and for a `GUILD_CREATE` the guild ID too: with
/// the cache, that guild is then fetched over REST instead. A compressed
/// message is discarded while it is decompressed, but its bytes pass a
/// small scanner on the way, which reads the same two fields wherever they
/// are in the message, so a compressed `GUILD_CREATE` is refetched as
/// well. A message too large for the WebSocket layer (uncompressed, over
/// the limit by itself) is never read, so for it both are `None`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct OversizedMessage {
    /// The event (`t`), if known and one RDA knows.
    pub event: Option<EventKind>,
    /// The guild, read only for a `GUILD_CREATE`.
    pub guild_id: Option<rda_model::id::GuildId>,
    /// The message's size in bytes (decompressed), as far as it was seen.
    pub bytes: usize,
}

impl OversizedMessage {
    /// A notice about a dropped message of `bytes` bytes, carrying its
    /// event and guild as far as they were read.
    ///
    /// The shard task makes these itself; this is for event sources other
    /// than a shard task, and for tests of code that handles
    /// [`ShardEvent::Oversized`] or the matching lifecycle notice.
    pub const fn new(
        event: Option<EventKind>,
        guild_id: Option<rda_model::id::GuildId>,
        bytes: usize,
    ) -> Self {
        Self {
            event,
            guild_id,
            bytes,
        }
    }
}

impl ShardEvent {
    /// Drops the event *without* completing its sequence number (see
    /// [`SeqToken::leave_unfinished`]): for a dispatch a shutdown drops
    /// before it was processed, so a resumed session replays it.
    pub fn leave_unfinished(self) {
        if let Self::Dispatch { seq: Some(seq), .. } = self {
            seq.leave_unfinished();
        }
    }
}

/// Why [`run`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ShardExit {
    /// The cancellation token fired.
    Cancelled,
    /// The shard cannot continue without a change by the bot's owner.
    Fatal(FatalReason),
    /// The event receiver was dropped.
    EventsClosed,
    /// A [`ShardHandle::stop`](super::control::ShardHandle::stop) stopped
    /// the shard: it closed its connection with 1000, ending the session,
    /// and parked nothing.
    #[non_exhaustive]
    Stopped {
        /// The session epoch the shard counted its last session in. A shard
        /// started in its place counts from above it (give it as
        /// [`ShardOptions::epoch_base`]), so its events are not taken for
        /// repeats of the stopped shard's.
        epoch: u64,
    },
    /// The shard task panicked outside a connection, where it cannot go on
    /// by itself (a panic within one only
    /// [replaces the connection](Failure::Panicked)). Its session is lost.
    Panicked,
}

/// Polls `future` behind a panic boundary; `Err` with what the panic said.
async fn caught<F: Future>(future: F) -> Result<F::Output, String> {
    let mut future = pin!(future);
    poll_fn(
        |cx| match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(cx))) {
            Ok(polled) => polled.map(Ok),
            Err(payload) => Poll::Ready(Err(panic_text(&*payload))),
        },
    )
    .await
}

/// The text of a panic, at most 500 characters of it.
fn panic_text(payload: &(dyn Any + Send)) -> String {
    let text = payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&str>().copied());
    text.unwrap_or("no message").chars().take(500).collect()
}

/// Runs one shard until it is cancelled or fails for good.
pub async fn run(
    options: ShardOptions,
    clock: Arc<dyn Clock>,
    identify: Arc<dyn IdentifyQueue>,
    events: mpsc::Sender<ShardEvent>,
    cancel: Cancellation,
) -> ShardExit {
    let number = options.session.shard.number;
    let filter = options.filter.clone();
    // On the heap, like each connection: the state of a shard is large, and
    // whoever spawns this task would have several copies of it on the stack
    // in a debug build.
    let shard = Box::pin(run_shard(options, clock, identify, events, cancel));
    match caught(shard).await {
        Ok(exit) => exit,
        Err(panic) => {
            tracing::error!(shard = number, %panic, "the shard panicked and stopped");
            // The filter may be what panicked.
            if let Some(filter) = filter
                && catch_unwind(AssertUnwindSafe(|| filter.disconnected(number))).is_err()
            {
                tracing::error!(shard = number, "the frame filter panicked");
            }
            ShardExit::Panicked
        }
    }
}

async fn run_shard(
    options: ShardOptions,
    clock: Arc<dyn Clock>,
    identify: Arc<dyn IdentifyQueue>,
    events: mpsc::Sender<ShardEvent>,
    cancel: Cancellation,
) -> ShardExit {
    let metrics = options
        .metrics
        .map(|sink| ShardMetrics::new(sink, options.session.shard.number));
    let mut shard = Shard {
        #[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
        compression: options.compression,
        #[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
        decompressor: match options
            .compression
            .map(|scheme| Decompressor::new(scheme, options.max_message))
        {
            Some(Ok(decompressor)) => Some(decompressor),
            _ => None,
        },
        number: options.session.shard.number,
        session: Session::new(options.session),
        governor: Governor::new(),
        options_url: options.gateway_url,
        max_message: options.max_message,
        budget: options.budget,
        held: None,
        handing_on: None,
        panicked_at: None,
        interactions: options.interactions,
        stop: options.control.as_ref().map(ShardControl::stop_signal),
        parks: options.park.is_some(),
        control: options.control,
        outbox: Outbox::default(),
        watermark: Watermark::new(DEFAULT_RING_SLOTS),
        jumps: Some(clock.subscribe_jumps()),
        clock,
        identify,
        events,
        metrics,
        tap: options.tap,
        filter: options.filter,
        starts: options.session_starts,
        max_concurrency: options.max_concurrency,
        network_proxy: options.network_proxy,
        proxy_problem: None,
    };
    if let Some(control) = &shard.control {
        control.publish_progress(shard.watermark.progress());
    }
    if options.epoch_base > 0 {
        shard.watermark.resume_at(options.epoch_base, 0);
    }
    if let Some(stored) = options.resume {
        let trusted = stored
            .resume_url
            .as_deref()
            .is_none_or(|url| crate::persist::trusted_resume_url(url, &shard.options_url));
        if trusted {
            shard.watermark.resume_at(stored.epoch, stored.seq);
            shard
                .watermark
                .name_session(&stored.session_id, stored.received_seq);
            shard
                .session
                .restore(stored.session_id, stored.resume_url, stored.seq);
            // Only IDENTIFY carries a presence, and the session has the one
            // of the process that started it: send this one's after RESUMED.
            match shard.session.presence().map(BotPresence::payload) {
                Some(Ok(payload)) => shard.outbox.set_presence(payload),
                Some(Err(error)) => tracing::warn!(
                    shard = shard.number,
                    %error,
                    "cannot send the configured presence on the resumed session"
                ),
                None => {}
            }
        } else {
            // A resume would send the token there. Identifying instead
            // still continues the stored epoch, so the cache does not take
            // new events for repeats of the old session's.
            tracing::warn!(
                shard = shard.number,
                "the stored session's resume URL is neither on Discord's gateway nor on the \
                 configured gateway URL; identifying instead of resuming"
            );
            shard.watermark.resume_at(stored.epoch, 0);
        }
    }
    // A stop from a handle cancels the shard like the caller's token
    // would; the shard tells the two apart by the stop signal.
    let local = cancel.child();
    let stop = shard.stop.clone();
    let exit = {
        let stopping = async {
            match &stop {
                Some(stop) => stop.cancelled().await,
                None => std::future::pending().await,
            }
            local.cancel();
            std::future::pending::<ShardExit>().await
        };
        tokio::select! {
            exit = supervise(&mut shard, &local) => exit,
            exit = stopping => exit,
        }
    };
    if let Some(filter) = &shard.filter {
        filter.disconnected(shard.number);
    }
    if exit == ShardExit::Cancelled && shard.stopping() {
        tracing::info!(
            shard = shard.number,
            "the shard stopped on request; its session ended"
        );
        return ShardExit::Stopped {
            epoch: shard.watermark.epoch(),
        };
    }
    if exit == ShardExit::Cancelled
        && let Some(park) = options.park
    {
        shard.park(&park);
    }
    exit
}

/// Runs connections one after another until the shard is cancelled or
/// stops for good.
async fn supervise(shard: &mut Shard, cancel: &Cancellation) -> ShardExit {
    // The first reconnect is logged at INFO, later ones at DEBUG, so a
    // flapping connection does not flood the log.
    let mut reconnects: u64 = 0;
    // Whether the shard went offline with a session to resume.
    let mut resuming = false;
    loop {
        // A request for a new session came while the shard was offline.
        if std::mem::take(&mut resuming) && !shard.session.can_resume() {
            let give_up_at = shard.clock.mono().saturating_add(MAX_BACKPRESSURE_OFFLINE);
            if let Err(exit) = tell(shard, ShardEvent::SessionInvalidated, give_up_at, cancel).await
            {
                return exit;
            }
        }
        // A new session needs a session start: while none is left, wait
        // offline instead of holding a connection open for hours.
        if !shard.session.can_resume()
            && let Err(exit) = shard.wait_for_session_start(cancel).await
        {
            return exit;
        }
        // The connection watches the cancellation itself, so that it can
        // close with 4000 and leave the session resumable.
        let (failure, code) = match caught(Box::pin(shard.connection(cancel))).await {
            Ok(Ok(ended)) => ended,
            Ok(Err(exit)) => return exit,
            // The connection is gone with everything that belonged to it;
            // the session, the outbox and the watermark live in the shard.
            Err(panic) => {
                tracing::error!(
                    shard = shard.number,
                    %panic,
                    "the shard's connection panicked; the shard reconnects"
                );
                shard.take_back();
                if let Some(metrics) = &shard.metrics {
                    metrics.restarted();
                }
                (Failure::Panicked, None)
            }
        };
        // Commands queued for the connection that ended are not resent on
        // the next one; their senders decide.
        shard.outbox.fail_queued();
        let now = shard.clock.mono();
        let had_session = shard.session.can_resume();
        // Logs and metrics name what happened; what follows depends on how
        // far the connection got.
        let counted = if shard.session.is_before_identify() {
            failure.before_identify()
        } else {
            failure
        };
        let can_resume = shard.session.on_close(counted);
        let plan = shard
            .governor
            .on_failure(counted, can_resume, now, fastrand::f64());
        if plan.action == CloseAction::Identify {
            shard.session.forget();
        }
        if let (CloseAction::Fatal(_), Some(starts)) = (plan.action, &shard.starts) {
            // A token or shard problem may have changed the limit too.
            starts.invalidate();
        }
        let will_reconnect = !matches!(plan.action, CloseAction::Fatal(_));
        log_disconnect(shard.number, failure, code, &plan, reconnects);
        if let Some(metrics) = &shard.metrics {
            metrics.disconnected(failure, code, plan.action);
        }
        if failure == Failure::Backpressure {
            shard.backpressure_level(LEVEL_OFFLINE);
        }
        reconnects = reconnects.saturating_add(1);
        if let Some(filter) = &shard.filter {
            filter.disconnected(shard.number);
        }
        let told = shard.events.try_send(ShardEvent::Disconnected {
            code,
            will_reconnect,
        });
        if matches!(told, Err(mpsc::error::TrySendError::Closed(_))) {
            return ShardExit::EventsClosed;
        }
        if let CloseAction::Fatal(reason) = plan.action {
            return ShardExit::Fatal(reason);
        }
        // The consumer may be behind, which is when it matters most that it
        // learns the shard is offline: wait for a free place then.
        let give_up_at = now.saturating_add(MAX_BACKPRESSURE_OFFLINE);
        if let Err(mpsc::error::TrySendError::Full(event)) = told
            && let Err(exit) = tell(shard, event, give_up_at, cancel).await
        {
            return exit;
        }
        resuming = shard.session.can_resume();
        if had_session
            && !resuming
            && let Err(exit) = tell(shard, ShardEvent::SessionInvalidated, give_up_at, cancel).await
        {
            return exit;
        }
        if plan.budget_exhausted {
            // Counted from when the connection ended, so a slow event
            // consumer does not stretch the pause.
            if let Err(exit) = shard
                .pause(cancel, plan.delay, now.saturating_add(plan.delay))
                .await
            {
                return exit;
            }
            continue;
        }
        if failure == Failure::Backpressure {
            tracing::warn!(
                shard = shard.number,
                "the event consumer fell behind; the shard stays offline until it catches up"
            );
            // Stay offline until the consumer caught up (low watermark), for
            // at most a minute; Discord replays the missed events on resume.
            let give_up_at = now.saturating_add(MAX_BACKPRESSURE_OFFLINE);
            // Many small events fill the channel long before the byte budget:
            // it has caught up once half of the channel is free too.
            let (events, budget) = (shard.events.clone(), shard.budget.clone());
            let caught_up = async {
                budget.drained().await;
                events
                    .reserve_many((events.max_capacity() / 2).max(1))
                    .await
                    .map(drop)
            };
            tokio::pin!(caught_up);
            let level = loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return ShardExit::Cancelled,
                    request = control::requested(&mut shard.control) => shard.on_request_offline(request),
                    room = &mut caught_up => match room {
                        Ok(()) => break LEVEL_CAUGHT_UP,
                        Err(_) => return ShardExit::EventsClosed,
                    },
                    () = shard.clock.sleep_until(give_up_at) => break LEVEL_STILL_BEHIND,
                }
            };
            shard.backpressure_level(level);
        }
        let reconnect_at = shard.clock.mono().saturating_add(plan.delay);
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return ShardExit::Cancelled,
                request = control::requested(&mut shard.control) => shard.on_request_offline(request),
                () = shard.clock.sleep_until(reconnect_at) => break,
            }
        }
    }
}

/// Sends `event` while the shard is offline, waiting for a place in the
/// channel until `give_up_at`; the event is dropped then.
async fn tell(
    shard: &mut Shard,
    event: ShardEvent,
    give_up_at: Mono,
    cancel: &Cancellation,
) -> Result<(), ShardExit> {
    let events = shard.events.clone();
    let telling = events.send(event);
    tokio::pin!(telling);
    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ShardExit::Cancelled),
            request = control::requested(&mut shard.control) => shard.on_request_offline(request),
            told = &mut telling => return told.map_err(|_| ShardExit::EventsClosed),
            () = shard.clock.sleep_until(give_up_at) => return Ok(()),
        }
    }
}

struct Shard {
    session: Session,
    governor: Governor,
    #[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
    compression: Option<Scheme>,
    #[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
    decompressor: Option<Decompressor>,
    options_url: String,
    max_message: usize,
    budget: ShardBudget,
    /// The event the budget had no room for. The session has not counted it,
    /// and nothing more is read before it was handed on.
    held: Option<Bytes>,
    /// The event being handed on; still set after a panic that kept it from
    /// the consumer.
    handing_on: Option<HandingOn>,
    /// The sequence number of the event that was being handed on when a
    /// panic ended a connection of this session.
    panicked_at: Option<u64>,
    interactions: Option<InteractionSender>,
    control: Option<ShardControl>,
    /// Commands waiting for the outgoing limit, and the presence slot.
    outbox: Outbox,
    watermark: Watermark,
    number: u32,
    clock: Arc<dyn Clock>,
    /// Clock jump notifications; `None` once the clock stops sending them.
    jumps: Option<ClockJumps>,
    identify: Arc<dyn IdentifyQueue>,
    events: mpsc::Sender<ShardEvent>,
    metrics: Option<ShardMetrics>,
    tap: Option<Arc<dyn FrameTap>>,
    filter: Option<Arc<dyn FrameFilter>>,
    starts: Option<Arc<SessionStartGate>>,
    /// The identify buckets, when `starts` is not there to tell.
    max_concurrency: u16,
    network_proxy: NetworkProxy,
    /// What the network proxy did last to keep the shard offline, once
    /// logged; `None` after a connection.
    proxy_problem: Option<String>,
    /// Fires when a handle stops the shard; kept apart from `control`,
    /// which is dropped once every handle is gone.
    stop: Option<Cancellation>,
    /// Whether the session is left for somebody when the shard is cancelled.
    parks: bool,
}

/// An event the session has counted and the consumer does not have yet.
struct HandingOn {
    /// Its sequence number.
    seq: Option<u64>,
    /// The session's last sequence number before it; `None` for the first
    /// event of a session.
    before: Option<u64>,
}

/// Why a shard could not send IDENTIFY.
enum IdentifyBlocked {
    /// The identify queue failed (a shared queue's store is down).
    Queue,
    /// The session start count refused the start.
    Refused(FatalReason),
}

/// Waits for the identify queue to let shard `number` through and takes a
/// session start from `starts` for it. While no start is left the shard
/// waits until the limit resets, before joining the queue, so it never
/// holds a bucket's turn while it waits.
async fn acquire_identify(
    queue: Arc<dyn IdentifyQueue>,
    starts: Option<Arc<SessionStartGate>>,
    clock: Arc<dyn Clock>,
    number: u32,
    max_concurrency: u16,
) -> Result<(), IdentifyBlocked> {
    let Some(starts) = starts else {
        return queue
            .acquire(IdentifyRequest::new(number, max_concurrency))
            .await
            .map_err(|_| IdentifyBlocked::Queue);
    };
    // Counted as waiting from now on: other shards taking a start see that
    // this one identifies too (a mass identify).
    let _waiting = starts.waiting();
    loop {
        starts.refresh().await;
        if let Some(until) = starts.exhausted_until() {
            tracing::warn!(
                shard = number,
                "no session starts are left for today; the shard identifies when the limit \
                 resets in {}",
                describe_wait(until.saturating_duration_since(clock.mono()))
            );
            clock.sleep_until(until).await;
            continue;
        }
        // The value of the last answer: a reshard may have raised it.
        queue
            .acquire(IdentifyRequest::new(number, starts.max_concurrency()))
            .await
            .map_err(|_| IdentifyBlocked::Queue)?;
        // The other processes' starts, when the count is shared.
        starts.sync().await;
        match starts.take(number) {
            Ok(()) => {
                starts.spend_shared().await;
                return Ok(());
            }
            // Other shards took the last starts while this one queued.
            Err(StartRefused::Exhausted { .. }) => {}
            Err(StartRefused::ReserveReached { reset_after }) => {
                return Err(IdentifyBlocked::Refused(
                    FatalReason::SessionStartsExhausted { reset_after },
                ));
            }
        }
    }
}

/// `rda_gateway_backpressure_level` of a shard that keeps up.
const LEVEL_NORMAL: u8 = 0;
/// The shard closed its connection and waits for the event consumer.
const LEVEL_OFFLINE: u8 = 4;
/// The consumer caught up; the shard resumes.
const LEVEL_CAUGHT_UP: u8 = 5;
/// The consumer is still behind after [`MAX_BACKPRESSURE_OFFLINE`]; the
/// shard resumes all the same.
const LEVEL_STILL_BEHIND: u8 = 6;

/// The metrics sink of a shard and the shard's label value.
struct ShardMetrics {
    sink: Arc<dyn MetricsSink>,
    shard: String,
    /// The backpressure level last reported.
    level: u8,
}

impl Drop for ShardMetrics {
    /// A shard that ended is not behind any more.
    fn drop(&mut self) {
        self.backpressure_level(LEVEL_NORMAL);
    }
}

impl ShardMetrics {
    fn new(sink: Arc<dyn MetricsSink>, number: u32) -> Self {
        let shard = number.to_string();
        sink.set(
            metrics::GATEWAY_BACKPRESSURE_LEVEL,
            &[&shard],
            f64::from(LEVEL_NORMAL),
        );
        Self {
            sink,
            shard,
            level: LEVEL_NORMAL,
        }
    }

    /// Reports the backpressure level, if it changed.
    fn backpressure_level(&mut self, level: u8) {
        if self.level != level {
            self.level = level;
            self.sink.set(
                metrics::GATEWAY_BACKPRESSURE_LEVEL,
                &[&self.shard],
                f64::from(level),
            );
        }
    }

    /// A panic ended a connection, and the shard goes on.
    fn restarted(&self) {
        self.sink
            .increment(metrics::TASK_RESTARTS_TOTAL, &["shard"]);
    }

    /// A connection ended with `failure` (and Discord's close `code`), and
    /// the shard goes on with `action`.
    fn disconnected(&self, failure: Failure, code: Option<u16>, action: CloseAction) {
        if failure == Failure::Zombie {
            self.sink
                .increment(metrics::GATEWAY_ZOMBIE_TOTAL, &[&self.shard]);
        }
        if failure == Failure::Backpressure {
            self.sink
                .increment(metrics::GATEWAY_BACKPRESSURE_RESUMES_TOTAL, &[&self.shard]);
        }
        let Some(kind) = reconnect_kind(failure, action) else {
            return;
        };
        let code = code.map_or_else(|| "none".to_owned(), |code| code.to_string());
        self.sink.increment(
            metrics::GATEWAY_RECONNECTS_TOTAL,
            &[&self.shard, &code, kind],
        );
    }

    /// A message larger than the limit was dropped: counts it by its event
    /// name (`unknown` when the name is not known, or was not kept).
    fn oversized(&self, event: Option<&[u8]>) {
        let kind = event
            .and_then(|name| std::str::from_utf8(name).ok())
            .and_then(EventKind::from_name);
        self.sink.increment(
            metrics::GATEWAY_OVERSIZED_TOTAL,
            &[kind.map_or("unknown", EventKind::name)],
        );
        self.sink
            .increment(metrics::EVENTS_DROPPED_TOTAL, &["oversized"]);
    }

    /// A frame arrived: counts a dispatch by its event name, and records
    /// the latency a heartbeat acknowledgement measured.
    fn frame(&self, op: u8, event: Option<&[u8]>, session: &Session) {
        match op {
            0 => {
                match session.seq_check() {
                    SeqCheck::Gap { .. } => self
                        .sink
                        .increment(metrics::GATEWAY_SEQ_GAPS_TOTAL, &[&self.shard]),
                    SeqCheck::Duplicate => self
                        .sink
                        .increment(metrics::GATEWAY_SEQ_DUPLICATES_TOTAL, &[&self.shard]),
                    SeqCheck::Next => {}
                }
                // Only names RDA knows: the label stays bounded whatever
                // arrives. Unknown events are counted by the pipeline.
                if let Some(kind) = event
                    .and_then(|name| std::str::from_utf8(name).ok())
                    .and_then(EventKind::from_name)
                {
                    self.sink
                        .increment(metrics::GATEWAY_EVENTS_TOTAL, &[kind.name()]);
                }
            }
            11 => {
                if let Some(latency) = session.latency() {
                    self.sink.observe_duration(
                        metrics::GATEWAY_LATENCY_SECONDS,
                        &[&self.shard],
                        latency,
                    );
                }
            }
            _ => {}
        }
    }
}

/// The `kind` label of a reconnect, or `None` when the shard stops for
/// good instead of reconnecting.
fn reconnect_kind(failure: Failure, action: CloseAction) -> Option<&'static str> {
    match (failure, action) {
        (_, CloseAction::Fatal(_)) => None,
        (Failure::Zombie, _) => Some("zombie"),
        (Failure::Backpressure, _) => Some("backpressure"),
        (Failure::Connect | Failure::Unready | Failure::Tls | Failure::CloudflareBan, _) => {
            Some("connect_fail")
        }
        (_, CloseAction::Resume) => Some("resume"),
        (_, CloseAction::Identify) => Some("identify"),
    }
}

impl Shard {
    /// Reports the shard's step on the backpressure ladder.
    fn backpressure_level(&mut self, level: u8) {
        if let Some(metrics) = &mut self.metrics {
            metrics.backpressure_level(level);
        }
    }

    /// Whether a handle asked the shard to stop.
    fn stopping(&self) -> bool {
        self.stop.as_ref().is_some_and(Cancellation::is_cancelled)
    }

    /// Waits offline, before connecting for a new session, until a session
    /// start is available: refreshes the count if due and, while no start
    /// is left, waits until the limit resets.
    async fn wait_for_session_start(&mut self, cancel: &Cancellation) -> Result<(), ShardExit> {
        let Some(starts) = self.starts.clone() else {
            return Ok(());
        };
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(ShardExit::Cancelled),
                () = starts.refresh() => {}
            }
            let Some(until) = starts.exhausted_until() else {
                return Ok(());
            };
            tracing::warn!(
                shard = self.number,
                "no session starts are left for today; the shard stays offline until the limit \
                 resets in {}",
                describe_wait(until.saturating_duration_since(self.clock.mono()))
            );
            loop {
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(ShardExit::Cancelled),
                    request = control::requested(&mut self.control) => self.on_request_offline(request),
                    () = self.clock.sleep_until(until) => break,
                }
            }
        }
    }

    /// Waits offline until `until` after the reconnect budget ran out
    /// (`retry_after` from now), reporting it first: the metric, and a
    /// [`ShardEvent::ReconnectBudgetExhausted`] for the consumer. The event
    /// waits for room in the channel (it is the only notice of the pause),
    /// but never past `until`.
    async fn pause(
        &mut self,
        cancel: &Cancellation,
        retry_after: Duration,
        until: Mono,
    ) -> Result<(), ShardExit> {
        if let Some(metrics) = &self.metrics {
            metrics.sink.increment(
                metrics::GATEWAY_RECONNECT_BUDGET_EXHAUSTED_TOTAL,
                &[&metrics.shard],
            );
        }
        let event = ShardEvent::ReconnectBudgetExhausted { retry_after };
        tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ShardExit::Cancelled),
            sent = self.events.send(event) => {
                if sent.is_err() {
                    return Err(ShardExit::EventsClosed);
                }
            }
            () = self.clock.sleep_until(until) => return Ok(()),
        }
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(ShardExit::Cancelled),
                request = control::requested(&mut self.control) => self.on_request_offline(request),
                () = self.clock.sleep_until(until) => return Ok(()),
            }
        }
    }

    /// Leaves the session in `park`, if it can still be resumed. The shard
    /// closed its connection with 4000 (or was between connections), so
    /// Discord keeps the session for a while.
    fn park(self, park: &SessionPark) {
        let (Some(id), Some(seq)) = (self.session.session_id(), self.session.sequence()) else {
            return;
        };
        park.park(ParkedSession::new(
            id.to_owned(),
            self.session.resume_url().map(str::to_owned),
            // More when the shard stopped before Discord had sent again all
            // that an earlier process had received: the next one must still
            // know that those events may have been handled.
            seq.max(self.watermark.received_before()),
            self.watermark,
            self.clock.wall(),
        ));
    }

    /// After a panic: makes the session forget the event that was being
    /// handed on, so that the resume brings it again. Counting it as received
    /// would lose it without a trace.
    ///
    /// An event that panicked before is left out instead: it would only end
    /// the next connection too. Without its READY a session is of no use to
    /// the consumer, so it is given up then.
    fn take_back(&mut self) {
        let Some(HandingOn { seq, before }) = self.handing_on.take() else {
            return;
        };
        let Some(before) = before else {
            self.session.forget();
            return;
        };
        if seq.is_some() && self.panicked_at == seq {
            tracing::error!(
                shard = self.number,
                seq,
                "the same event ended the connection with a panic again; the event is left out"
            );
            return;
        }
        self.panicked_at = seq;
        self.session.go_back_to(before);
    }

    /// A request while the shard is offline and about to reconnect. A
    /// reconnect request can only turn the coming resume into an identify;
    /// it does not cut a backoff short. Commands other than the presence
    /// and queued voice states fail, as there is no session to send them
    /// on.
    fn on_request_offline(&mut self, request: Request) {
        match request {
            Request::Reconnect(Reconnect::Identify) => self.session.forget(),
            Request::Reconnect(_) => {}
            Request::Command { kind, reply } => self.on_command(kind, reply, false),
            Request::CommandsLeft(reply) => {
                let _ = reply.send(Err(GatewayCommandError::SessionInactive));
            }
        }
    }

    /// A command from a handle. The presence goes into its slot and
    /// becomes the one IDENTIFY carries, and a voice state nobody waits for
    /// is queued at any time; other commands are queued while
    /// the session is `connected` (READY or RESUMED arrived), and fail
    /// otherwise.
    fn on_command(&mut self, kind: CommandKind, reply: Reply, connected: bool) {
        match kind {
            CommandKind::Presence(presence, payload) => {
                self.session.set_presence(Some(presence));
                self.outbox.set_presence(payload);
                let _ = reply.send(Ok(()));
            }
            CommandKind::Voice(state, payload) => self.outbox.push_voice(&state, payload, reply),
            CommandKind::Send(payload) if connected => self.outbox.push(payload, reply),
            CommandKind::Send(_) => {
                let _ = reply.send(Err(GatewayCommandError::SessionInactive));
            }
        }
    }

    /// Logs why the network proxy keeps the shard offline, once per cause:
    /// "check the network" alone does not lead anyone to it.
    fn report_proxy(&mut self, problem: Option<String>) {
        if let Some(problem) = problem
            && self.proxy_problem.as_ref() != Some(&problem)
        {
            tracing::error!(
                shard = self.number,
                "the gateway cannot be reached through the network proxy {problem}. The shard \
                 keeps trying; the proxy comes from HTTPS_PROXY or ALL_PROXY, or the \
                 `network_proxy` setting"
            );
            self.proxy_problem = Some(problem);
        }
    }

    /// One connection, from connecting to its end. Returns the failure that
    /// ended it and Discord's close code, or an exit.
    async fn connection(
        &mut self,
        cancel: &Cancellation,
    ) -> Result<(Failure, Option<u16>), ShardExit> {
        #[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
        let compress = self
            .decompressor
            .as_ref()
            .and(self.compression)
            .map(Scheme::query_value);
        #[cfg(not(any(feature = "compress-zlib", feature = "compress-zstd")))]
        let compress = None;
        let url = self.session.url(&self.options_url, compress);
        tracing::debug!(shard = self.number, "connecting to the gateway");
        let connecting = timeout(
            &*self.clock,
            CONNECT_TIMEOUT,
            Box::pin(connect(
                &url,
                socket_limit(self.max_message),
                &self.network_proxy,
                self.metrics.as_ref().map(|metrics| &*metrics.sink),
            )),
        );
        let connected = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ShardExit::Cancelled),
            connected = connecting => connected,
        };
        let mut socket = match connected {
            Some(Ok(socket)) => socket,
            Some(Err(ConnectError { failure, proxy })) => {
                self.report_proxy(proxy);
                return Ok((failure, None));
            }
            None => {
                tracing::debug!(shard = self.number, "connecting to the gateway timed out");
                let proxy = proxy_of(&url, &self.network_proxy)
                    .map(|proxy| format!("{proxy}: connecting through it timed out"));
                self.report_proxy(proxy);
                return Ok((Failure::Connect, None));
            }
        };
        self.proxy_problem = None;
        self.session.on_open(self.clock.mono());
        // Jumps from before this connection (during a backoff) say nothing
        // about it.
        let opened_in = self.clock.epoch();
        #[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
        if let Some(decompressor) = &mut self.decompressor {
            decompressor.reset();
        }
        let mut identify: Option<BoxFuture<'static, Result<(), IdentifyBlocked>>> = None;
        // When the outbox can send next, if something waits.
        let mut outbox_wake: Option<Mono> = None;
        // Until when a full event channel or budget is waited for.
        let mut room_until: Option<Mono> = None;
        // A resume replays what the last connection could not hand on.
        self.held = None;
        loop {
            // A frame is only read when there is room for its event, so none
            // has to be dropped. Interactions wait too: the frames arrive in
            // one stream.
            let full = self.events.capacity() == 0;
            let held = self.held.as_ref().map(Bytes::len);
            let give_up_at = if full || held.is_some() {
                *room_until.get_or_insert_with(|| self.clock.mono().saturating_add(ROOM_PATIENCE))
            } else {
                room_until = None;
                Mono::from_nanos(u64::MAX)
            };
            let wake = match (self.session.next_wake(), outbox_wake) {
                (Some(a), Some(b)) => a.min(b),
                (a, b) => a
                    .or(b)
                    .unwrap_or_else(|| self.clock.mono().saturating_add(Duration::from_secs(3600))),
            };
            let step = tokio::select! {
                biased;
                () = cancel.cancelled() => {
                    // discord: discord-api-docs developers/events/gateway.mdx,
                    // "Disconnecting": 1000 invalidates the session, any
                    // other code keeps it resumable. Without a park nobody
                    // can resume it, and the bot would look online until
                    // Discord gives the session up.
                    let ends = self.stopping() || !self.parks;
                    let code = if ends { 1000 } else { 4000 };
                    close(&*self.clock, &mut socket, code).await;
                    return Err(ShardExit::Cancelled);
                }
                result = async { identify.as_mut().expect("guarded").await }, if identify.is_some() => {
                    identify = None;
                    match result {
                        Ok(()) => match self.session.identify(self.clock.mono()) {
                            // IDENTIFY carries the latest presence.
                            Some(payload) => {
                                self.outbox.clear_presence();
                                Step::Send(payload)
                            }
                            None => Step::None,
                        },
                        Err(IdentifyBlocked::Queue) => Step::Reconnect { code: 4000, failure: Failure::Connect },
                        Err(IdentifyBlocked::Refused(reason)) => {
                            tracing::error!(
                                shard = self.number,
                                error_code = reason.code(),
                                docs = %reason.docs_url(),
                                "the shard stops: {reason}"
                            );
                            // No session was started; end the connection.
                            close(&*self.clock, &mut socket, 1000).await;
                            return Err(ShardExit::Fatal(reason));
                        }
                    }
                }
                room = async { self.events.reserve().await.map(drop) }, if full => match room {
                    Ok(()) => Step::None,
                    Err(_) => return Err(ShardExit::EventsClosed),
                },
                charge = async { self.budget.charge(held.expect("guarded")).await }, if held.is_some() && !full => {
                    let frame = self.held.take().expect("guarded");
                    self.on_frame(frame, Some(charge))?
                }
                message = poll_fn(|cx| Pin::new(&mut socket).poll_next(cx)), if held.is_none() && !full => self.on_message(message)?,
                request = control::requested(&mut self.control) => match request {
                    Request::Reconnect(how) => Step::Reconnect {
                        code: how.close_code(),
                        failure: Failure::Requested { resume: how == Reconnect::Resume },
                    },
                    Request::Command { kind, reply } => {
                        // During the handshake there is no session to send
                        // on yet.
                        let connected = self.session.phase() == Phase::Connected;
                        self.on_command(kind, reply, connected);
                        Step::None
                    }
                    Request::CommandsLeft(reply) => {
                        let left = self.session.commands_left(self.clock.mono());
                        let waiting = u32::try_from(self.outbox.len()).unwrap_or(u32::MAX);
                        let _ = reply.send(left.map(|left| left.saturating_sub(waiting)));
                        Step::None
                    }
                },
                jump = async { self.jumps.as_mut().expect("guarded").next().await }, if self.jumps.is_some() => {
                    match jump {
                        // After a suspend the socket is most likely dead
                        // without knowing it; resume now instead of waiting
                        // for a missed heartbeat.
                        // A small step is a clock correction (NTP on a
                        // virtual machine): the connection lives on.
                        Some(jump) if jump.kind == JumpKind::Forward
                            && jump.by >= SUSPENDED_AFTER
                            && jump.epoch > opened_in =>
                        {
                            Step::Reconnect { code: 4000, failure: Failure::ClockJumped }
                        }
                        Some(_) => Step::None,
                        None => {
                            self.jumps = None;
                            Step::None
                        }
                    }
                }
                () = self.clock.sleep_until(give_up_at), if full || held.is_some() => Step::Reconnect {
                    code: 4000,
                    failure: Failure::Backpressure,
                },
                () = self.clock.sleep_until(wake) => self.session.poll(self.clock.mono()),
            };
            match step {
                Step::None | Step::Dispatch => {}
                Step::Identify => {
                    let clock = Arc::clone(&self.clock);
                    let sink = self.metrics.as_ref().map(|m| Arc::clone(&m.sink));
                    let turn = acquire_identify(
                        Arc::clone(&self.identify),
                        self.starts.clone(),
                        Arc::clone(&self.clock),
                        self.number,
                        self.max_concurrency,
                    );
                    identify = Some(Box::pin(async move {
                        let since = clock.mono();
                        let result = turn.await;
                        if let (Ok(()), Some(sink)) = (&result, sink) {
                            sink.observe_duration(
                                metrics::GATEWAY_IDENTIFY_QUEUE_WAIT_SECONDS,
                                &[],
                                clock.mono().saturating_duration_since(since),
                            );
                        }
                        result
                    }));
                }
                Step::Send(payload) => {
                    if !send(&*self.clock, &mut socket, Message::text(payload)).await {
                        return Ok((Failure::Zombie, None));
                    }
                }
                Step::Reconnect { code, failure } => {
                    if !matches!(failure, Failure::Closed(_)) {
                        close(&*self.clock, &mut socket, code).await;
                    }
                    let received = if let Failure::Closed(code) = failure {
                        code
                    } else {
                        None
                    };
                    return Ok((failure, received));
                }
            }
            // Send what the outgoing limit allows now.
            loop {
                match self.outbox.next(self.clock.mono(), &mut self.session) {
                    Next::Send {
                        payload,
                        reply,
                        kept,
                    } => {
                        let message = Message::text(payload.clone());
                        if !send(&*self.clock, &mut socket, message).await {
                            self.outbox.put_back(payload, reply, kept);
                            return Ok((Failure::Zombie, None));
                        }
                        if let Some(reply) = reply {
                            let _ = reply.send(Ok(()));
                        }
                    }
                    Next::WaitUntil(at) => {
                        outbox_wake = Some(at);
                        break;
                    }
                    Next::Idle => {
                        outbox_wake = None;
                        break;
                    }
                }
            }
        }
    }

    /// What follows a message dropped for its size: nothing, except while
    /// the shard waits for READY, which is then the dropped message.
    /// Identifying again would get the same READY and spend another
    /// session start, so the shard stops.
    fn after_dropped(&self) -> Result<Step, ShardExit> {
        if self.session.phase() == Phase::Identifying {
            return Err(ShardExit::Fatal(FatalReason::ReadyTooLarge));
        }
        Ok(Step::None)
    }

    /// Copies an uncompressed message out of the socket's buffer, or drops
    /// it (logged and counted) when it is larger than the limit; the
    /// session never sees a dropped message, so the connection goes on.
    fn copy_within_limit(&self, payload: &[u8]) -> Option<Bytes> {
        if payload.len() <= self.max_message {
            return Some(Bytes::copy_from_slice(payload));
        }
        // The envelope is read only to say which event is lost.
        let envelope = peek(payload).ok();
        let event = envelope
            .as_ref()
            .and_then(|envelope| envelope.event_name(payload));
        tracing::warn!(
            shard = self.number,
            bytes = payload.len(),
            limit = self.max_message,
            seq = envelope.as_ref().and_then(|envelope| envelope.seq),
            event = event.map(String::from_utf8_lossy).as_deref(),
            "dropped a gateway message larger than the limit; \
             its event is lost (raise the message limit if this repeats)"
        );
        if let Some(metrics) = &self.metrics {
            metrics.oversized(event);
        }
        let event = event
            .and_then(|name| std::str::from_utf8(name).ok())
            .and_then(EventKind::from_name);
        // Only a lost GUILD_CREATE needs its guild: the cache fetches it
        // over REST instead. This reads the whole payload once more, but
        // builds nothing but the ID.
        let guild_id = (event == Some(EventKind::GuildCreate))
            .then(|| peek::guild_id(payload))
            .flatten()
            .and_then(rda_model::id::GuildId::new);
        self.report_oversized(event, guild_id, payload.len());
        None
    }

    /// Tells the consumer that a message was dropped, if the channel has
    /// room; a full channel is not waited for (the drop is logged and
    /// counted already).
    fn report_oversized(
        &self,
        event: Option<EventKind>,
        guild_id: Option<rda_model::id::GuildId>,
        bytes: usize,
    ) {
        let notice = ShardEvent::Oversized(OversizedMessage {
            event,
            guild_id,
            bytes,
        });
        if self.events.try_send(notice).is_err() && guild_id.is_some() {
            tracing::warn!(
                shard = self.number,
                guild = guild_id.map(rda_model::id::GuildId::get),
                "the event channel is full, so the guild of a dropped GUILD_CREATE is not \
                 refreshed over REST"
            );
        }
    }

    /// Handles one socket message; returns the step it causes.
    fn on_message(
        &mut self,
        message: Option<Result<Message, tokio_websockets::Error>>,
    ) -> Result<Step, ShardExit> {
        let message = match message {
            Some(Ok(message)) => message,
            Some(Err(tokio_websockets::Error::PayloadTooLong { len, max_len })) => {
                // The socket refused the message unread: its sequence number
                // and event are unknown, and the socket is closed. A resume
                // would replay it, so the governor starts a new session.
                tracing::warn!(
                    shard = self.number,
                    bytes = len,
                    limit = self.max_message,
                    accepted = max_len,
                    "a gateway message is too large to receive, so the connection ends and \
                     a new session starts; its event and the events until the new READY are \
                     lost (raise the message limit if this repeats)"
                );
                if let Some(metrics) = &self.metrics {
                    metrics.oversized(None);
                }
                self.report_oversized(None, None, len);
                if self.session.phase() == Phase::Identifying {
                    return self.after_dropped();
                }
                return Ok(Step::Reconnect {
                    code: 1000,
                    failure: Failure::Oversized,
                });
            }
            Some(Err(_)) | None => return Ok(closed(None)),
        };
        if let Some((code, _)) = message.as_close() {
            return Ok(closed(Some(u16::from(code))));
        }
        let frame: Bytes = if message.is_binary() {
            #[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
            match self
                .decompressor
                .as_mut()
                .map(|d| d.push(message.as_payload()))
            {
                Some(Ok(Inflated::Message(bytes))) => bytes,
                Some(Ok(Inflated::Partial)) => return Ok(Step::None),
                Some(Ok(Inflated::Oversized { size })) => {
                    // Its contents were not kept; the event name and guild
                    // were read while it was decompressed.
                    let (name, guild) = self
                        .decompressor
                        .as_ref()
                        .and_then(Decompressor::dropped_event)
                        .map(|(name, guild)| (name.map(<[u8]>::to_vec), guild))
                        .unwrap_or_default();
                    tracing::warn!(
                        shard = self.number,
                        bytes = size,
                        limit = self.max_message,
                        event = name.as_deref().map(String::from_utf8_lossy).as_deref(),
                        "dropped a compressed gateway message larger than the limit; \
                         its event is lost (raise the message limit if this repeats)"
                    );
                    if let Some(metrics) = &self.metrics {
                        metrics.oversized(name.as_deref());
                    }
                    let event = name
                        .as_deref()
                        .and_then(|name| std::str::from_utf8(name).ok())
                        .and_then(EventKind::from_name);
                    // As for an uncompressed message, only a lost
                    // GUILD_CREATE needs its guild.
                    let guild_id = guild
                        .filter(|_| event == Some(EventKind::GuildCreate))
                        .and_then(rda_model::id::GuildId::new);
                    self.report_oversized(event, guild_id, size);
                    if event == Some(EventKind::Ready) {
                        return Err(ShardExit::Fatal(FatalReason::ReadyTooLarge));
                    }
                    return self.after_dropped();
                }
                Some(Err(_)) => {
                    if let Some(metrics) = &self.metrics {
                        metrics
                            .sink
                            .increment(metrics::GATEWAY_DECOMPRESS_ERRORS_TOTAL, &[&metrics.shard]);
                    }
                    return Ok(Step::Reconnect {
                        code: 4000,
                        failure: Failure::Decompress,
                    });
                }
                None => match self.copy_within_limit(message.as_payload()) {
                    Some(frame) => frame,
                    None => return self.after_dropped(),
                },
            }
            #[cfg(not(any(feature = "compress-zlib", feature = "compress-zstd")))]
            match self.copy_within_limit(message.as_payload()) {
                Some(frame) => frame,
                None => return self.after_dropped(),
            }
        } else if message.is_text() {
            match self.copy_within_limit(message.as_payload()) {
                Some(frame) => frame,
                None => return self.after_dropped(),
            }
        } else {
            return Ok(Step::None);
        };
        self.on_frame(frame, None)
    }

    /// Passes a payload to the session and hands on its event.
    ///
    /// `charge` is the room in the byte budget that a [held](Self::held)
    /// event was given.
    fn on_frame(&mut self, frame: Bytes, charge: Option<Charge>) -> Result<Step, ShardExit> {
        let Ok(envelope) = peek(&frame) else {
            tracing::warn!(
                shard = self.number,
                "dropped a gateway message that is not valid JSON"
            );
            return Ok(Step::None);
        };
        // A dispatch must find room before the session records its sequence
        // number: a frame dropped after that would be skipped by the resume.
        let is_interaction = envelope.op == 0
            && envelope.event_name(&frame) == Some(b"INTERACTION_CREATE".as_slice());
        let room = match (envelope.op, is_interaction, &self.interactions) {
            // Interactions bypass the byte budget; a full channel sheds the
            // frame (counted) rather than stalling the shard, and a closed
            // one falls back to the event channel.
            (0, true, Some(interactions)) if !interactions.sender().is_closed() => {
                match interactions.sender().try_reserve() {
                    Ok(permit) => Room::Interaction(Some(permit)),
                    Err(_) => {
                        interactions.count_shed();
                        if let Some(metrics) = &self.metrics {
                            metrics
                                .sink
                                .increment(metrics::EVENTS_DROPPED_TOTAL, &["interactions_full"]);
                        }
                        Room::Interaction(None)
                    }
                }
            }
            (0, ..) => {
                let charge = charge
                    .or_else(|| self.budget.try_charge(frame.len()).ok())
                    .or_else(|| {
                        // The READY of a new session does not wait for room.
                        // Giving up on it would throw away a session start,
                        // of which Discord allows only so many a day; once
                        // there is a session, a resume costs nothing.
                        let identifying = self.session.phase() == Phase::Identifying;
                        identifying.then(|| self.budget.overdraw(frame.len()))
                    });
                let Some(charge) = charge else {
                    self.held = Some(frame);
                    return Ok(Step::None);
                };
                match self.events.try_reserve() {
                    Ok(permit) => Room::Event(permit, charge),
                    Err(mpsc::error::TrySendError::Full(())) => {
                        return Ok(Step::Reconnect {
                            code: 4000,
                            failure: Failure::Backpressure,
                        });
                    }
                    Err(mpsc::error::TrySendError::Closed(())) => {
                        return Err(ShardExit::EventsClosed);
                    }
                }
            }
            _ => Room::None,
        };
        let before = self.session.phase();
        let now = self.clock.mono();
        self.handing_on = (envelope.op == 0).then(|| HandingOn {
            seq: envelope.seq,
            before: self.session.sequence(),
        });
        let step = match self
            .session
            .on_frame(&frame, &envelope, now, fastrand::f64())
        {
            Ok(step) => step,
            Err(_) => Step::Reconnect {
                code: 4000,
                failure: Failure::Decompress,
            },
        };
        if let Some(metrics) = &self.metrics {
            metrics.frame(envelope.op, envelope.event_name(&frame), &self.session);
        }
        // discord: developers/events/gateway-events.mdx, "Reconnect" (opcode
        // 7) and "Invalid Session" (opcode 9, `d` says whether the session
        // may be resumed).
        if matches!(envelope.op, 7 | 9)
            && let Some(tap) = &self.tap
        {
            tap.control(self.number, &frame);
        }
        // discord: developers/events/gateway.mdx, "Sending Heartbeats":
        // opcode 11 acknowledges a heartbeat.
        if envelope.op == 11
            && let (Some(control), Some(latency)) = (&self.control, self.session.latency())
        {
            control.record_latency(latency);
        }
        let after = self.session.phase();
        if before != after {
            tracing::debug!(shard = self.number, phase = ?after, "the gateway session changed phase");
        }
        if before != Phase::Connected && after == Phase::Connected {
            tracing::info!(
                shard = self.number,
                resumed = before == Phase::Resuming,
                "the shard is connected"
            );
            self.governor.on_up(now);
            if let Some(metrics) = &mut self.metrics {
                metrics.backpressure_level(LEVEL_NORMAL);
            }
        }
        if step == Step::Dispatch {
            if envelope.event_name(&frame) == Some(b"READY".as_slice()) {
                self.watermark.new_session();
                self.panicked_at = None;
                if let Some(id) = self.session.session_id() {
                    self.watermark.name_session(id, 0);
                }
            }
            if let Some(tap) = &self.tap {
                tap.dispatch(self.number, &frame);
            }
            // A refused frame counts as handled: dropping its token
            // completes the sequence number, and the unused room is freed.
            let room = match &self.filter {
                Some(filter) if !filter.admit(self.number, &frame) => Room::None,
                _ => room,
            };
            // After the code that may panic: a number is issued only once,
            // and the event may have to come again.
            let seq = envelope.seq.and_then(|seq| self.watermark.issue(seq, now));
            match room {
                Room::Event(permit, charge) => permit.send(ShardEvent::Dispatch {
                    frame,
                    charge,
                    seq,
                    received_at: now,
                    trace: None,
                }),
                Room::Interaction(Some(permit)) => {
                    permit.send(InteractionFrame::new(self.number, frame, now, seq));
                }
                // Shed: dropping the token completes the sequence number.
                Room::Interaction(None) | Room::None => drop(seq),
            }
        }
        self.handing_on = None;
        Ok(step)
    }
}

/// Where an accepted dispatch goes, decided before the session records its
/// sequence number.
enum Room<'a> {
    /// Not a dispatch.
    None,
    /// The event channel, with the frame's budget charge.
    Event(mpsc::Permit<'a, ShardEvent>, Charge),
    /// The interaction channel; `None` when the frame was shed.
    Interaction(Option<mpsc::Permit<'a, InteractionFrame>>),
}

/// Logs why a connection ended and what happens next.
fn log_disconnect(shard: u32, failure: Failure, code: Option<u16>, plan: &Plan, reconnects: u64) {
    match plan.action {
        CloseAction::Fatal(reason) => {
            tracing::error!(
                shard,
                ?failure,
                ?code,
                ?reason,
                error_code = reason.code(),
                docs = %reason.docs_url(),
                "the shard stopped for good"
            );
        }
        _ if plan.budget_exhausted => tracing::error!(
            shard,
            ?failure,
            ?code,
            retry_after = ?plan.delay,
            "the gateway connection kept failing for the same reason, so the shard stays \
             offline for {} and then starts over with a new session; check the network, \
             proxies and firewalls between the bot and Discord, and Discord's status page \
             (earlier failures are logged at DEBUG)",
            describe_wait(plan.delay)
        ),
        // Unlike a network that is away, this rarely ends by itself.
        _ if failure == Failure::Tls => tracing::warn!(
            shard,
            retry_after = ?plan.delay,
            "the TLS handshake with the gateway failed; check the system clock and whether a \
             proxy or a login page of the network answers for Discord"
        ),
        action if reconnects == 0 => tracing::info!(
            shard,
            ?failure,
            ?code,
            ?action,
            delay = ?plan.delay,
            "the gateway connection ended; reconnecting"
        ),
        action => tracing::debug!(
            shard,
            ?failure,
            ?code,
            ?action,
            delay = ?plan.delay,
            reconnects,
            "the gateway connection ended; reconnecting"
        ),
    }
}

fn closed(code: Option<u16>) -> Step {
    Step::Reconnect {
        code: 1000,
        failure: Failure::Closed(code),
    }
}

/// The largest WebSocket message the socket accepts for a shard whose
/// message limit is `max_message`. Room above the limit lets an
/// uncompressed message that is too large be received and dropped, with
/// the connection kept; twice the limit is what an accepted message at the
/// limit costs anyway (the socket's buffer and the copy the shard keeps).
fn socket_limit(max_message: usize) -> usize {
    max_message.saturating_mul(2)
}

/// Sends one message and flushes it, within the write timeout. Returns
/// `false` when the connection is dead. The send is raced against the
/// timeout only because a timed-out socket is dropped right after.
async fn send(clock: &dyn Clock, socket: &mut Socket, message: Message) -> bool {
    let write = async {
        poll_fn(|cx| Pin::new(&mut *socket).poll_ready(cx)).await?;
        Pin::new(&mut *socket).start_send(message)?;
        poll_fn(|cx| Pin::new(&mut *socket).poll_flush(cx)).await
    };
    matches!(timeout(clock, WRITE_TIMEOUT, write).await, Some(Ok(())))
}

/// Sends a close frame with `code` and waits for the server's close frame,
/// at most [`CLOSE_TIMEOUT`] in all.
///
/// Waiting for the reply completes the closing handshake. Dropping the
/// socket right after sending would leave unread frames in its receive
/// buffer, and some systems (Windows) then reset the connection, which can
/// make the server lose the close frame and with it the close code.
async fn close(clock: &dyn Clock, socket: &mut Socket, code: u16) {
    if let Ok(code) = CloseCode::try_from(code) {
        let _ = timeout(clock, CLOSE_TIMEOUT, async {
            if !send(clock, socket, Message::close(Some(code), "")).await {
                return;
            }
            // Frames that were already in flight are read and dropped.
            while let Some(Ok(message)) = poll_fn(|cx| Pin::new(&mut *socket).poll_next(cx)).await {
                if message.is_close() {
                    break;
                }
            }
        })
        .await;
    }
}

/// Runs `future` until it finishes or `duration` passes on `clock`.
async fn timeout<F: Future>(clock: &dyn Clock, duration: Duration, future: F) -> Option<F::Output> {
    tokio::select! {
        output = future => Some(output),
        () = clock.sleep(duration) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reconnects_are_labelled_by_cause_then_by_action() {
        let kind = reconnect_kind;
        assert_eq!(kind(Failure::Zombie, CloseAction::Resume), Some("zombie"));
        assert_eq!(
            kind(Failure::Backpressure, CloseAction::Resume),
            Some("backpressure")
        );
        assert_eq!(
            kind(Failure::Connect, CloseAction::Identify),
            Some("connect_fail")
        );
        assert_eq!(
            kind(Failure::Reconnect, CloseAction::Resume),
            Some("resume")
        );
        assert_eq!(
            kind(Failure::Closed(Some(4009)), CloseAction::Identify),
            Some("identify")
        );
        assert_eq!(
            kind(
                Failure::Closed(Some(4004)),
                CloseAction::Fatal(FatalReason::TokenInvalid)
            ),
            None
        );
    }
}
