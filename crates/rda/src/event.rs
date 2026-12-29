//! Gateway events: handlers registered with
//! [`ClientBuilder::on`](crate::client::ClientBuilder::on).
//!
//! A handler is an async function or closure whose first parameter is an
//! event type, followed by up to six values built from the context
//! ([`FromEventCtx`]: [`EventCtx`], [`State<T>`], [`Http`]):
//!
//! ```ignore
//! Client::builder(token)
//!     .on(async |message: MessageCreate| {
//!         println!("{}: {}", message.author.username, message.content);
//!         Ok(())
//!     })
//!     .on(async |member: GuildMemberAdd, State(greeting): State<Greeting>| {
//!         // ..
//!         Ok(())
//!     })
//! ```
//!
//! The closure's parameter needs its type written out: it selects the
//! event. Each event type derefs to Discord's payload, so its fields read
//! directly (`message.content`). The intents the handlers need are added
//! to the client's intents by themselves; privileged ones must still be
//! enabled in the developer portal.
//!
//! Handlers run on the keyed executor: events of one channel, guild or
//! member run in the order Discord sent them, others in parallel. Several
//! handlers of one event run one after the other, in the order they were
//! registered.
//!
//! Each handler may work for a minute
//! ([`event_handler_timeout`](crate::client::ClientBuilder::event_handler_timeout)).
//! One that takes longer is dropped, one that panics ends there, and both
//! are reported like an error it returned; the other handlers of the event
//! still run. A handler should not hold its key for long either: spawn long
//! work instead.
//!
//! Waiting is different from working: while a handler awaits
//! [`wait_for`](EventCtx::wait_for), [`collect`](EventCtx::collect) or a
//! prompt, its limit stands still, and the next events of its key and the
//! other handlers of its event run. After the wait it goes on beside them,
//! with its whole limit again. When the client stops, handlers that wait
//! are dropped.
//!
//! The bot's own messages do not reach [`MessageCreate`] handlers unless
//! [`include_own_messages`](crate::client::ClientBuilder::include_own_messages)
//! is set, so a bot that answers messages cannot answer itself in a loop.
//! Messages of webhooks do reach them, also of webhooks the bot made: their
//! author is the webhook. A bot that posts through a webhook skips messages
//! with a `webhook_id`.
//!
//! [`State<T>`]: crate::interaction::ctx::State
//! [`Http`]: rda_http::client::Http

use std::ops::Deref;
use std::sync::Arc;

use rda_gateway::dispatch::{Payload, Shared};
use rda_model::gateway::{DispatchEvent, EventKind, Intents};

pub mod audit;
mod cached;
mod context;
mod delete;
mod dispatch;
mod expressions;
pub(crate) mod gated;
mod handler;
mod joined;
mod left;
mod member;
mod merged;
mod message;
mod once;
pub(crate) mod owned;
mod poll;
mod raw;
mod run;
mod shard;
mod wait;

pub use self::cached::{GuildBanAdd, ReactionRemove, ReactionRemoveAll, ReactionRemoveEmoji};
pub use self::context::EventCtx;
pub use self::delete::{
    AutoModerationRuleDelete, ChannelDelete, EntitlementDelete, GuildDelete, GuildMemberRemove,
    GuildRoleDelete, GuildScheduledEventDelete, GuildSoundboardSoundDelete, IntegrationDelete,
    InviteDelete, MessageDelete, MessageDeleteBulk, StageInstanceDelete, SubscriptionDelete,
    ThreadDelete,
};
pub use self::dispatch::STREAM_CAPACITY;
pub(crate) use self::dispatch::{Dispatcher, WaitingDispatch};
pub(crate) use self::handler::Handlers;
use self::handler::{Erased, ErasedSignal, event_in};
pub use self::handler::{EventFn, FromEventCtx};
pub use self::joined::GuildJoined;
pub use self::left::GuildLeft;
pub use self::member::VoiceMove;
pub use self::merged::{MessagesDeleted, ReactionsChanged};
pub use self::message::{MessageCreate, MessageReply};
pub use self::once::ONCE_WINDOW;
pub use self::owned::EventErrorCtx;
pub use self::poll::{PollEnded, PollWinner};
pub use self::raw::{AnyEvent, EventParseError, OversizedEvent, UnknownEvent};
pub(crate) use self::run::Limits;
pub(crate) use self::sealed::{ClientSignal, EventImpl};
pub use self::shard::{
    AllShardsReady, SessionInvalidated, ShardConnected, ShardDisconnected, ShardResumed,
};
use self::wait::end_waits_on_deleted;
pub use self::wait::{
    COLLECT_CAPACITY, Collect, CollectStream, DEFAULT_WAIT, EventStream, MAX_WAITERS, WaitFor,
};
pub(crate) use self::wait::{EventWaiters, collect, wait_for};

/// An event type a handler can take as its first parameter.
///
/// Every event in this module implements it: the typed gateway events
/// ([`MessageCreate`], [`GuildCreate`], ...), the events RDA makes itself
/// ([`Shutdown`], [`Reload`], [`PollEnded`], [`MessagesDeleted`],
/// [`ReactionsChanged`], [`GuildJoined`], [`GuildLeft`], the cache's
/// `ChannelHidden`/`ChannelRevealed`), the state of the bot's shards
/// ([`ShardConnected`], [`ShardResumed`], [`ShardDisconnected`],
/// [`SessionInvalidated`], [`AllShardsReady`]), [`UnknownEvent`],
/// [`EventParseError`], [`OversizedEvent`] and [`AnyEvent`]. Use it as a bound to write code
/// that works with any event, for example a helper that registers the
/// same logging handler for several event types.
///
/// The trait is sealed: how an event is made from a gateway payload and
/// given the client's REST client is internal to RDA, so it cannot be
/// implemented outside this crate.
///
/// # Examples
///
/// ```
/// use rda::event::{Event, MessageCreate, intents_of};
/// use rda::model::gateway::Intents;
///
/// fn needs<E: Event>() -> Intents {
///     intents_of::<E>()
/// }
///
/// assert!(needs::<MessageCreate>().contains(Intents::GUILD_MESSAGES));
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not an event",
    label = "not an event type",
    note = "an event handler takes the event first, such as `message: MessageCreate`, then up to six \
            values such as `EventCtx` or `State<T>`; the events are in `rda::event`"
)]
pub trait Event: Sized + Send + 'static + EventImpl {
    /// The dispatches this event is made from; their intents are added to
    /// the client's.
    const KINDS: &'static [EventKind];

    /// The event for `dispatch`, or `None` if it is a different event.
    fn from_dispatch(dispatch: &DispatchEvent) -> Option<Self>;
}

/// The internal half of [`Event`]: a public trait in a private module, so
/// other crates can neither name nor implement it.
pub(crate) mod sealed {
    use rda_gateway::dispatch::{Envelope, Payload, Shared};
    use rda_http::client::Http;
    use rda_model::gateway::DispatchEvent;

    use super::Event;
    use crate::middleware::{Chain, point};

    /// How an event is made from other payloads than parsed dispatches
    /// and given the client's parts. Every item has a default for an
    /// event made from one parsed dispatch.
    pub trait EventImpl: Sized {
        /// Whether the event is made from a parsed dispatch (the default),
        /// or from another payload: a cache event (`ChannelHidden`) or an
        /// unknown dispatch (`UnknownEvent`). For those, `KINDS` only names
        /// the intents to add.
        const DISPATCH: bool = true;

        /// Whether the event is also made from the bot's own messages when
        /// the client leaves those out: `PollEnded` is, as Discord posts
        /// the result of a poll in the name of who started it.
        const OWN_MESSAGES: bool = false;

        /// Whether the client has to keep its guilds in the store for the
        /// event: `GuildLeft`.
        const STORES_GUILDS: bool = false;

        /// Whether the event can carry the value the cache had before it.
        /// Only then does the client say at start that the cache policy
        /// keeps no such values.
        const HAS_OLD: bool = true;

        /// The event for any payload; the default reads parsed dispatches
        /// with [`Event::from_dispatch`].
        fn from_payload(payload: &Payload) -> Option<Self>
        where
            Self: Event,
        {
            match payload {
                Payload::Event(dispatch) => Self::from_dispatch(dispatch),
                _ => None,
            }
        }

        /// The event of a parsed dispatch, with the payload that `shared`
        /// holds for everybody who takes the dispatch. The default is
        /// [`Event::from_dispatch`], for an event that does not hold the
        /// payload.
        fn from_shared(dispatch: &DispatchEvent, shared: &Shared) -> Option<Self>
        where
            Self: Event,
        {
            let _ = shared;
            Self::from_dispatch(dispatch)
        }

        /// The event in `envelope`, sharing its payload; also for events
        /// that need more of it than the payload.
        fn from_envelope(envelope: &Envelope) -> Option<Self>
        where
            Self: Event,
        {
            match &envelope.payload {
                Payload::Event(dispatch) => Self::from_shared(dispatch, &envelope.shared),
                other => Self::from_payload(other),
            }
        }

        /// The event for a signal of the client itself (`Shutdown`,
        /// `Reload`); the default is `None`.
        fn from_client(signal: ClientSignal) -> Option<Self> {
            let _ = signal;
            None
        }

        /// Gives an update event the cached value it replaced, and a delete
        /// event the cached value it removed. The default ignores it.
        #[cfg(feature = "cache")]
        fn with_old(self, old: &rda_cache::OldValue) -> Self {
            let _ = old;
            self
        }

        /// Gives the event the client's REST client and outgoing
        /// middleware, for helpers such as `MessageCreate::reply`. The
        /// default ignores them.
        fn with_http(self, http: &Http, outgoing: &Chain<point::Outgoing>) -> Self {
            let _ = (http, outgoing);
            self
        }
    }

    /// A signal of the client itself, made into `Shutdown` or `Reload`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum ClientSignal {
        /// The client began to shut down.
        Shutdown,
        /// The client was asked to reload.
        Reload,
    }

    impl ClientSignal {
        /// The name event errors report for it.
        pub(crate) fn name(self) -> &'static str {
            match self {
                Self::Shutdown => "SHUTDOWN",
                Self::Reload => "RELOAD",
            }
        }
    }
}

/// The client began a graceful shutdown: `SIGTERM` or Ctrl-C under
/// [`Client::run`](crate::client::Client::run), the end of the signal
/// given to [`run_until`](crate::client::Client::run_until), or
/// [`Client::shutdown`](crate::client::Client::shutdown).
///
/// Its handlers run once, at the start of the graceful phase, while the
/// REST client still works: flush buffers, save state, say goodbye. They
/// count against the shutdown allowance like every other running handler,
/// so keep them short. A shard that stops for good also shuts the client
/// down, and sends this event too.
///
/// ```ignore
/// .on(async |_: Shutdown, State(db): State<Db>| db.flush().await)
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Shutdown;

impl Event for Shutdown {
    const KINDS: &'static [EventKind] = &[];

    fn from_dispatch(_: &DispatchEvent) -> Option<Self> {
        None
    }
}

impl EventImpl for Shutdown {
    const DISPATCH: bool = false;

    fn from_payload(_: &Payload) -> Option<Self> {
        None
    }

    fn from_client(signal: ClientSignal) -> Option<Self> {
        (signal == ClientSignal::Shutdown).then_some(Self)
    }
}

/// The client was asked to reload its configuration: `SIGHUP` under
/// [`Client::run`](crate::client::Client::run) on Unix, or
/// [`Client::reload`](crate::client::Client::reload) on any platform.
///
/// A client given a [`Config`](crate::config::Config) with
/// [`ClientBuilder::config`](crate::client::ClientBuilder::config) reads it
/// again first, so the handlers see the new one through
/// [`ConfigWatch`](crate::config::ConfigWatch) (`State<ConfigWatch>`) or
/// [`Client::config`](crate::client::Client::config). Otherwise RDA
/// changes nothing; re-read your own configuration in a handler. The
/// token and the shards cannot change while the client runs. Reloads that
/// come while handlers of an earlier one still run are not merged: each
/// runs its handlers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Reload;

impl Event for Reload {
    const KINDS: &'static [EventKind] = &[];

    fn from_dispatch(_: &DispatchEvent) -> Option<Self> {
        None
    }
}

impl EventImpl for Reload {
    const DISPATCH: bool = false;

    fn from_payload(_: &Payload) -> Option<Self> {
        None
    }

    fn from_client(signal: ClientSignal) -> Option<Self> {
        (signal == ClientSignal::Reload).then_some(Self)
    }
}

/// The bot lost sight of a channel, for example after a permission change:
/// Discord now sends it with its details hidden. Delivered **instead of**
/// the [`ChannelUpdate`] that caused it, whose fields would all look
/// changed, when the cache is on. The cache keeps only the channel's
/// reliable fields and drops its threads.
#[cfg(feature = "cache")]
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ChannelHidden {
    /// The channel's guild.
    pub guild_id: rda_model::id::GuildId,
    /// The channel's ID.
    pub id: rda_model::id::ChannelId,
    /// The channel as it was before it was hidden, if the cache had it.
    pub last_known: Option<Arc<rda_model::guild::GuildChannel>>,
}

#[cfg(feature = "cache")]
impl Event for ChannelHidden {
    const KINDS: &'static [EventKind] = &[EventKind::ChannelUpdate];

    fn from_dispatch(_: &DispatchEvent) -> Option<Self> {
        None
    }
}

#[cfg(feature = "cache")]
impl EventImpl for ChannelHidden {
    const DISPATCH: bool = false;

    fn from_payload(payload: &Payload) -> Option<Self> {
        match payload {
            Payload::Cache(rda_cache::CacheEvent::ChannelHidden {
                guild_id,
                id,
                last_known,
                ..
            }) => Some(Self {
                guild_id: *guild_id,
                id: *id,
                last_known: last_known.clone(),
            }),
            _ => None,
        }
    }
}

/// The bot can see a channel again, with its full data. Delivered
/// **instead of** the [`ChannelUpdate`] that caused it when the cache is
/// on. A hidden parent category gets its own `ChannelRevealed`.
#[cfg(feature = "cache")]
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ChannelRevealed {
    /// The channel's full data.
    pub channel: Arc<rda_model::guild::GuildChannel>,
}

#[cfg(feature = "cache")]
impl Event for ChannelRevealed {
    const KINDS: &'static [EventKind] = &[EventKind::ChannelUpdate];

    fn from_dispatch(_: &DispatchEvent) -> Option<Self> {
        None
    }
}

#[cfg(feature = "cache")]
impl EventImpl for ChannelRevealed {
    const DISPATCH: bool = false;

    fn from_payload(payload: &Payload) -> Option<Self> {
        match payload {
            Payload::Cache(rda_cache::CacheEvent::ChannelRevealed { channel, .. }) => Some(Self {
                channel: Arc::clone(channel),
            }),
            _ => None,
        }
    }
}

/// The gateway intents needed to receive `E`.
pub fn intents_of<E: Event>() -> Intents {
    E::KINDS
        .iter()
        .fold(Intents::empty(), |intents, kind| intents | kind.intents())
}

/// The intents that would deliver `E` when `intents` deliver none of the
/// dispatches it is made from; `None` when at least one can arrive, or
/// when `E` needs no intent.
// discord: developers/events/gateway.mdx, "List of Intents": an event
// listed under several intents arrives with any one of them.
pub(crate) fn undelivered<E: Event>(intents: Intents) -> Option<Intents> {
    let delivered =
        |kind: &EventKind| kind.intents().is_empty() || kind.intents().intersects(intents);
    if E::KINDS.is_empty() || E::KINDS.iter().any(delivered) {
        return None;
    }
    Some(intents_of::<E>())
}

/// The name of event type `E` without its module path, as written in code.
pub(crate) fn event_name<E>() -> &'static str {
    let name = std::any::type_name::<E>();
    name.rsplit("::").next().unwrap_or(name)
}

/// `intents` as their names joined with "or" (any one of them is enough).
fn intent_names(intents: Intents) -> String {
    intents
        .iter_names()
        .map(|(name, _)| name)
        .collect::<Vec<_>>()
        .join(" or ")
}

/// Defines event types that deref to their payload.
macro_rules! events {
    ($($(#[$doc:meta])* $name:ident => $variant:ident($payload:ty);)*) => {$(
        $(#[$doc])*
        #[derive(Clone, Debug)]
        pub struct $name(Arc<$payload>);

        impl $name {
            /// Discord's payload.
            pub fn payload(&self) -> &$payload {
                &self.0
            }

            /// Discord's payload, shared.
            pub fn into_payload(self) -> Arc<$payload> {
                self.0
            }
        }

        impl Deref for $name {
            type Target = $payload;

            fn deref(&self) -> &$payload {
                &self.0
            }
        }

        impl Event for $name {
            const KINDS: &'static [EventKind] = &[EventKind::$variant];

            fn from_dispatch(dispatch: &DispatchEvent) -> Option<Self> {
                Self::from_shared(dispatch, &Shared::default())
            }
        }

        impl EventImpl for $name {
            fn from_shared(dispatch: &DispatchEvent, shared: &Shared) -> Option<Self> {
                match dispatch {
                    DispatchEvent::$variant(payload) => Some(Self(shared.data(&**payload))),
                    _ => None,
                }
            }
        }
    )*};
}

/// Defines update events: the new state, and the old one when known.
/// Attributes before `old` (a `cfg` for values of cache types) apply to
/// the field.
macro_rules! updates {
    ($(
        $(#[$doc:meta])* $name:ident => $variant:ident($payload:ty)
        $(, $(#[$old_meta:meta])* old $old_variant:ident($old:ty))?;
    )*) => {$(
        updates!(@one $(#[$doc])* $name => $variant($payload)
            $(, $(#[$old_meta])* old $old_variant($old))?);
    )*};
    (@one $(#[$doc:meta])* $name:ident => $variant:ident($payload:ty),
        $(#[$old_meta:meta])* old $old_variant:ident($old:ty)) => {
        updates!(@define $(#[$doc])*
            ///
            /// `old` is the cached value before the change (with the `cache`
            /// feature). It is `None` when the cache did not have it, the
            /// event was a repeat, or the event came through a stream or a
            /// wait rather than a handler.
            $name => $variant($payload), $(#[$old_meta])* $old);

        #[cfg(feature = "cache")]
        impl $name {
            fn take_old(mut self, old: &rda_cache::OldValue) -> Self {
                if let rda_cache::OldValue::$old_variant(old) = old {
                    self.old = Some(Arc::clone(old));
                }
                self
            }
        }
    };
    (@one $(#[$doc:meta])* $name:ident => $variant:ident($payload:ty)) => {
        updates!(@define $(#[$doc])*
            ///
            /// `old` is always `None`: the cache does not keep this kind of
            /// value.
            $name => $variant($payload), $payload);

        #[cfg(feature = "cache")]
        impl $name {
            fn take_old(self, _: &rda_cache::OldValue) -> Self {
                self
            }
        }
    };
    (@define $(#[$doc:meta])* $name:ident => $variant:ident($payload:ty),
        $(#[$old_meta:meta])* $old:ty) => {
        $(#[$doc])*
        #[derive(Clone, Debug)]
        #[non_exhaustive]
        pub struct $name {
            $(#[$old_meta])*
            /// The state before the change, if known.
            pub old: Option<Arc<$old>>,
            /// The state after the change.
            pub new: Arc<$payload>,
        }

        impl Deref for $name {
            type Target = $payload;

            /// The new state.
            fn deref(&self) -> &$payload {
                &self.new
            }
        }

        impl Event for $name {
            const KINDS: &'static [EventKind] = &[EventKind::$variant];

            fn from_dispatch(dispatch: &DispatchEvent) -> Option<Self> {
                Self::from_shared(dispatch, &Shared::default())
            }
        }

        impl EventImpl for $name {
            fn from_shared(dispatch: &DispatchEvent, shared: &Shared) -> Option<Self> {
                match dispatch {
                    DispatchEvent::$variant(payload) => Some(Self {
                        $(#[$old_meta])*
                        old: None,
                        new: shared.data(&**payload),
                    }),
                    _ => None,
                }
            }

            #[cfg(feature = "cache")]
            fn with_old(self, old: &rda_cache::OldValue) -> Self {
                self.take_old(old)
            }
        }
    };
}

// discord: developers/events/gateway-events.mdx, "Receive Events".
events! {
    /// The shard connected and identified (`READY`).
    Ready => Ready(rda_model::gateway::Ready);
    /// A reaction was added to a message (`MESSAGE_REACTION_ADD`).
    ///
    /// The bot's own reactions arrive too: a handler that answers a
    /// reaction with one of its own has to compare the user first.
    ReactionAdd => MessageReactionAdd(rda_model::gateway::MessageReactionAdd);
    /// A guild became available, or the bot joined one (`GUILD_CREATE`).
    ///
    /// It comes for **every** guild each time the bot starts a session, and
    /// again after an outage. For the bot being added to a guild, use
    /// [`GuildJoined`].
    GuildCreate => GuildCreate(rda_model::gateway::GuildCreate);
    /// A user joined a guild (`GUILD_MEMBER_ADD`; privileged intent
    /// `GUILD_MEMBERS`).
    ///
    /// Discord may also send it for someone who is a member already. A
    /// handler that greets or counts new members can tell by `joined_at`,
    /// which is then in the past.
    // discord: developers/events/gateway-events.mdx, "Guild Member Add":
    // "may also be sent for users who are already members of the guild".
    GuildMemberAdd => GuildMemberAdd(rda_model::gateway::GuildMemberAdd);
    /// A channel was created (`CHANNEL_CREATE`).
    ChannelCreate => ChannelCreate(rda_model::channel::Channel);
    /// A thread was created, or the bot was added to one (`THREAD_CREATE`).
    ThreadCreate => ThreadCreate(rda_model::gateway::ThreadCreate);
    /// A user started typing (`TYPING_START`).
    TypingStart => TypingStart(rda_model::gateway::TypingStart);
    /// The permissions of an application command changed
    /// (`APPLICATION_COMMAND_PERMISSIONS_UPDATE`).
    ApplicationCommandPermissionsUpdate => ApplicationCommandPermissionsUpdate(rda_model::interaction::CommandPermissions);
    /// An auto moderation rule took an action (`AUTO_MODERATION_ACTION_EXECUTION`):
    /// on a message, which may never have been posted, or on a member's
    /// profile. One event comes for each action of the rule.
    ///
    /// Discord sends it only while the bot has Manage Server.
    // discord: developers/events/gateway-events.mdx, "Auto Moderation".
    AutoModerationActionExecution => AutoModerationActionExecution(rda_model::gateway::AutoModerationActionExecution);
    /// An auto moderation rule was created (`AUTO_MODERATION_RULE_CREATE`).
    /// Discord sends it only while the bot has Manage Server.
    AutoModerationRuleCreate => AutoModerationRuleCreate(rda_model::automod::AutoModerationRule);
    /// The answer to a request for the status and start time of a guild's voice channels
    /// (`CHANNEL_INFO`).
    ChannelInfo => ChannelInfo(rda_model::gateway::ChannelInfo);
    /// A message was pinned or unpinned (`CHANNEL_PINS_UPDATE`). It does not
    /// come when a pinned message is deleted.
    ChannelPinsUpdate => ChannelPinsUpdate(rda_model::gateway::ChannelPinsUpdate);
    /// A user or guild got an entitlement (subscribed or bought something) (`ENTITLEMENT_CREATE`).
    EntitlementCreate => EntitlementCreate(rda_model::monetization::Entitlement);
    /// An audit log entry was created (`GUILD_AUDIT_LOG_ENTRY_CREATE`).
    /// Discord sends it only while the bot has View Audit Log.
    GuildAuditLogEntryCreate => GuildAuditLogEntryCreate(rda_model::gateway::GuildAuditLogEntryCreate);
    /// A user was unbanned from a guild (`GUILD_BAN_REMOVE`). Discord sends
    /// it only while the bot has Ban Members or View Audit Log.
    GuildBanRemove => GuildBanRemove(rda_model::gateway::GuildBanEvent);
    /// A guild's integrations changed (`GUILD_INTEGRATIONS_UPDATE`).
    GuildIntegrationsUpdate => GuildIntegrationsUpdate(rda_model::gateway::GuildIntegrationsUpdate);
    /// A part of the answer to a request for guild members (`GUILD_MEMBERS_CHUNK`).
    GuildMembersChunk => GuildMembersChunk(rda_model::gateway::GuildMembersChunk);
    /// A role was created (`GUILD_ROLE_CREATE`).
    GuildRoleCreate => GuildRoleCreate(rda_model::gateway::GuildRoleEvent);
    /// A scheduled event was created (`GUILD_SCHEDULED_EVENT_CREATE`).
    GuildScheduledEventCreate => GuildScheduledEventCreate(rda_model::scheduled_event::AnyScheduledEvent);
    /// A user subscribed to a scheduled event (`GUILD_SCHEDULED_EVENT_USER_ADD`).
    GuildScheduledEventUserAdd => GuildScheduledEventUserAdd(rda_model::gateway::GuildScheduledEventUser);
    /// A user unsubscribed from a scheduled event (`GUILD_SCHEDULED_EVENT_USER_REMOVE`).
    GuildScheduledEventUserRemove => GuildScheduledEventUserRemove(rda_model::gateway::GuildScheduledEventUser);
    /// Several soundboard sounds of a guild changed at once (`GUILD_SOUNDBOARD_SOUNDS_UPDATE`).
    GuildSoundboardSoundsUpdate => GuildSoundboardSoundsUpdate(rda_model::gateway::GuildSoundboardSounds);
    /// A soundboard sound was created (`GUILD_SOUNDBOARD_SOUND_CREATE`).
    GuildSoundboardSoundCreate => GuildSoundboardSoundCreate(rda_model::guild::SoundboardSound);
    /// An integration was added to a guild (`INTEGRATION_CREATE`).
    IntegrationCreate => IntegrationCreate(rda_model::gateway::GatewayIntegration);
    /// An invite was created (`INVITE_CREATE`). Discord sends it only while
    /// the bot has Manage Channels in the invite's channel.
    InviteCreate => InviteCreate(rda_model::gateway::InviteCreate);
    /// A user voted on a poll (`MESSAGE_POLL_VOTE_ADD`).
    MessagePollVoteAdd => MessagePollVoteAdd(rda_model::gateway::MessagePollVote);
    /// A user removed a poll vote (`MESSAGE_POLL_VOTE_REMOVE`).
    MessagePollVoteRemove => MessagePollVoteRemove(rda_model::gateway::MessagePollVote);
    /// A gateway request of the bot was rate limited (`RATE_LIMITED`).
    RateLimited => RateLimited(rda_model::gateway::RateLimited);
    /// The answer to a request for a guild's soundboard sounds (`SOUNDBOARD_SOUNDS`).
    SoundboardSounds => SoundboardSounds(rda_model::gateway::GuildSoundboardSounds);
    /// A stage instance was created (a stage went live) (`STAGE_INSTANCE_CREATE`).
    StageInstanceCreate => StageInstanceCreate(rda_model::channel::StageInstance);
    /// A user subscribed to an SKU (`SUBSCRIPTION_CREATE`).
    ///
    /// The subscription may not be active yet. Give what was bought by
    /// entitlements ([`EntitlementCreate`]), not by subscriptions.
    SubscriptionCreate => SubscriptionCreate(rda_model::monetization::Subscription);
    /// The active threads of channels the bot gained access to (`THREAD_LIST_SYNC`).
    ThreadListSync => ThreadListSync(rda_model::gateway::ThreadListSync);
    /// Users were added to or removed from a thread (`THREAD_MEMBERS_UPDATE`).
    ///
    /// Without the privileged `GUILD_MEMBERS` intent, Discord sends it only
    /// when the bot itself was added or removed. A handler for this event
    /// asks for that intent, so turn it on in the Developer Portal or the
    /// client does not start.
    ThreadMembersUpdate => ThreadMembersUpdate(rda_model::gateway::ThreadMembersUpdate);
    /// The bot's own thread member object changed (`THREAD_MEMBER_UPDATE`).
    ThreadMemberUpdate => ThreadMemberUpdate(rda_model::gateway::ThreadMemberUpdate);
    /// A user sent an effect (emoji reaction or soundboard sound) in a voice channel
    /// (`VOICE_CHANNEL_EFFECT_SEND`). It comes only for the channel the bot
    /// is connected to.
    VoiceChannelEffectSend => VoiceChannelEffectSend(rda_model::gateway::VoiceChannelEffectSend);
    /// The time a voice channel's call started changed (`VOICE_CHANNEL_START_TIME_UPDATE`).
    VoiceChannelStartTimeUpdate => VoiceChannelStartTimeUpdate(rda_model::gateway::VoiceChannelStartTimeUpdate);
    /// A voice channel's status changed (`VOICE_CHANNEL_STATUS_UPDATE`).
    VoiceChannelStatusUpdate => VoiceChannelStatusUpdate(rda_model::gateway::VoiceChannelStatusUpdate);
    /// The voice server of a guild was assigned or changed; needed to connect to voice
    /// (`VOICE_SERVER_UPDATE`).
    VoiceServerUpdate => VoiceServerUpdate(rda_model::gateway::VoiceServerUpdate);
    /// A channel's webhooks changed (`WEBHOOKS_UPDATE`).
    WebhooksUpdate => WebhooksUpdate(rda_model::gateway::WebhooksUpdate);
}

updates! {
    /// A message was edited (`MESSAGE_UPDATE`). `old` is the message as
    /// the message cache ([`CachePolicy::messages`], off by default) had
    /// it before the edit, so the old content can be compared with the
    /// new; it is only there with the `cache` feature. `tts` is always
    /// `false` in an update.
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::messages`]: crate::cache::CachePolicy::messages")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::messages`]: crate#feature-flags")]
    MessageUpdate => MessageUpdate(rda_model::gateway::MessageCreate),
        #[cfg(feature = "cache")] old Message(rda_cache::CachedMessage);
    /// A guild was changed (`GUILD_UPDATE`).
    GuildUpdate => GuildUpdate(rda_model::guild::Guild), old Guild(rda_model::guild::Guild);
    /// A guild member changed (`GUILD_MEMBER_UPDATE`; privileged intent
    /// `GUILD_MEMBERS`): roles, nickname, timeout, avatar and so on. `old`
    /// is the member as the cache had it before the change, only with the
    /// `cache` feature and when [`CachePolicy::members`] keeps the member
    /// (by default only the bot's own membership is kept). Compare the two
    /// with [`added_roles`], [`removed_roles`], [`nick_changed`],
    /// [`user_changed`], [`timeout_started`] and [`timeout_ended`] (all
    /// need the `cache` feature).
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::members`]: crate::cache::CachePolicy::members")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::members`]: crate#feature-flags")]
    #[cfg_attr(feature = "cache", doc = "[`added_roles`]: Self::added_roles")]
    #[cfg_attr(not(feature = "cache"), doc = "[`added_roles`]: crate#feature-flags")]
    #[cfg_attr(feature = "cache", doc = "[`removed_roles`]: Self::removed_roles")]
    #[cfg_attr(not(feature = "cache"), doc = "[`removed_roles`]: crate#feature-flags")]
    #[cfg_attr(feature = "cache", doc = "[`nick_changed`]: Self::nick_changed")]
    #[cfg_attr(not(feature = "cache"), doc = "[`nick_changed`]: crate#feature-flags")]
    #[cfg_attr(feature = "cache", doc = "[`user_changed`]: Self::user_changed")]
    #[cfg_attr(not(feature = "cache"), doc = "[`user_changed`]: crate#feature-flags")]
    #[cfg_attr(feature = "cache", doc = "[`timeout_started`]: Self::timeout_started")]
    #[cfg_attr(not(feature = "cache"), doc = "[`timeout_started`]: crate#feature-flags")]
    #[cfg_attr(feature = "cache", doc = "[`timeout_ended`]: Self::timeout_ended")]
    #[cfg_attr(not(feature = "cache"), doc = "[`timeout_ended`]: crate#feature-flags")]
    GuildMemberUpdate => GuildMemberUpdate(rda_model::gateway::GuildMemberUpdate),
        #[cfg(feature = "cache")] old Member(rda_cache::CachedMember);
    /// A role was changed (`GUILD_ROLE_UPDATE`). `old` is the role as the
    /// cache had it; the cache keeps every role of the guilds it has.
    GuildRoleUpdate => GuildRoleUpdate(rda_model::gateway::GuildRoleEvent),
        old Role(rda_model::guild::GuildRole);
    /// A user's voice state changed (`VOICE_STATE_UPDATE`): they joined,
    /// left or moved between voice channels, or muted, deafened or started
    /// streaming. `old` is the voice state the cache had, only with the
    /// `cache` feature and [`CachePolicy::voice_states`] on (the bot's own
    /// voice state is always kept). Tell the channel changes apart with
    /// [`joined`](Self::joined), [`left`](Self::left) and
    /// [`moved`](Self::moved).
    ///
    #[cfg_attr(feature = "cache", doc = "[`CachePolicy::voice_states`]: crate::cache::CachePolicy::voice_states")]
    #[cfg_attr(not(feature = "cache"), doc = "[`CachePolicy::voice_states`]: crate#feature-flags")]
    VoiceStateUpdate => VoiceStateUpdate(rda_model::voice::VoiceState),
        old VoiceState(rda_model::voice::VoiceState);
    /// A channel was changed (`CHANNEL_UPDATE`). `old` is the guild channel
    /// as the cache had it; DM channels have none. A new message, which
    /// changes `last_message_id`, sends no update.
    ChannelUpdate => ChannelUpdate(rda_model::channel::Channel),
        old Channel(rda_model::guild::GuildChannel);
    /// An auto moderation rule was changed (`AUTO_MODERATION_RULE_UPDATE`).
    /// Discord sends it only while the bot has Manage Server.
    ///
    /// `old` needs the `cache` feature and
    /// `CachePolicy::automod_rules` (off by default).
    AutoModerationRuleUpdate => AutoModerationRuleUpdate(rda_model::automod::AutoModerationRule),
        old AutoModerationRule(rda_model::automod::AutoModerationRule);
    /// An entitlement was changed (`ENTITLEMENT_UPDATE`). For a subscription,
    /// that happens when it ends, not when it renews.
    ///
    /// `old` needs the `cache` feature and
    /// `CachePolicy::entitlements` (on by default).
    EntitlementUpdate => EntitlementUpdate(rda_model::monetization::Entitlement),
        old Entitlement(rda_model::monetization::Entitlement);
    /// A scheduled event was changed (`GUILD_SCHEDULED_EVENT_UPDATE`).
    GuildScheduledEventUpdate => GuildScheduledEventUpdate(rda_model::scheduled_event::AnyScheduledEvent),
        old ScheduledEvent(rda_model::scheduled_event::AnyScheduledEvent);
    /// A soundboard sound was changed (`GUILD_SOUNDBOARD_SOUND_UPDATE`).
    ///
    /// `old` needs the `cache` feature and
    /// `CachePolicy::soundboard_sounds` (off by default).
    GuildSoundboardSoundUpdate => GuildSoundboardSoundUpdate(rda_model::guild::SoundboardSound),
        old SoundboardSound(rda_model::guild::SoundboardSound);
    /// An integration was changed (`INTEGRATION_UPDATE`).
    ///
    /// `old` needs the `cache` feature and
    /// `CachePolicy::integrations` (off by default).
    IntegrationUpdate => IntegrationUpdate(rda_model::gateway::GatewayIntegration),
        old Integration(rda_model::gateway::GatewayIntegration);
    /// A user's status or activities changed (`PRESENCE_UPDATE`).
    ///
    /// It needs the privileged `GUILD_PRESENCES` intent, which a handler for
    /// this event asks for: turn it on in the Developer Portal. In a large
    /// server these are by far the most frequent events.
    ///
    /// `old` needs the `cache` feature and
    /// `CachePolicy::presences` (off by default).
    PresenceUpdate => PresenceUpdate(rda_model::gateway::Presence),
        old Presence(rda_model::gateway::Presence);
    /// A stage instance was changed (`STAGE_INSTANCE_UPDATE`).
    StageInstanceUpdate => StageInstanceUpdate(rda_model::channel::StageInstance),
        old StageInstance(rda_model::channel::StageInstance);
    /// A subscription was changed (`SUBSCRIPTION_UPDATE`).
    ///
    /// `old` needs the `cache` feature and
    /// `CachePolicy::subscriptions` (on by default).
    SubscriptionUpdate => SubscriptionUpdate(rda_model::monetization::Subscription),
        old Subscription(rda_model::monetization::Subscription);
    /// A thread was changed (`THREAD_UPDATE`). A new message, which changes
    /// `last_message_id`, sends no update.
    ThreadUpdate => ThreadUpdate(rda_model::channel::Thread), old Thread(rda_model::channel::Thread);
    /// The bot user changed (`USER_UPDATE`).
    UserUpdate => UserUpdate(rda_model::user::User);
    /// A guild's custom emojis changed (`GUILD_EMOJIS_UPDATE`; intent
    /// `GUILD_EXPRESSIONS`): one was added, removed or edited. `new` has
    /// the guild's whole emoji list after the change, not only the changed
    /// emojis; `old` is the list the cache had, sorted by ID. Find what
    /// changed with [`added`](Self::added), [`removed`](Self::removed) and
    /// [`changed`](Self::changed).
    ///
    /// The cache keeps emojis unless its policy turns them off, so `old` is
    /// there whenever the cache has the guild's data; it is `None` while
    /// the guild is still loading or unavailable.
    // discord: developers/events/gateway-events.mdx, "Guild Emojis
    // Update" (`emojis` is the guild's emoji array, which replaces the
    // cached one).
    GuildEmojisUpdate => GuildEmojisUpdate(rda_model::gateway::GuildEmojisUpdate),
        old Emojis(Vec<Arc<rda_model::guild::Emoji>>);
    /// A guild's stickers changed (`GUILD_STICKERS_UPDATE`; intent
    /// `GUILD_EXPRESSIONS`): one was added, removed or edited. Like
    /// [`GuildEmojisUpdate`], `new` has the whole sticker list and `old`
    /// the list the cache had, sorted by ID; compare them with
    /// [`added`](Self::added), [`removed`](Self::removed) and
    /// [`changed`](Self::changed).
    // discord: developers/events/gateway-events.mdx, "Guild Stickers
    // Update" (`stickers` is the guild's sticker array).
    GuildStickersUpdate => GuildStickersUpdate(rda_model::gateway::GuildStickersUpdate),
        old Stickers(Vec<Arc<rda_model::guild::GuildSticker>>);
}

#[cfg(test)]
mod tests;
