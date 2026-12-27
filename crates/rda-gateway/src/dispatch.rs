//! [`Dispatch`]: where the processing pipeline hands parsed events.
//!
//! The pipeline parses each frame, then offers the result to a [`Dispatch`]
//! implementation without ever waiting: [`try_dispatch`](Dispatch::try_dispatch)
//! either takes the event or hands it back as [`Overflow`]. The `rda` crate's
//! executor implements the trait with its keyed lanes; a standalone gateway
//! user can implement it over a channel.

use std::any::Any;
use std::fmt;
use std::panic::{AssertUnwindSafe, RefUnwindSafe, UnwindSafe};
use std::sync::{Arc, OnceLock};

use bytes::Bytes;
use rda_base::rt::{MaybeSend, MaybeSync};
use rda_base::time::Mono;
use rda_base::trace::TraceContext;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::json::JsonError;

use crate::pipeline::budget::Charge;
use crate::pipeline::watermark::SeqToken;

/// A dispatch whose `t` this version of RDA does not know (a new Discord
/// event). Its `d` is handed on unparsed.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RawDispatch {
    /// The event name.
    pub t: String,
    /// The raw JSON of `d`.
    pub d: Bytes,
}

/// A known dispatch that could not be parsed: Discord sent a shape RDA does
/// not expect. The event counts as processed; handlers registered for parse
/// errors can still look at the raw payload.
#[derive(Debug)]
#[non_exhaustive]
pub struct DispatchParseError {
    /// The event.
    pub kind: EventKind,
    /// The raw frame.
    pub raw: Bytes,
    /// What went wrong.
    pub error: JsonError,
    /// The dispatch's sequence number (`s`), read from the raw frame, so a
    /// log line or handler can point at the exact event of the session.
    /// `None` when the frame carries none (`s` missing or `null`), as for
    /// events replayed from another source without one.
    pub seq: Option<u64>,
}

impl DispatchParseError {
    /// The guild the event belongs to, read from the raw frame: the
    /// top-level `guild_id` of its payload, or `id` for `GUILD_CREATE`,
    /// `GUILD_UPDATE` and `GUILD_DELETE`.
    ///
    /// Only those fields are read, so a field of the wrong type elsewhere
    /// (the usual reason an event does not parse) does not hide the guild.
    /// `None` for an event without a guild, and when the payload is not
    /// valid JSON or the ID itself is malformed.
    ///
    /// With the cache (feature `cache`), the pipeline uses it to mark the
    /// guild `Suspect` when the event can have changed the guild's
    /// structure, members or voice states, so the update the cache missed
    /// is repaired (see `Stages::cache`).
    pub fn guild_id(&self) -> Option<rda_model::id::GuildId> {
        crate::shard::peek::guild_id(&self.raw).and_then(rda_model::id::GuildId::new)
    }
}

/// A connection-level event of a shard, delivered in order with its
/// dispatches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Lifecycle {
    /// The connection ended.
    #[non_exhaustive]
    Disconnected {
        /// Discord's close code, if it sent one.
        code: Option<u16>,
        /// Whether the shard will reconnect.
        will_reconnect: bool,
    },
    /// The same failure kept repeating until the shard's reconnect budget
    /// ran out: the shard stays offline for `retry_after` (30 minutes),
    /// then starts over with a new session. Comes after the
    /// [`Disconnected`](Self::Disconnected) of the connection that used the
    /// budget up. The shard does not stop; its next `READY` shows that it
    /// recovered. See [`governor`](crate::shard::governor).
    #[non_exhaustive]
    ReconnectBudgetExhausted {
        /// How long the shard stays offline.
        retry_after: std::time::Duration,
    },
    /// Processing an event panicked twice, so it was not dispatched; this
    /// notice takes its place and its sequence number. See
    /// [`quarantine`](crate::pipeline::quarantine).
    Quarantined(crate::pipeline::quarantine::QuarantineRecord),
    /// The shard dropped a message larger than its limit, so its event is
    /// lost. With the cache, the guild of a dropped `GUILD_CREATE` was
    /// marked for a REST refetch before this notice was dispatched (see
    /// [`OversizedMessage`](crate::shard::task::OversizedMessage)).
    Oversized(crate::shard::task::OversizedMessage),
    /// A guild whose gateway data was lost (its `GUILD_CREATE` did not
    /// parse or was too large to receive) was restored from a fresh REST
    /// copy and is `Partial` in the cache (feature `cache`): it stands in for
    /// the `GUILD_CREATE` that never arrived, for whatever counts the
    /// guilds of a session, such as readiness after `READY`. Dispatched by
    /// the processing task right after the refresh ran, without a sequence
    /// number. Unlike a `GUILD_CREATE` it carries no guild data: read the
    /// guild from the cache, which the processing task is given with
    /// `Stages::cache`.
    #[non_exhaustive]
    GuildRefilled {
        /// The restored guild.
        guild_id: rda_model::id::GuildId,
    },
    /// The shard's session ended although the shard goes on: it starts a
    /// new one, and the events Discord did not deliver on the old one are
    /// lost. Follows the [`Disconnected`](Self::Disconnected) of the
    /// connection that ended it.
    SessionInvalidated,
    /// Every shard this process runs was ready at least once: connected,
    /// with its guilds received. Dispatched by the `rda` client, once per
    /// run, not by a shard; the envelope's shard is the first one of the
    /// process.
    #[non_exhaustive]
    AllShardsReady {
        /// How many shards this process runs.
        shards: u32,
    },
    /// The bot left a guild while it was offline. Dispatched by the `rda`
    /// client, not by a shard, when a shard's `READY` does not list a guild
    /// that the client had stored and Discord confirms that the bot is not in
    /// it.
    #[non_exhaustive]
    GuildLeft {
        /// The guild.
        guild_id: rda_model::id::GuildId,
    },
}

/// For tests and for whatever feeds a dispatcher itself, as the variants may
/// get more fields.
impl Lifecycle {
    /// A [`Disconnected`](Self::Disconnected) notice, with Discord's close
    /// code.
    pub const fn disconnected(code: Option<u16>, will_reconnect: bool) -> Self {
        Self::Disconnected {
            code,
            will_reconnect,
        }
    }

    /// A [`ReconnectBudgetExhausted`](Self::ReconnectBudgetExhausted) notice.
    pub const fn reconnect_budget_exhausted(retry_after: std::time::Duration) -> Self {
        Self::ReconnectBudgetExhausted { retry_after }
    }

    /// A [`GuildRefilled`](Self::GuildRefilled) notice.
    pub const fn guild_refilled(guild_id: rda_model::id::GuildId) -> Self {
        Self::GuildRefilled { guild_id }
    }

    /// An [`AllShardsReady`](Self::AllShardsReady) notice for `shards` shards.
    pub const fn all_shards_ready(shards: u32) -> Self {
        Self::AllShardsReady { shards }
    }

    /// A [`GuildLeft`](Self::GuildLeft) notice.
    pub const fn guild_left(guild_id: rda_model::id::GuildId) -> Self {
        Self::GuildLeft { guild_id }
    }
}

/// What an [`Envelope`] carries.
#[derive(Debug)]
#[non_exhaustive]
pub enum Payload {
    /// A parsed dispatch event.
    Event(DispatchEvent),
    /// A dispatch of an unknown type.
    Unknown(Box<RawDispatch>),
    /// A known dispatch that failed to parse.
    ParseError(Box<DispatchParseError>),
    /// A connection-level event.
    Lifecycle(Lifecycle),
    /// An event the cache produced in place of the dispatch that caused it
    /// (feature `cache`): see
    /// [`Stages::cache`](crate::pipeline::process::Stages::cache).
    #[cfg(feature = "cache")]
    Cache(rda_cache::CacheEvent),
}

impl Payload {
    /// The size of the struct the event was parsed into, without the text
    /// and lists it points to, which are about as large as they were in the
    /// frame. 0 for what is not a typed event.
    pub(crate) fn struct_size(&self) -> usize {
        /// The size behind the box of each listed kind.
        macro_rules! boxed_sizes {
            ($event:expr, $($kind:ident)*) => {
                match $event {
                    $(DispatchEvent::$kind(data) => size_of_val(&**data),)*
                    _ => 0,
                }
            };
        }
        match self {
            Self::Event(event) => boxed_sizes!(
                event,
                ApplicationCommandPermissionsUpdate AutoModerationActionExecution
                AutoModerationRuleCreate AutoModerationRuleDelete
                AutoModerationRuleUpdate ChannelCreate ChannelDelete ChannelInfo
                ChannelPinsUpdate ChannelUpdate EntitlementCreate EntitlementDelete
                EntitlementUpdate GuildAuditLogEntryCreate GuildBanAdd
                GuildBanRemove GuildCreate GuildDelete GuildEmojisUpdate
                GuildIntegrationsUpdate GuildMembersChunk GuildMemberAdd
                GuildMemberRemove GuildMemberUpdate GuildRoleCreate GuildRoleDelete
                GuildRoleUpdate GuildScheduledEventCreate GuildScheduledEventDelete
                GuildScheduledEventUpdate GuildScheduledEventUserAdd
                GuildScheduledEventUserRemove GuildSoundboardSoundsUpdate
                GuildSoundboardSoundCreate GuildSoundboardSoundDelete
                GuildSoundboardSoundUpdate GuildStickersUpdate GuildUpdate
                IntegrationCreate IntegrationDelete IntegrationUpdate
                InteractionCreate InviteCreate InviteDelete MessageCreate
                MessageDelete MessageDeleteBulk MessagePollVoteAdd
                MessagePollVoteRemove MessageReactionAdd MessageReactionRemove
                MessageReactionRemoveAll MessageReactionRemoveEmoji MessageUpdate
                PresenceUpdate RateLimited Ready SoundboardSounds
                StageInstanceCreate StageInstanceDelete StageInstanceUpdate
                SubscriptionCreate SubscriptionDelete SubscriptionUpdate
                ThreadCreate ThreadDelete ThreadListSync ThreadMembersUpdate
                ThreadMemberUpdate ThreadUpdate TypingStart UserUpdate
                VoiceChannelEffectSend VoiceChannelStartTimeUpdate
                VoiceChannelStatusUpdate VoiceServerUpdate VoiceStateUpdate
                WebhooksUpdate
            ),
            _ => 0,
        }
    }
}

/// One event on its way to the handlers.
///
/// The envelope holds the event's sequence token and its share of the byte
/// budget: drop the envelope (or just those) once every handler finished or
/// gave up on the event, and not before. That completes the sequence number
/// for the watermark and frees budget for the shard.
#[derive(Debug)]
#[non_exhaustive]
pub struct Envelope {
    /// The shard that received the event.
    pub shard: u32,
    /// The dispatch's sequence number, if it has one.
    pub seq: Option<u64>,
    /// When the shard task received the frame.
    pub received_at: Mono,
    /// The event.
    pub payload: Payload,
    /// Completes the sequence number when dropped.
    pub seq_token: Option<SeqToken>,
    /// The frame's byte budget charge, released when dropped.
    pub charge: Option<Charge>,
    /// The trace the event belongs to: the context its source carried
    /// (the W3C `traceparent` of an event from a broker), or `None` for
    /// events a shard of this process received, whose trace starts when
    /// they are dispatched.
    pub trace: Option<TraceContext>,
    /// For an update event, the cached value it replaced; for a delete
    /// event, the cached value it removed. Read just before the cache
    /// applied the event (feature `cache`, with
    /// [`Stages::cache`](crate::pipeline::process::Stages::cache)). `None`
    /// when the cache does not keep it or the event was a repeat.
    #[cfg(feature = "cache")]
    pub old: Option<rda_cache::OldValue>,
    /// Whether the event is a `GUILD_CREATE` for a guild the bot was just
    /// added to, rather than one it was in already. The pipeline leaves it
    /// `false`: telling the two apart takes the guild list of the session,
    /// which the `rda` client keeps.
    pub joined: bool,
    /// The event as its takers share it; for the `rda` crate only.
    #[doc(hidden)]
    pub shared: Shared,
}

/// One event behind an `Arc` for everybody who takes it: waits, streams,
/// middleware and handlers. Made when the first one asks, so an event nobody
/// takes is not copied. For the `rda` crate only.
#[doc(hidden)]
#[derive(Default)]
pub struct Shared {
    /// The data of the event, by the type of its kind. Nothing in here can
    /// change, so a panic leaves nothing half done; `dyn Any` cannot say so.
    data: OnceLock<AssertUnwindSafe<Arc<dyn Any + Send + Sync>>>,
    /// The whole dispatch.
    dispatch: OnceLock<Arc<DispatchEvent>>,
}

impl Shared {
    /// `data`, the data of the event of this envelope, shared.
    pub fn data<T: Clone + Send + Sync + 'static>(&self, data: &T) -> Arc<T> {
        let shared = self
            .data
            .get_or_init(|| AssertUnwindSafe(Arc::new(data.clone())));
        // Always the same type: an envelope holds one event.
        Arc::downcast(Arc::clone(&shared.0)).unwrap_or_else(|_| Arc::new(data.clone()))
    }

    /// `dispatch`, the event of this envelope, shared.
    pub fn dispatch(&self, dispatch: &DispatchEvent) -> Arc<DispatchEvent> {
        Arc::clone(self.dispatch.get_or_init(|| Arc::new(dispatch.clone())))
    }
}

/// What a published type can do with threads and panics is part of it, and a
/// private field is enough to take it away.
const _: () = {
    const fn check<T: Send + Sync + UnwindSafe + RefUnwindSafe>() {}
    check::<Envelope>();
    check::<Overflow>();
};

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared")
            .field("data", &self.data.get().is_some())
            .field("dispatch", &self.dispatch.get().is_some())
            .finish()
    }
}

impl Envelope {
    /// Drops the envelope *without* completing its sequence number (see
    /// [`SeqToken::leave_unfinished`]): for an event a shutdown drops
    /// before it was handled, so a resumed session replays it.
    pub fn leave_unfinished(mut self) {
        if let Some(token) = self.seq_token.take() {
            token.leave_unfinished();
        }
    }

    /// An envelope for `payload` from `shard`, received at `received_at`,
    /// without a sequence number, token or budget charge: for events from
    /// other sources and for tests.
    pub fn new(shard: u32, received_at: Mono, payload: Payload) -> Self {
        Self {
            shard,
            seq: None,
            received_at,
            payload,
            seq_token: None,
            charge: None,
            trace: None,
            #[cfg(feature = "cache")]
            old: None,
            shared: Shared::default(),
            joined: false,
        }
    }

    /// The envelope, as part of the trace `trace` (`None` for none).
    #[must_use]
    pub fn with_trace(mut self, trace: Option<TraceContext>) -> Self {
        self.trace = trace;
        self
    }
}

/// The dispatcher had no room; the envelope is handed back unchanged.
#[derive(Debug)]
pub struct Overflow(pub Envelope);

impl fmt::Display for Overflow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the event dispatcher is full; handlers are not keeping up")
    }
}

impl std::error::Error for Overflow {}

/// Receives parsed events from the processing pipeline.
///
/// Implementations must never block or wait: the pipeline calls these from
/// its own task, and a wait there stalls every shard it serves.
pub trait Dispatch: MaybeSend + MaybeSync + 'static {
    /// Takes `envelope` or hands it back.
    ///
    /// # Errors
    ///
    /// [`Overflow`] with the envelope when there is no room.
    // The envelope goes back by value, without an allocation; a full
    // dispatcher is rare and the copy is cheap.
    #[allow(clippy::result_large_err)]
    fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow>;

    /// Frees room by abandoning the queue of the most backed-up key (the
    /// abandoned events are counted, and their sequence tokens dropped).
    /// Returns how many events were abandoned; `0` when there is nothing to
    /// abandon. Called when [`try_dispatch`](Self::try_dispatch) overflowed,
    /// before the pipeline stops taking frames from its shard.
    fn abandon_heaviest_key(&self) -> usize {
        0
    }
}
