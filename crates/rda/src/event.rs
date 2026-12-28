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

pub mod audit;
mod cached;
mod delete;
mod expressions;
pub(crate) mod gated;
mod joined;
mod left;
mod once;
pub(crate) mod owned;
mod poll;
mod run;
mod shard;

pub use self::cached::{GuildBanAdd, ReactionRemove, ReactionRemoveAll, ReactionRemoveEmoji};
pub use self::delete::{
    AutoModerationRuleDelete, ChannelDelete, EntitlementDelete, GuildDelete, GuildMemberRemove,
    GuildRoleDelete, GuildScheduledEventDelete, GuildSoundboardSoundDelete, IntegrationDelete,
    InviteDelete, MessageDelete, MessageDeleteBulk, StageInstanceDelete, SubscriptionDelete,
    ThreadDelete,
};
pub use self::joined::GuildJoined;
pub use self::left::GuildLeft;
pub use self::once::ONCE_WINDOW;
pub use self::owned::EventErrorCtx;
use self::owned::{Registered, Source, Surroundings, Work};
pub use self::poll::{PollEnded, PollWinner};
pub(crate) use self::run::Limits;
pub use self::shard::{
    AllShardsReady, SessionInvalidated, ShardConnected, ShardDisconnected, ShardResumed,
};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_gateway::dispatch::{Envelope, Lifecycle, Payload, Shared};
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_model::gateway::{DedupKey, DispatchEvent, EventKind, Intents};
use rda_model::id::UserId;
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use tracing::Instrument as _;

use crate::context::FromContext;
use crate::departures::{Note, Told};
use crate::error::{Error, Result};
use crate::executor::EventHandler;
use crate::interaction::ctx::{State, States};
use crate::interaction::needs::{Needs, StateNeeds};
use crate::middleware::{Chain, point};
use crate::setup::Owner;

pub(crate) use self::sealed::{ClientSignal, EventImpl};

/// An event type a handler can take as its first parameter.
///
/// Every event in this module implements it: the typed gateway events
/// ([`MessageCreate`], [`GuildCreate`], ...), the events RDA makes itself
/// ([`Shutdown`], [`Reload`], [`PollEnded`], [`GuildJoined`], [`GuildLeft`], the cache's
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

/// A dispatch RDA does not know, such as an event Discord added after this
/// version: its name and raw JSON. Register a handler for it to see what a
/// newer API sends; parsed events never come here.
#[derive(Clone, Debug)]
pub struct UnknownEvent {
    name: Arc<str>,
    data: Arc<str>,
}

impl UnknownEvent {
    /// The event's name (`t`), such as `NEW_THING_CREATE`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The event's data (`d`) as raw JSON.
    pub fn data(&self) -> &str {
        &self.data
    }
}

impl Event for UnknownEvent {
    const KINDS: &'static [EventKind] = &[];

    fn from_dispatch(_: &DispatchEvent) -> Option<Self> {
        None
    }
}

impl EventImpl for UnknownEvent {
    const DISPATCH: bool = false;

    fn from_payload(payload: &Payload) -> Option<Self> {
        match payload {
            Payload::Unknown(raw) => Some(Self {
                name: raw.t.as_str().into(),
                // Gateway frames are text, so this is valid UTF-8.
                data: String::from_utf8_lossy(&raw.d).into(),
            }),
            _ => None,
        }
    }
}

/// A dispatch RDA knows but could not parse: Discord sent a shape this
/// version does not expect (a field changed type, or a field RDA requires
/// is missing). Register a handler for it to notice schema drift, log it,
/// or read the raw payload yourself:
///
/// ```ignore
/// .on(async |failed: EventParseError| {
///     eprintln!("could not parse {}: {}", failed.name(), failed.error());
///     Ok(())
/// })
/// ```
///
/// The event that failed reaches no other handler, cache or stream, but it
/// still counts as processed: the shard keeps its connection and its place
/// in the session, so a bad event never stalls or kills a shard. Updating
/// RDA usually fixes the cause. [`Client::parse_failures`] counts these
/// events whether or not anyone handles them.
///
/// [`Client::parse_failures`]: crate::client::Client::parse_failures
#[derive(Clone, Debug)]
pub struct EventParseError {
    kind: EventKind,
    seq: Option<u64>,
    guild: Option<rda_model::id::GuildId>,
    raw: Arc<str>,
    error: Arc<str>,
}

impl EventParseError {
    /// The event that failed to parse.
    pub fn kind(&self) -> EventKind {
        self.kind
    }

    /// The event's name (`t`), such as `GUILD_CREATE`.
    pub fn name(&self) -> &'static str {
        self.kind.name()
    }

    /// The event's sequence number in its shard's session (`s`), read from
    /// the raw frame: together with the shard it names the exact event, for
    /// logs and bug reports. `None` when the frame has no sequence number.
    pub fn seq(&self) -> Option<u64> {
        self.seq
    }

    /// The guild the event belongs to, if its payload names one: read from
    /// the raw frame's `guild_id` (`id` for `GUILD_CREATE`, `GUILD_UPDATE`
    /// and `GUILD_DELETE`) even though the event as a whole did not parse.
    ///
    /// With the cache (feature `cache`), this guild is marked `Suspect`
    /// before the event is dispatched, and the client fetches it again over
    /// REST unless `ClientBuilder::cache_refresh(false)` turned that off.
    /// `None` for events without a guild, and when the ID itself is
    /// unreadable.
    pub fn guild_id(&self) -> Option<rda_model::id::GuildId> {
        self.guild
    }

    /// The whole gateway frame as Discord sent it (`op`, `t`, `s` and
    /// `d`), as raw JSON.
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// What did not match, as a message for logs.
    pub fn error(&self) -> &str {
        &self.error
    }
}

impl Event for EventParseError {
    const KINDS: &'static [EventKind] = &[];

    fn from_dispatch(_: &DispatchEvent) -> Option<Self> {
        None
    }
}

impl EventImpl for EventParseError {
    const DISPATCH: bool = false;

    fn from_payload(payload: &Payload) -> Option<Self> {
        match payload {
            Payload::ParseError(failed) => Some(Self {
                kind: failed.kind,
                seq: failed.seq,
                guild: failed.guild_id(),
                // Gateway frames are text, so this is valid UTF-8.
                raw: String::from_utf8_lossy(&failed.raw).into(),
                error: failed.error.to_string().into(),
            }),
            _ => None,
        }
    }
}

/// A gateway message was larger than the shard's message limit, so the
/// shard dropped it: its event is lost. Register a handler to notice it,
/// for example to alert or to repair state of your own:
///
/// ```ignore
/// .on(async |dropped: OversizedEvent| {
///     eprintln!("lost a {} of {} bytes", dropped.name().unwrap_or("message"), dropped.bytes());
///     Ok(())
/// })
/// ```
///
/// The dropped event reaches no other handler, cache or stream, and its
/// sequence number counts as processed: the shard keeps its connection
/// and its session. Only a message too large even for the WebSocket layer
/// (an uncompressed message over twice the limit) is refused unread; that
/// ends the connection, and the shard starts a new session. The
/// `gateway_oversized_total{event}` metric counts these messages whether
/// or not anyone handles them.
///
/// With the cache (feature `cache`), the guild of a dropped
/// `GUILD_CREATE` is marked for a REST refetch before this event is
/// dispatched, and the client fetches it again unless
/// `ClientBuilder::cache_refresh(false)` turned that off; its voice
/// states, presences and member list stay empty until the guild's next
/// `GUILD_CREATE` or member chunks fill them.
///
/// The event comes from the shards a client runs itself. A worker that
/// receives its events from a gateway proxy does not see it: the proxy
/// drops the message, counts it and refetches the guild.
#[derive(Clone, Copy, Debug)]
pub struct OversizedEvent {
    kind: Option<EventKind>,
    guild: Option<rda_model::id::GuildId>,
    bytes: usize,
}

impl OversizedEvent {
    /// The event of the dropped message, if it was read and RDA knows it.
    ///
    /// An uncompressed message is received whole before it is dropped,
    /// and a compressed one passes a small scanner while it is
    /// decompressed, so the event is known in most cases. It is `None`
    /// for a message too large even for the WebSocket layer, which is
    /// never read, and for an event this version of RDA does not know.
    pub fn kind(&self) -> Option<EventKind> {
        self.kind
    }

    /// The name (`t`) of the dropped event, such as `GUILD_CREATE`; `None`
    /// when [`kind`](Self::kind) is.
    pub fn name(&self) -> Option<&'static str> {
        self.kind.map(EventKind::name)
    }

    /// The guild of a dropped `GUILD_CREATE` (its `id`), when it was read.
    /// `None` for every other event, and when the message was never read.
    pub fn guild_id(&self) -> Option<rda_model::id::GuildId> {
        self.guild
    }

    /// The message's size in bytes after decompression. The shard keeps
    /// decompressing a compressed message past the limit (the stream
    /// would break otherwise) and only counts its bytes, so this is the
    /// whole size, not the limit.
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

impl Event for OversizedEvent {
    const KINDS: &'static [EventKind] = &[];

    fn from_dispatch(_: &DispatchEvent) -> Option<Self> {
        None
    }
}

impl EventImpl for OversizedEvent {
    const DISPATCH: bool = false;

    fn from_payload(payload: &Payload) -> Option<Self> {
        match payload {
            Payload::Lifecycle(Lifecycle::Oversized(dropped)) => Some(Self {
                kind: dropped.event,
                guild: dropped.guild_id,
                bytes: dropped.bytes,
            }),
            _ => None,
        }
    }
}

/// A message was sent (`MESSAGE_CREATE`). Derefs to Discord's payload.
///
/// Without the privileged `MESSAGE_CONTENT` intent, `content`, `embeds`,
/// `attachments` and `components` are empty except in DMs, in messages that
/// mention the bot and in the bot's own messages.
///
/// Answer it with [`reply`](Self::reply):
///
/// ```ignore
/// if message.content == "!ping" {
///     message.reply("Pong!").await?;
/// }
/// ```
///
/// React to it, delete it, pin it and so on with
/// [`MessageExt`](crate::ext::MessageExt), as on any other message: take
/// an [`EventCtx`] next to the event and pass it, so the client's
/// permission preflight and outgoing middleware apply:
///
/// ```ignore
/// .on(async |message: MessageCreate, ctx: EventCtx| {
///     message.react(&ctx, "👋").await?;
///     Ok(())
/// })
/// ```
#[derive(Clone, Debug)]
pub struct MessageCreate {
    payload: Arc<rda_model::gateway::MessageCreate>,
    /// Weak, so a kept event does not hold the stopped client up.
    http: Option<rda_http::client::WeakHttp>,
    /// The client's outgoing middleware, for [`reply`](Self::reply);
    /// `None` when there are none.
    outgoing: Option<Chain<point::Outgoing>>,
}

impl MessageCreate {
    /// Discord's payload.
    pub fn payload(&self) -> &rda_model::gateway::MessageCreate {
        &self.payload
    }

    /// Discord's payload, shared.
    pub fn into_payload(self) -> Arc<rda_model::gateway::MessageCreate> {
        self.payload
    }

    /// Replies to the message in its channel. The reply does not ping the
    /// message's author unless you add [`ping_reply`](MessageReply::ping_reply),
    /// and pings nobody else unless the [`Reply`] says so. Chain more
    /// options on the returned [`MessageReply`], as on a command's
    /// [`ReplyBuilder`](crate::interaction::ReplyBuilder), and await it for
    /// the sent message:
    ///
    /// ```ignore
    /// message.reply("Here is the file.").file(upload).ping_reply().await?;
    /// ```
    ///
    /// The answer is a plain channel message, so it has no
    /// [`ReplyHandle`](crate::interaction::ReplyHandle): edit or delete the
    /// returned [`Message`](rda_model::message::Message) with
    /// [`MessageExt`](crate::ext::MessageExt) (`sent.edit(&ctx, ..)`).
    ///
    /// The reply passes the client's
    /// [outgoing middleware](crate::middleware::point::Outgoing) first, as
    /// [`OutgoingKind::ChannelMessage`](crate::middleware::OutgoingKind::ChannelMessage).
    pub fn reply(&self, reply: impl Into<Reply>) -> MessageReply {
        MessageReply {
            http: self.http.clone(),
            outgoing: self.outgoing.clone(),
            channel_id: self.payload.channel_id,
            message_id: self.payload.id,
            reply: reply.into(),
            ping_reply: false,
        }
    }
}

impl Deref for MessageCreate {
    type Target = rda_model::gateway::MessageCreate;

    fn deref(&self) -> &Self::Target {
        &self.payload
    }
}

impl Event for MessageCreate {
    const KINDS: &'static [EventKind] = &[EventKind::MessageCreate];

    fn from_dispatch(dispatch: &DispatchEvent) -> Option<Self> {
        Self::from_shared(dispatch, &Shared::default())
    }
}

impl EventImpl for MessageCreate {
    fn from_shared(dispatch: &DispatchEvent, shared: &Shared) -> Option<Self> {
        match dispatch {
            DispatchEvent::MessageCreate(payload) => Some(Self {
                payload: shared.data(&**payload),
                http: None,
                outgoing: None,
            }),
            _ => None,
        }
    }

    fn with_http(mut self, http: &Http, outgoing: &Chain<point::Outgoing>) -> Self {
        self.http = Some(http.downgrade());
        self.outgoing = (!outgoing.is_empty()).then(|| outgoing.clone());
        self
    }
}

/// The error for a message helper on an event no running client delivered.
fn no_client() -> Error {
    Error::internal(
        "this message did not come from a running client (or the client has stopped), \
         so its helpers cannot reach Discord; use `Http` directly instead",
    )
}

/// A reply to a message, from [`MessageCreate::reply`]. Await it to send.
#[derive(Debug)]
#[must_use = "a reply is sent only when it is awaited"]
pub struct MessageReply {
    http: Option<rda_http::client::WeakHttp>,
    outgoing: Option<Chain<point::Outgoing>>,
    channel_id: rda_model::id::ChannelId,
    message_id: rda_model::id::MessageId,
    reply: Reply,
    ping_reply: bool,
}

impl MessageReply {
    /// Lets the reply ping the author of the message it answers.
    pub fn ping_reply(self) -> Self {
        self.ping_reply_if(true)
    }

    /// Lets the reply ping the author of the message it answers if
    /// `condition` is true and leaves them unpinged if it is false,
    /// undoing an earlier [`ping_reply`](Self::ping_reply). Use it when a
    /// user setting decides whether replies ping.
    pub fn ping_reply_if(mut self, condition: bool) -> Self {
        self.ping_reply = condition;
        self
    }

    /// Changes the reply with `change`, for options this builder has no
    /// method for.
    pub fn with(mut self, change: impl FnOnce(Reply) -> Reply) -> Self {
        self.reply = change(self.reply);
        self
    }

    /// The reply as built so far.
    pub fn reply(&self) -> &Reply {
        &self.reply
    }

    /// Sets the text of the message; see [`Reply::content`].
    pub fn content(self, content: impl Into<rda_model::str::Str>) -> Self {
        self.with(|reply| reply.content(content))
    }

    /// Adds an embed, an [`Embed`](rda_http::builders::Embed) or a
    /// [`RichEmbed`](rda_http::api::RichEmbed); see [`Reply::embed`].
    pub fn embed(self, embed: impl Into<rda_http::api::RichEmbed>) -> Self {
        self.with(|reply| reply.embed(embed))
    }

    /// Adds every embed of `embeds`, in order; see [`Reply::embed`].
    pub fn embeds<E: Into<rda_http::api::RichEmbed>>(
        self,
        embeds: impl IntoIterator<Item = E>,
    ) -> Self {
        self.with(|reply| reply.embeds(embeds))
    }

    /// Adds a top-level component; see [`Reply::component`].
    pub fn component(self, component: impl Into<rda_http::builders::component::Component>) -> Self {
        self.with(|reply| reply.component(component))
    }

    /// Adds a button, next to the one before it; see [`Reply::button`].
    pub fn button(self, button: rda_http::builders::component::Button) -> Self {
        self.with(|reply| reply.button(button))
    }

    /// Adds buttons in a row of their own; see [`Reply::buttons`].
    pub fn buttons(
        self,
        buttons: impl IntoIterator<Item = rda_http::builders::component::Button>,
    ) -> Self {
        self.with(|reply| reply.buttons(buttons))
    }

    /// Adds a select menu; see [`Reply::select`].
    pub fn select(self, select: rda_http::builders::component::Select) -> Self {
        self.with(|reply| reply.select(select))
    }

    /// Adds every component of `components`, in order; see
    /// [`Reply::component`].
    pub fn components<C: Into<rda_http::builders::component::Component>>(
        self,
        components: impl IntoIterator<Item = C>,
    ) -> Self {
        self.with(|reply| components.into_iter().fold(reply, Reply::component))
    }

    /// Attaches a file; see [`Reply::file`].
    pub fn file(self, file: rda_http::builders::upload::Upload) -> Self {
        self.with(|reply| reply.file(file))
    }

    /// Attaches every file of `files`, in order; see
    /// [`Reply::files`].
    pub fn files(
        self,
        files: impl IntoIterator<Item = rda_http::builders::upload::Upload>,
    ) -> Self {
        self.with(|reply| reply.files(files))
    }

    /// Attaches a poll; see [`Reply::poll`].
    pub fn poll(self, poll: rda_http::builders::poll::Poll) -> Self {
        self.with(|reply| reply.poll(poll))
    }

    /// Shares a client theme; see [`Reply::shared_client_theme`].
    pub fn shared_client_theme(self, theme: rda_http::api::CustomClientThemeShareRequest) -> Self {
        self.with(|reply| reply.shared_client_theme(theme))
    }

    /// Lets the message ping `target`; see [`Reply::ping`].
    pub fn ping(self, target: rda_model::format::Mention) -> Self {
        self.with(|reply| reply.ping(target))
    }

    /// Sets who the message may ping; see [`Reply::mentions`]. The author
    /// of the answered message is pinged only with
    /// [`ping_reply`](Self::ping_reply).
    pub fn mentions(self, mentions: rda_http::builders::AllowedMentions) -> Self {
        self.with(|reply| reply.mentions(mentions))
    }

    /// Sends the message as text-to-speech; see [`Reply::tts`].
    pub fn tts(self) -> Self {
        self.with(Reply::tts)
    }

    /// Sends the message as text-to-speech if `condition` is true and as a
    /// normal message if it is false; see [`Reply::tts_if`].
    pub fn tts_if(self, condition: bool) -> Self {
        self.with(|reply| reply.tts_if(condition))
    }
}

impl std::future::IntoFuture for MessageReply {
    type Output = Result<rda_model::message::Message>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the reply.
    ///
    /// # Errors
    ///
    /// The middleware's error when an outgoing middleware stopped the
    /// reply (nothing is sent then); a validation error when the reply
    /// breaks one of Discord's limits; otherwise when Discord rejects the
    /// message (for example missing permissions in the channel), or when
    /// the event did not come from a running client or the client has
    /// stopped.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let http = self
                .http
                .and_then(|http| http.upgrade())
                .ok_or_else(no_client)?;
            let reference = rda_http::api::MessageReferenceRequest::new(self.message_id)
                .fail_if_not_exists(false);
            let mut reply = crate::ext::run_outgoing(
                self.outgoing.as_ref(),
                crate::middleware::OutgoingKind::ChannelMessage,
                self.reply,
            )
            .await?;
            reply.validate_new_for(&http)?;
            let files = reply.take_files();
            let reply = crate::ext::repeatable(&http, reply);
            let safe_to_repeat = reply.has_nonce();
            let body = reply.into_message(Some(reference), self.ping_reply);
            Ok(http
                .api()
                .create_message(self.channel_id, body)
                .files(&files)
                .idempotent_if(safe_to_repeat)
                .await?)
        })
    }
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

/// Whether a timeout that ends at `until` is running at `now`. A time in
/// the past means no timeout.
#[cfg(feature = "cache")]
fn timed_out(until: Option<rda_model::timestamp::Timestamp>, now: rda_base::time::Wall) -> bool {
    until.is_some_and(|until| until.as_unix_millis() > now.as_unix_millis())
}

/// What changed, read by comparing the cached member ([`old`](Self::old))
/// with the new one. Each comparison reports no change when there is no
/// old member: the cache did not keep it (see the event's documentation)
/// or the event came through a wait or a stream.
#[cfg(feature = "cache")]
impl GuildMemberUpdate {
    /// The roles the member has now and did not have before, in the order
    /// of the new role list. Empty when there is no old member.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::cache::{CachePolicy, MemberPolicy};
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder
    ///     .cache(CachePolicy::default().members(MemberPolicy::all()))
    ///     .on(async |update: GuildMemberUpdate| {
    ///         for role in update.added_roles() {
    ///             println!("{} got {}", update.user.id, role.mention());
    ///         }
    ///         Ok(())
    ///     })
    /// # }
    /// ```
    pub fn added_roles(&self) -> Vec<rda_model::id::RoleId> {
        let Some(old) = &self.old else {
            return Vec::new();
        };
        self.new
            .roles
            .iter()
            .filter(|role| !old.roles.contains(role))
            .copied()
            .collect()
    }

    /// The roles the member had before and no longer has, in the order of
    /// the old role list. Empty when there is no old member.
    pub fn removed_roles(&self) -> Vec<rda_model::id::RoleId> {
        let Some(old) = &self.old else {
            return Vec::new();
        };
        old.roles
            .iter()
            .filter(|role| !self.new.roles.contains(role))
            .copied()
            .collect()
    }

    /// Whether the member's server nickname changed, including being set
    /// or removed. `false` when there is no old member.
    pub fn nick_changed(&self) -> bool {
        self.old
            .as_ref()
            .is_some_and(|old| old.nick.as_deref() != self.new.nick.as_deref())
    }

    /// Whether the user behind the member changed their username, global
    /// name or avatar (the one that is not specific to the server). `false`
    /// when there is no old member; `old.user()` has the earlier values.
    ///
    /// Discord sends such a change once for every server the user shares
    /// with the bot, but the cache keeps one user for all of them: only the
    /// first of these events says `true`. A log for each server looks up
    /// where the user is a member, as the example does.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::sync::Arc;
    ///
    /// use rda::cache::{CachePolicy, MemberPolicy};
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder
    ///     .cache(CachePolicy::default().members(MemberPolicy::all()))
    ///     .on(async |update: GuildMemberUpdate, cache: Arc<Cache>| {
    ///         if let Some(old) = update.old.as_ref().filter(|_| update.user_changed()) {
    ///             let (before, now) = (old.user(), &update.user);
    ///             for guild in cache.mutual_guilds(now.id) {
    ///                 println!("{guild}: {} is now {}", before.username, now.username);
    ///             }
    ///         }
    ///         Ok(())
    ///     })
    /// # }
    /// ```
    pub fn user_changed(&self) -> bool {
        self.old.as_ref().is_some_and(|old| {
            let (old, new) = (old.user(), &self.new.user);
            old.username != new.username
                || old.discriminator != new.discriminator
                || old.global_name != new.global_name
                || old.avatar != new.avatar
        })
    }

    /// When the member was timed out with this update: the end of the new
    /// timeout, if the member is timed out at `now` and was not before.
    /// `None` when there is no old member, and for a timeout that was only
    /// changed (extended or shortened).
    ///
    /// Pass the current time from the client's clock, usually `ctx.now()` (a
    /// [`Wall`](rda_base::time::Wall) time works too), so tests can control
    /// it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder.on(async |update: GuildMemberUpdate, ctx: EventCtx| {
    ///     if let Some(until) = update.timeout_started(ctx.now()) {
    ///         println!("{} is timed out until {until}", update.user.id);
    ///     }
    ///     Ok(())
    /// })
    /// # }
    /// ```
    pub fn timeout_started(
        &self,
        now: impl Into<rda_base::time::Wall>,
    ) -> Option<rda_model::timestamp::Timestamp> {
        let now = now.into();
        let old = self.old.as_ref()?;
        let until = self.new.communication_disabled_until;
        (!timed_out(old.communication_disabled_until, now) && timed_out(until, now))
            .then_some(until)
            .flatten()
    }

    /// Whether this update ended the member's timeout: the member was
    /// timed out at `now` before and is not any more, as when a moderator
    /// removes it. `false` when there is no old member.
    ///
    /// Only the two states of this update are compared: a timeout that
    /// runs out by itself is not reported here, so check
    /// `communication_disabled_until` against the time to know whether a
    /// member is still timed out.
    pub fn timeout_ended(&self, now: impl Into<rda_base::time::Wall>) -> bool {
        let now = now.into();
        self.old.as_ref().is_some_and(|old| {
            timed_out(old.communication_disabled_until, now)
                && !timed_out(self.new.communication_disabled_until, now)
        })
    }
}

/// Channel changes, read by comparing the cached voice state
/// ([`old`](Self::old)) with the new one.
///
/// Discord sends a voice state with no channel when the user leaves voice.
/// The cache keeps the voice states of users in a voice channel only, so
/// with the `voice_states` cache policy on, no
/// old value means the user was not in voice; without it (or for an event
/// that came through a wait or a stream) a user already in voice looks
/// like one who just joined, and the channel a user left is unknown.
impl VoiceStateUpdate {
    /// The voice channel the user was in before, if known.
    pub fn old_channel_id(&self) -> Option<rda_model::id::ChannelId> {
        self.old.as_ref()?.channel_id
    }

    /// The channel the user joined, when they are in a voice channel now
    /// and were in none before (or the old voice state is unknown).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::cache::CachePolicy;
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder
    ///     .cache(CachePolicy::default().voice_states(true))
    ///     .on(async |voice: VoiceStateUpdate| {
    ///         if let Some(channel) = voice.joined() {
    ///             println!("{} joined {}", voice.user_id, channel.mention());
    ///         } else if let Some(channel) = voice.left() {
    ///             println!("{} left {}", voice.user_id, channel.mention());
    ///         } else if let Some(moved) = voice.moved() {
    ///             println!("{} moved to {}", voice.user_id, moved.to.mention());
    ///         }
    ///         Ok(())
    ///     })
    /// # }
    /// ```
    pub fn joined(&self) -> Option<rda_model::id::ChannelId> {
        match (self.old_channel_id(), self.new.channel_id) {
            (None, Some(channel)) => Some(channel),
            _ => None,
        }
    }

    /// The channel the user left, when they are in no voice channel now
    /// and the old voice state names one. `None` when the old voice state
    /// is unknown, even though the user did leave: check
    /// `channel_id.is_none()` for that.
    pub fn left(&self) -> Option<rda_model::id::ChannelId> {
        match (self.old_channel_id(), self.new.channel_id) {
            (Some(channel), None) => Some(channel),
            _ => None,
        }
    }

    /// The channels the user moved from and to, when both the old and the
    /// new voice state name a channel and they differ.
    pub fn moved(&self) -> Option<VoiceMove> {
        match (self.old_channel_id(), self.new.channel_id) {
            (Some(from), Some(to)) if from != to => Some(VoiceMove { from, to }),
            _ => None,
        }
    }
}

/// The voice channels a user moved between, from
/// [`VoiceStateUpdate::moved`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct VoiceMove {
    /// The channel the user was in before.
    pub from: rda_model::id::ChannelId,
    /// The channel the user is in now.
    pub to: rda_model::id::ChannelId,
}

/// Every dispatch, for handlers that look at all of them. Asks for no
/// intents of its own: it sees what the other handlers' and the client's
/// intents bring.
///
/// It does not see the bot's own messages, unless the client
/// [includes them](crate::client::ClientBuilder::include_own_messages), nor
/// events RDA does not know or could not read.
#[derive(Clone, Debug)]
pub struct AnyEvent(Arc<DispatchEvent>);

impl AnyEvent {
    /// The dispatch's kind.
    pub fn kind(&self) -> EventKind {
        self.0.kind()
    }
}

impl Deref for AnyEvent {
    type Target = DispatchEvent;

    fn deref(&self) -> &DispatchEvent {
        &self.0
    }
}

impl Event for AnyEvent {
    const KINDS: &'static [EventKind] = &[];

    fn from_dispatch(dispatch: &DispatchEvent) -> Option<Self> {
        Self::from_shared(dispatch, &Shared::default())
    }
}

impl EventImpl for AnyEvent {
    fn from_shared(dispatch: &DispatchEvent, shared: &Shared) -> Option<Self> {
        Some(Self(shared.dispatch(dispatch)))
    }
}

/// What an event handler can use besides the event: the REST client and
/// the shared state.
#[derive(Clone)]
pub struct EventCtx {
    http: Http,
    states: States,
    shard: u32,
    outgoing: Chain<point::Outgoing>,
    /// The bot's user ID, from `READY`.
    bot: Option<UserId>,
    /// The bot's application, from `READY`.
    application: Option<rda_model::id::ApplicationId>,
    /// Whether the event is a message of the bot itself that the client
    /// leaves out.
    own_message: bool,
    /// The event the handler runs for.
    event: audit::EventMark,
    /// Whether the event may have been handled before.
    replay: bool,
    /// The event's own key, for one of a gateway session.
    dedup: Option<DedupKey>,
}

impl EventCtx {
    /// The bot's own user ID; `None` only before the first shard is ready.
    pub fn bot_user_id(&self) -> Option<UserId> {
        self.bot
    }

    /// Whether `message` mentions the bot: with its `@name`, or as a reply
    /// to one of its messages that pings it. Mentions through a role,
    /// `@everyone` or `@here` do not count.
    ///
    /// Discord fills in the text of a message that mentions the bot even
    /// without the `MESSAGE_CONTENT` intent, so a bot can answer mentions
    /// without that intent.
    ///
    /// ```ignore
    /// .on(async |message: MessageCreate, ctx: EventCtx| {
    ///     if ctx.is_mentioned(&message) && !message.author.is_bot() {
    ///         message.reply("Try `/help`.").await?;
    ///     }
    ///     Ok(())
    /// })
    /// ```
    // discord: developers/events/gateway.mdx, "Message Content Intent".
    pub fn is_mentioned(&self, message: &rda_model::gateway::MessageCreate) -> bool {
        self.bot.is_some_and(|bot| message.mentions_user(bot))
    }

    /// The REST client, for Discord calls the context has no helper for.
    ///
    /// The client is the raw transport layer: it knows nothing of the
    /// client that runs this handler. Messages sent with it directly
    /// (`channel.send(ctx.http(), ..)` or `ctx.http().api()`) skip the
    /// client's outgoing middleware and with it the client-wide
    /// `allowed_mentions` default, so they ping nobody unless the message
    /// itself allows it; and the helpers called with it skip the
    /// permission preflight. Pass the context to the helpers instead
    /// (`channel.send(&ctx, ..)`, see [`ext`](crate::ext)) to keep both.
    pub fn http(&self) -> &Http {
        &self.http
    }

    /// The shards this process runs, by number: whether each is ready and
    /// how fast Discord answers it (see [`shards`](crate::shards)). Empty
    /// when no gateway client runs this handler.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn shards(&self) -> Vec<crate::shards::ShardInfo> {
        crate::shards::list_from(self.states())
    }

    /// The time between the shard that received this event's last heartbeat and
    /// Discord's answer, the number a `/ping` command shows; the average of
    /// all shards when that one has none yet. `None` until the first answer, within about 41
    /// seconds of connecting, and when no gateway client runs this handler.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn latency(&self) -> Option<Duration> {
        crate::shards::latency_at(self.states(), self.shard)
    }

    /// The shared values of the client.
    pub(crate) fn states(&self) -> &States {
        &self.states
    }

    /// The client's outgoing middleware; `None` when there are none.
    pub(crate) fn outgoing(&self) -> Option<&Chain<point::Outgoing>> {
        (!self.outgoing.is_empty()).then_some(&self.outgoing)
    }

    /// The shard that received the event.
    pub fn shard(&self) -> u32 {
        self.shard
    }

    /// Whether this event may have been handled before: it arrived again
    /// after a restart that resumed the session (see `rda::persist`), or,
    /// for a worker behind a broker, it was handed out before to a worker
    /// that did not finish it.
    ///
    /// After such a restart Discord repeats every event from the oldest
    /// one that was unfinished at the shutdown, so most repeated events
    /// *were* handled and some were not: `true` says "look before you do it
    /// again", not "skip this". The events that arrived while the bot was
    /// down come after them and are not repeats. Use
    /// [`once`](Self::once) to do something once in either case, and this
    /// method to skip what is only useful at the time, such as a greeting.
    ///
    /// Always `false` without saved sessions, and for the events the client
    /// makes itself, such as [`Shutdown`] and [`ShardDisconnected`]. A
    /// connection that breaks and resumes while the bot runs repeats
    /// nothing.
    ///
    /// ```ignore
    /// .on(async |message: MessageCreate, ctx: EventCtx| {
    ///     if message.content == "!ping" && !ctx.is_replay() {
    ///         message.reply("Pong").await?;
    ///     }
    ///     Ok(())
    /// })
    /// ```
    pub fn is_replay(&self) -> bool {
        self.replay
    }

    /// The cached custom model `M` of member `user` in guild `guild`: a
    /// slim member representation registered with
    /// [`CachePolicy::member_model`](rda_cache::CachePolicy::member_model).
    /// `None` with the cache off, when `M` was never registered, or when
    /// its member policy did not select the member.
    ///
    /// Lower-level equivalent: take `Arc<Cache>` as a parameter and call
    /// [`Cache::member_model`](rda_cache::Cache::member_model).
    #[cfg(feature = "cache")]
    pub fn member_model<M: rda_cache::CacheModel<rda_cache::CachedMember>>(
        &self,
        guild: rda_model::id::GuildId,
        user: rda_model::id::UserId,
    ) -> Option<Arc<M>> {
        crate::interaction::ctx::cache_from(&self.states)
            .ok()?
            .member_model::<M>(guild, user)
    }

    /// Waits for the first event of type `E` that `filter` accepts, for
    /// at most [`DEFAULT_WAIT`] or the [`timeout`](WaitFor::timeout) you
    /// set; `.await` gives `None` when the time runs out.
    ///
    /// ```ignore
    /// let answer = ctx
    ///     .wait_for(move |reply: &MessageCreate| reply.author.id == user)
    ///     .timeout(mins(1))
    ///     .await?;
    /// ```
    ///
    /// Waits see events before handlers do, so waiting for the next message
    /// of the handler's own channel works. Like handlers, a wait does not
    /// see the bot's own messages unless the client
    /// [includes them](crate::client::ClientBuilder::include_own_messages).
    ///
    /// While an event handler waits, its time limit stands still and the
    /// next events of its channel, server or member run. After the wait it
    /// goes on beside them, with its whole limit again. When the client
    /// stops, a handler that waits is dropped.
    ///
    /// The wait starts when `wait_for` is called, not at `.await`: events
    /// that arrived before the call are not seen, so call it before asking
    /// the user for an answer.
    ///
    /// # Errors
    ///
    /// At the `.await`: an error naming the missing intent when the
    /// client's intents deliver no `E` at all (for example a wait for
    /// [`GuildMemberAdd`] without `GUILD_MEMBERS`), which would otherwise
    /// only time out; and a capacity error when too many waits are open.
    pub fn wait_for<E, F>(&self, filter: F) -> WaitFor<E>
    where
        E: Event,
        F: Fn(&E) -> bool + Send + 'static,
    {
        wait_for(&self.states, filter)
    }

    /// Every command and subcommand the bot has, for a help text or a
    /// welcome message sent from an event handler:
    /// [`Ctx::commands`](crate::interaction::ctx::Ctx::commands) without a
    /// user, so names and descriptions are the ones without translation.
    /// Hidden and owner-only commands are included, marked as such.
    ///
    /// ```no_run
    /// use rda::event::{EventCtx, MessageCreate};
    /// use rda::prelude::*;
    ///
    /// async fn list(message: MessageCreate, ctx: EventCtx) -> Result {
    ///     if ctx.is_mentioned(&message) && !message.author.is_bot() {
    ///         let names: Vec<String> = ctx
    ///             .commands()
    ///             .into_iter()
    ///             .filter(|command| !command.hidden && !command.owners_only)
    ///             .map(|command| command.name)
    ///             .collect();
    ///         message.reply(names.join(", ")).await?;
    ///     }
    ///     Ok(())
    /// }
    /// ```
    pub fn commands(&self) -> Vec<crate::interaction::commands::CommandInfo> {
        crate::interaction::commands::commands_of(&self.states, None)
    }

    /// Waits for one click (or select choice) on `source`: a message the
    /// handler sent, a message ID or a custom ID. It is
    /// [`Ctx::wait_for_component`](crate::interaction::ctx::Ctx::wait_for_component)
    /// for event handlers: `.await` it for the click, `None` when nobody
    /// clicked in time.
    ///
    /// Nobody invoked an event handler, so anyone's click counts until
    /// [`user`](crate::interaction::collect::WaitForComponent::user) names
    /// who may click; `only_invoker` is an error here.
    ///
    /// The wait is gone when the bot restarts, and the buttons then answer
    /// nobody. For buttons that stay (a role menu, a ticket button), write a
    /// `#[component]` handler instead.
    ///
    /// ```no_run
    /// use rda::event::{EventCtx, GuildMemberAdd};
    /// use rda::prelude::*;
    ///
    /// async fn greet(member: GuildMemberAdd, ctx: EventCtx) -> Result {
    ///     let welcome = ChannelId::new(80351110224678912).unwrap();
    ///     let user = member.user.id;
    ///     let hello = Reply::new()
    ///         .content(format!("Welcome, {}!", user.mention()))
    ///         .component(Component::row([Button::success("I read the rules", "rules-read")]));
    ///     let sent = welcome.send(&ctx, hello).await?;
    ///     let click = ctx
    ///         .wait_for_component(&sent)
    ///         .user(user)
    ///         .timeout(mins(10))
    ///         .await?;
    ///     if let Some(click) = click {
    ///         click.reply("Thank you!").ephemeral().await?;
    ///     }
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// At the `.await`: an internal error when the bot runs without a
    /// gateway client, and a capacity error when too many waits are open.
    pub fn wait_for_component(
        &self,
        source: impl Into<crate::interaction::collect::ComponentSource>,
    ) -> crate::interaction::collect::WaitForComponent {
        use crate::interaction::collect;
        collect::WaitForComponent::registered(collect::register_in_event(
            &self.states,
            source.into(),
        ))
    }

    /// Collects clicks (and select choices) on `source` until a limit is
    /// reached:
    /// [`Ctx::collect_components`](crate::interaction::ctx::Ctx::collect_components)
    /// for event handlers. What
    /// [`wait_for_component`](Self::wait_for_component) says about users,
    /// restarts and errors is true here too; the errors surface at the
    /// `.await` or at
    /// [`stream`](crate::interaction::collect::CollectComponents::stream).
    pub fn collect_components(
        &self,
        source: impl Into<crate::interaction::collect::ComponentSource>,
    ) -> crate::interaction::collect::CollectComponents {
        use crate::interaction::collect;
        collect::CollectComponents::registered(collect::register_in_event(
            &self.states,
            source.into(),
        ))
    }

    /// The renderer of persistent Views for `guild`, the server the message
    /// is sent to (`None` for a direct message), with the client's signer,
    /// store and jobs:
    /// [`Ctx::persistent_views`](crate::interaction::ctx::Ctx::persistent_views)
    /// for event handlers. Use it for buttons that an event sends and that
    /// must work for hours or after a restart, when
    /// [`wait_for_component`](Self::wait_for_component) is too short-lived.
    ///
    /// Clicks go to the View type, which the client needs to know
    /// (`ClientBuilder::view`). They only work in `guild`, as the signed
    /// custom IDs name it.
    ///
    /// A View that takes its buttons away when it expires
    /// ([`REMOVE_ON_EXPIRY`](crate::interaction::persistent::PersistentView::REMOVE_ON_EXPIRY))
    /// also needs a call of
    /// [`expire_later`](crate::interaction::persistent::PersistentViews::expire_later)
    /// with the sent message.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    /// use serde::{Deserialize, Serialize};
    ///
    /// #[derive(Serialize, Deserialize)]
    /// struct Welcome {
    ///     waves: u32,
    /// }
    ///
    /// #[view(persistent)]
    /// impl Welcome {
    ///     fn render(&self, ui: &mut Ui<Self>) {
    ///         ui.content(format!("Somebody joined. Waves: {}", self.waves));
    ///         ui.button("Wave", Self::wave);
    ///     }
    ///
    ///     #[action]
    ///     async fn wave(&mut self, _ctx: ComponentCtx) -> Result {
    ///         self.waves += 1;
    ///         Ok(())
    ///     }
    /// }
    ///
    /// async fn greet(member: GuildMemberAdd, ctx: EventCtx) -> Result {
    ///     let channel = ChannelId::new(80351110224678912).unwrap();
    ///     let views = ctx.persistent_views(Some(member.guild_id))?;
    ///     // `None`: anyone may click.
    ///     let reply = views.render(&Welcome { waves: 0 }, None).await?;
    ///     channel.send(&ctx, reply).await?;
    ///     Ok(())
    /// }
    /// # let _ = Client::builder(Token::new("test.token").unwrap())
    /// #     .view::<Welcome>()
    /// #     .on(greet);
    /// ```
    ///
    /// # Errors
    ///
    /// An internal error when the client has no custom ID signer
    /// ([`ClientBuilder::custom_id_signer`](crate::client::ClientBuilder::custom_id_signer)),
    /// and before the first shard is ready, which gives the application ID;
    /// no event of a gateway precedes that.
    pub fn persistent_views(
        &self,
        guild: Option<rda_model::id::GuildId>,
    ) -> Result<crate::interaction::persistent::PersistentViews> {
        let application = self.application.ok_or_else(|| {
            Error::internal("persistent Views need the application ID, which `READY` gives")
        })?;
        crate::interaction::persistent::PersistentViews::from_parts(
            &self.states,
            application,
            guild,
        )
    }

    /// Collects every event of type `E` that `filter` accepts until a limit
    /// is reached: [`max`](Collect::max) events, the
    /// [`timeout`](Collect::timeout) (default [`DEFAULT_WAIT`]) or an
    /// [`idle`](Collect::idle) gap. Like [`wait_for`](Self::wait_for) it
    /// starts at the call, sees events before handlers, leaves out the
    /// bot's own messages, and does not count toward the handler's time
    /// limit.
    ///
    /// ```ignore
    /// let votes = ctx
    ///     .collect(move |reaction: &ReactionAdd| reaction.message_id == poll)
    ///     .max(10)
    ///     .timeout(mins(1))
    ///     .await?;
    /// ```
    ///
    /// # Errors
    ///
    /// At the `.await` (or [`stream`](Collect::stream)), as for
    /// [`wait_for`](Self::wait_for): the client's intents deliver no `E`,
    /// or too many waits are open.
    pub fn collect<E, F>(&self, filter: F) -> Collect<E>
    where
        E: Event,
        F: Fn(&E) -> bool + Send + 'static,
    {
        collect(&self.states, filter)
    }

    /// Looks up who did what `event` reports, in the audit log: who kicked
    /// a member, banned a user, deleted a channel or changed a role. See
    /// [`AuditSubject`](audit::AuditSubject) for the events it works with,
    /// or pass an [`AuditQuery`](audit::AuditQuery) of your own.
    ///
    /// Discord sends the audit log entry as its own event, shortly before
    /// or after the event it explains. The client keeps the entries of the
    /// last [`RECENT_ENTRIES`](audit::RECENT_ENTRIES) and waits up to
    /// [`AUDIT_WAIT`](audit::AUDIT_WAIT) (change it with
    /// [`timeout`](audit::AuditFor::timeout)) for one that has not arrived
    /// yet. `None` means there is no entry: a member who left on their
    /// own, an action Discord does not log, or the bot lacks the View
    /// Audit Log permission in the guild (tell that apart with
    /// `audit_for(..).require_permission()`).
    ///
    /// When the same target was changed twice in a short time, the entry
    /// must fit the event: see [`AuditSubject`](audit::AuditSubject) for how
    /// that is told. For member updates it needs the old member, which the
    /// cache keeps only when its member policy says so; without it, two
    /// changes within [`AUDIT_WAIT`](audit::AUDIT_WAIT) can be mixed up.
    ///
    /// Needs the `GUILD_MODERATION` intent.
    ///
    /// ```ignore
    /// client.on(|left: GuildMemberRemove, ctx: EventCtx| async move {
    ///     if let Some(entry) = ctx.audit_for(&left).await? {
    ///         tracing::info!(moderator = ?entry.user_id, reason = ?entry.reason, "member kicked");
    ///     }
    ///     Ok(())
    /// })
    /// ```
    ///
    /// # Errors
    ///
    /// Awaiting it fails with an internal error outside a gateway client,
    /// without the intent, or when too many waits are open.
    pub fn audit_for<E: audit::AuditSubject>(&self, event: &E) -> audit::AuditFor {
        audit::AuditFor::new(&self.states, self.event, event)
    }

    /// Looks up the newest audit log entry of one of `actions` in `guild`,
    /// whatever it targets, like [`audit_for`](Self::audit_for): for actions
    /// whose entries name no target, such as members moved between voice
    /// channels or disconnected. Narrow it down with
    /// [`filter`](audit::AuditFor::filter), for example to the entry's
    /// `channel_id()`.
    ///
    /// Such an entry says who acted and how often, not on whom. Discord also
    /// merges quick repetitions into the first entry without another event,
    /// so `None` does not prove that nobody did it.
    ///
    /// Needs the `GUILD_MODERATION` intent.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::model::audit_log::AuditLogActionType;
    /// use rda::prelude::*;
    ///
    /// # async fn run(voice: VoiceStateUpdate, ctx: EventCtx) -> Result {
    /// if let (Some(guild), Some(moved)) = (voice.guild_id, voice.moved()) {
    ///     let entry = ctx
    ///         .audit_entry(guild, &[AuditLogActionType::MemberMove])
    ///         .filter(move |entry| entry.channel_id() == Some(moved.to))
    ///         .await?;
    ///     if let Some(moderator) = entry.and_then(|entry| entry.user_id) {
    ///         println!("probably moved by {}", moderator.mention());
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`audit_for`](Self::audit_for).
    // discord: developers/resources/audit-log.mdx, "Audit Log Entry
    // Merging" and "Optional Audit Entry Info".
    pub fn audit_entry(
        &self,
        guild: rda_model::id::GuildId,
        actions: &'static [rda_model::audit_log::AuditLogActionType],
    ) -> audit::AuditFor {
        self.audit_for(&audit::AuditQuery::new(guild, actions))
    }

    /// The shared value of type `T`, provided with
    /// [`ClientBuilder::state`](crate::client::ClientBuilder::state).
    ///
    /// # Errors
    ///
    /// An internal error when no value of type `T` was provided.
    pub fn state<T: rda_base::rt::MaybeSend + rda_base::rt::MaybeSync + 'static>(
        &self,
    ) -> Result<State<T>> {
        self.states.get()
    }
}

impl fmt::Debug for EventCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventCtx")
            .field("shard", &self.shard)
            .finish_non_exhaustive()
    }
}

/// A value an event handler can take after the event: [`EventCtx`],
/// [`State<T>`], [`Http`], a type of your own that implements
/// [`FromContext`], or `Option` of one of these. Implement this trait only for a value that needs the
/// [`EventCtx`] itself, such as its shard, or that makes a request.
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
fn event_in<E: Event>(
    envelope: &Envelope,
    http: &Http,
    outgoing: &Chain<point::Outgoing>,
) -> Option<E> {
    Some(E::from_envelope(envelope)?.with_http(http, outgoing))
}

type Erased = Arc<dyn Fn(&Envelope, EventCtx) -> Option<BoxFuture<'static, Result>> + Send + Sync>;

/// The registered event handlers, by event kind.
#[derive(Clone, Default)]
pub(crate) struct Handlers {
    by_kind: HashMap<EventKind, Vec<Registered<Erased>>>,
    any: Vec<Registered<Erased>>,
    /// Handlers of events made from other payloads (cache events,
    /// unknown dispatches).
    other: Vec<Registered<Erased>>,
    /// Handlers of the client's own signals.
    signals: Vec<Registered<ErasedSignal>>,
    intents: Intents,
    /// Which handlers asked for the privileged intents.
    intent_sources: crate::client::intent_sources::IntentSources,
    /// Who hears of the handlers' errors, by plugin scope.
    failures: HashMap<Option<usize>, owned::OnFailure>,
    /// What applies to the handlers of each plugin; empty before
    /// [`settle`](Self::settle).
    surroundings: Surroundings,
    /// The shared values the handlers cannot run without.
    needs: Needs,
    /// Whether a handler takes `GuildLeft`.
    stores_guilds: bool,
}

type ErasedSignal =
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
}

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

/// Which messages are the bot's own, and whether the client leaves them out.
#[derive(Clone)]
pub(crate) struct OwnMessages {
    /// Whether the client asked for them.
    included: bool,
    /// The bot's user ID, learned from `READY`; 0 until then.
    bot: Arc<AtomicU64>,
    /// The bot's application ID, learned from `READY`; 0 until then.
    application: Arc<AtomicU64>,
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

/// A stream of one event type, from
/// [`Client::events`](crate::client::Client::events): a loop instead of a
/// handler.
///
/// ```ignore
/// let mut messages = client.events::<MessageCreate>();
/// while let Some(message) = messages.next().await {
///     // ..
/// }
/// ```
///
/// It sees events in the order of their keys like handlers do, holds up
/// to [`STREAM_CAPACITY`] events, and drops new ones while full (counted
/// in [`dropped`](Self::dropped)). Dropping the stream unsubscribes it. It
/// does not add intents: the event's intents must be in the client's
/// (from [`intents`](crate::client::ClientBuilder::intents) or a handler).
pub struct EventStream<E> {
    receiver: tokio::sync::mpsc::Receiver<E>,
    dropped: Arc<AtomicU64>,
}

impl<E> EventStream<E> {
    /// The next event; `None` once the client has stopped.
    pub async fn next(&mut self) -> Option<E> {
        self.receiver.recv().await
    }

    /// How many events were dropped because the stream was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl<E> fmt::Debug for EventStream<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventStream")
            .field("dropped", &self.dropped())
            .finish_non_exhaustive()
    }
}

/// The default time [`wait_for`](EventCtx::wait_for) waits: five minutes.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(5 * 60);

/// The most waits open at once; more fail with
/// [`ErrorKind::CapacityExceeded`](crate::error::ErrorKind::CapacityExceeded).
pub const MAX_WAITERS: usize = 10_000;

/// One event on offer to the waits.
struct Offer<'a> {
    envelope: &'a Envelope,
    /// Whether it is a message of the bot itself that the client leaves out.
    own: bool,
    http: &'a Http,
    outgoing: &'a Chain<point::Outgoing>,
}

impl Offer<'_> {
    /// The event as an `E`, unless it is none or `E` leaves out messages of
    /// the bot itself.
    fn event<E: Event>(&self) -> Option<E> {
        if self.own && !E::OWN_MESSAGES {
            return None;
        }
        event_in(self.envelope, self.http, self.outgoing)
    }
}

/// Gets each event it may take, or `None` when it is only asked whether
/// anybody still waits. Returns whether to keep it.
type Waiter = Box<dyn FnMut(Option<&Offer<'_>>) -> bool + Send>;

/// A wait, behind a lock of its own so that its filter runs without the
/// lock of the whole list (a filter may then start another wait).
type SharedWaiter = Arc<std::sync::Mutex<Waiter>>;

/// The open waits, by the events they can take.
#[derive(Default)]
struct WaitList {
    /// Waits for parsed dispatches of one kind.
    by_kind: HashMap<EventKind, Vec<SharedWaiter>>,
    /// Waits for every parsed dispatch.
    any: Vec<SharedWaiter>,
    /// Waits for what is not a parsed dispatch.
    other: Vec<SharedWaiter>,
    /// Events offered since the last [`prune`](Self::prune).
    offered: u32,
}

impl WaitList {
    fn len(&self) -> usize {
        self.by_kind.values().map(Vec::len).sum::<usize>() + self.any.len() + self.other.len()
    }

    /// The waits that may take `payload`.
    fn for_payload(&self, payload: &Payload) -> Vec<SharedWaiter> {
        let Payload::Event(dispatch) = payload else {
            return self.other.clone();
        };
        let of_kind = self.by_kind.get(&dispatch.kind()).into_iter().flatten();
        of_kind.chain(&self.any).cloned().collect()
    }

    /// Adds a wait for `E`.
    fn push<E: Event>(&mut self, waiter: SharedWaiter) {
        match E::KINDS {
            _ if !E::DISPATCH => self.other.push(waiter),
            [] => self.any.push(waiter),
            kinds => {
                debug_assert_eq!(kinds.len(), 1, "a wait is in one list");
                for kind in kinds {
                    self.by_kind
                        .entry(*kind)
                        .or_default()
                        .push(Arc::clone(&waiter));
                }
            }
        }
    }

    /// Keeps the waits `keep` accepts.
    fn retain(&mut self, mut keep: impl FnMut(&SharedWaiter) -> bool) {
        self.by_kind.retain(|_, waiters| {
            waiters.retain(&mut keep);
            !waiters.is_empty()
        });
        self.any.retain(&mut keep);
        self.other.retain(&mut keep);
    }

    /// Removes the waits nobody waits for any more, such as those that
    /// timed out: only an event of their own kind would remove them
    /// otherwise. Returns them, to be dropped without the list's lock.
    #[must_use]
    fn prune(&mut self) -> Vec<SharedWaiter> {
        self.offered = 0;
        let mut gone = Vec::new();
        self.retain(|waiter| {
            let keep = match waiter.try_lock() {
                Ok(mut waiter) => (*waiter)(None),
                // Its filter runs now, maybe the very one that starts a wait.
                Err(std::sync::TryLockError::WouldBlock) => true,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => (*poisoned.into_inner())(None),
            };
            if !keep {
                gone.push(Arc::clone(waiter));
            }
            keep
        });
        gone
    }
}

/// How many events are offered before the waits nobody waits for any more
/// are looked for.
const PRUNE_EVERY: u32 = 256;

/// Which envelope of a shard was offered to the waits but handed back by
/// the executor: the pipeline offers the same envelope again, and the
/// waits must not see it twice.
#[derive(Clone, Copy, PartialEq, Eq)]
struct HandedBack {
    shard: u32,
    seq: Option<u64>,
    received_at: rda_base::time::Mono,
}

impl HandedBack {
    fn of(envelope: &Envelope) -> Self {
        Self {
            shard: envelope.shard,
            seq: envelope.seq,
            received_at: envelope.received_at,
        }
    }
}

/// The open waits of a client, fed before the executor's lanes so a
/// handler waiting for the next message of its own channel does not wait
/// for itself.
pub(crate) struct EventWaiters {
    waiters: std::sync::Mutex<WaitList>,
    /// Per shard, the envelope the executor handed back after the waits
    /// saw it (at most one per shard: the pipeline retries it before it
    /// offers the next).
    handed_back: std::sync::Mutex<Vec<HandedBack>>,
    clock: Arc<dyn Clock>,
    /// Audit log entries kept for [`EventCtx::audit_for`].
    recent_audit: audit::RecentEntries,
    /// The client's intents, once it is built: which events can arrive.
    intents: std::sync::OnceLock<Intents>,
    /// Waits refused because too many were open.
    rejected: std::sync::atomic::AtomicU64,
}

impl EventWaiters {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            waiters: std::sync::Mutex::default(),
            handed_back: std::sync::Mutex::default(),
            clock,
            recent_audit: audit::RecentEntries::default(),
            intents: std::sync::OnceLock::new(),
            rejected: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// How many waits are open, and how many were refused so far.
    pub(crate) fn counts(&self) -> (usize, u64) {
        let (open, gone) = {
            let mut waiters = self
                .waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let gone = waiters.prune();
            (waiters.len(), gone)
        };
        drop(gone);
        (
            open,
            self.rejected.load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Records the client's intents, which decide the events that can
    /// arrive. Only the first call counts: a client's intents are fixed
    /// when it is built.
    pub(crate) fn set_intents(&self, intents: Intents) {
        let _ = self.intents.set(intents);
    }

    /// Whether the client receives audit log events (its intents include
    /// `GUILD_MODERATION`).
    fn receives_audit_log(&self) -> bool {
        self.intents
            .get()
            .is_some_and(|intents| intents.contains(Intents::GUILD_MODERATION))
    }

    /// An error when the client's intents deliver no dispatch `E` is made
    /// from, so a wait for it could only time out. Fine before the intents
    /// are known (a client still being built, or a test).
    fn check_delivered<E: Event>(&self, what: &str) -> Result<()> {
        let Some(&intents) = self.intents.get() else {
            return Ok(());
        };
        match undelivered::<E>(intents) {
            None => Ok(()),
            Some(needed) => Err(Error::internal(format!(
                "`{what}` for `{event}` events can never finish: they need the intent {names}, \
                 which the client does not ask for; add it with `ClientBuilder::intents(..)` or \
                 `ClientBuilder::listen::<{event}>()`",
                event = event_name::<E>(),
                names = intent_names(needed),
            ))),
        }
    }

    /// Offers the event of `envelope` to every wait that can take it; a wait
    /// that takes it, or whose waiter is gone, is removed. Audit log entries
    /// are also kept for a while, for [`EventCtx::audit_for`].
    /// `own` marks a message of the bot itself that the client leaves out.
    pub(crate) fn feed(
        &self,
        envelope: &Envelope,
        own: bool,
        http: &Http,
        outgoing: &Chain<point::Outgoing>,
    ) {
        if let Some(entry) = GuildAuditLogEntryCreate::from_envelope(envelope) {
            self.recent_audit.push(entry, self.clock.mono());
        }
        // Copied out, so that filters run without the list's lock.
        let mut gone = Vec::new();
        let candidates = {
            let mut waiters = self
                .waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            waiters.offered += 1;
            if waiters.offered >= PRUNE_EVERY {
                gone = waiters.prune();
            }
            waiters.for_payload(&envelope.payload)
        };
        drop(gone);
        let offer = Offer {
            envelope,
            own,
            http,
            outgoing,
        };
        let mut finished = Vec::new();
        for waiter in candidates {
            let keep = {
                let mut waiter = waiter
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // A panicking filter must not end the shard's processing
                // task, which feeds every wait and handler.
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (*waiter)(Some(&offer))))
            };
            match keep {
                Ok(true) => {}
                Ok(false) => finished.push(waiter),
                Err(_) => {
                    tracing::warn!("an event wait's filter panicked; the wait was ended");
                    finished.push(waiter);
                }
            }
        }
        if !finished.is_empty() {
            let finished: HashSet<_> = finished.iter().map(Arc::as_ptr).collect();
            self.waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|waiter| !finished.contains(&Arc::as_ptr(waiter)));
        }
    }

    /// [`feed`](Self::feed), unless the waits saw `envelope` already: it
    /// is the one the executor handed back last on its shard.
    fn feed_once(
        &self,
        envelope: &Envelope,
        own: bool,
        http: &Http,
        outgoing: &Chain<point::Outgoing>,
    ) {
        let mark = HandedBack::of(envelope);
        let seen = {
            let mut handed_back = self
                .handed_back
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match handed_back.iter().position(|back| back.shard == mark.shard) {
                // Whatever the shard offers next settles its mark.
                Some(index) => handed_back.swap_remove(index) == mark,
                None => false,
            }
        };
        if !seen {
            self.feed(envelope, own, http, outgoing);
        }
    }

    /// Remembers that the executor handed `envelope` back after the waits
    /// saw it.
    fn handed_back(&self, envelope: &Envelope) {
        let mark = HandedBack::of(envelope);
        let mut handed_back = self
            .handed_back
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        handed_back.retain(|back| back.shard != mark.shard);
        handed_back.push(mark);
    }

    fn register<E, F>(&self, filter: F) -> Result<tokio::sync::oneshot::Receiver<E>>
    where
        E: Event,
        F: Fn(&E) -> bool + Send + 'static,
    {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let mut sender = Some(sender);
        let waiter: Waiter = Box::new(move |offer: Option<&Offer<'_>>| {
            let Some(open) = &sender else { return false };
            if open.is_closed() {
                return false;
            }
            match offer.and_then(Offer::event::<E>) {
                Some(event) if filter(&event) => {
                    if let Some(sender) = sender.take() {
                        let _ = sender.send(event);
                    }
                    false
                }
                _ => true,
            }
        });
        self.push::<E>(waiter)?;
        Ok(receiver)
    }

    /// Registers a wait that takes every matching event until its receiver
    /// is dropped.
    pub(crate) fn register_many<E, F>(
        &self,
        filter: F,
    ) -> Result<tokio::sync::mpsc::UnboundedReceiver<E>>
    where
        E: Event,
        F: Fn(&E) -> bool + Send + 'static,
    {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let waiter: Waiter = Box::new(move |offer: Option<&Offer<'_>>| {
            if sender.is_closed() {
                return false;
            }
            if let Some(event) = offer.and_then(Offer::event::<E>)
                && filter(&event)
            {
                let _ = sender.send(event);
            }
            true
        });
        self.push::<E>(waiter)?;
        Ok(receiver)
    }

    /// Registers a wait for [`Collect`]: it takes every matching event
    /// until its receiver is dropped, holding at most
    /// [`COLLECT_CAPACITY`] events the collector has not taken yet. A
    /// matching event that finds the buffer full ends the wait and sets
    /// `overflowed`.
    fn register_bounded<E, F>(
        &self,
        filter: F,
        overflowed: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<tokio::sync::mpsc::Receiver<E>>
    where
        E: Event,
        F: Fn(&E) -> bool + Send + 'static,
    {
        let (sender, receiver) = tokio::sync::mpsc::channel(COLLECT_CAPACITY);
        let waiter: Waiter = Box::new(move |offer: Option<&Offer<'_>>| {
            if sender.is_closed() {
                return false;
            }
            let Some(event) = offer.and_then(Offer::event::<E>) else {
                return true;
            };
            if !filter(&event) {
                return true;
            }
            match sender.try_send(event) {
                Ok(()) => true,
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    overflowed.store(true, Ordering::Relaxed);
                    false
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => false,
            }
        });
        self.push::<E>(waiter)?;
        Ok(receiver)
    }

    fn push<E: Event>(&self, waiter: Waiter) -> Result<()> {
        let mut gone = Vec::new();
        let added = {
            let mut waiters = self
                .waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if waiters.len() >= MAX_WAITERS {
                gone = waiters.prune();
            }
            let room = waiters.len() < MAX_WAITERS;
            if room {
                waiters.push::<E>(Arc::new(std::sync::Mutex::new(waiter)));
            }
            room
        };
        drop(gone);
        if added {
            return Ok(());
        }
        self.rejected
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Err(Error::capacity_exceeded(format!(
            "{MAX_WAITERS} waits for events are open already; give waits a timeout"
        )))
    }
}

/// The most events a [`Collect`] holds that its collector has not taken
/// yet; see [`CollectStream::overflowed`].
pub const COLLECT_CAPACITY: usize = 256;

/// A collection's registration: its events, its clock and when it
/// started.
struct Collecting<E> {
    receiver: tokio::sync::mpsc::Receiver<E>,
    clock: Arc<dyn Clock>,
    started: rda_base::time::Mono,
    overflowed: Arc<std::sync::atomic::AtomicBool>,
}

/// Starts collecting every `E` that `filter` accepts; see
/// [`EventCtx::collect`].
pub(crate) fn collect<E, F>(states: &States, filter: F) -> Collect<E>
where
    E: Event,
    F: Fn(&E) -> bool + Send + 'static,
{
    let registered = states.get::<EventWaiters>().and_then(|waiters| {
        waiters.check_delivered::<E>("collect")?;
        let overflowed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let receiver = waiters.register_bounded(filter, Arc::clone(&overflowed))?;
        Ok(Collecting {
            receiver,
            clock: Arc::clone(&waiters.clock),
            started: waiters.clock.mono(),
            overflowed,
        })
    });
    Collect {
        registered,
        timeout: DEFAULT_WAIT,
        idle: None,
        max: None,
    }
}

/// A collection of events: see [`EventCtx::collect`]. It ends at the first
/// of: [`max`](Self::max) events, the [`timeout`](Self::timeout) (default
/// [`DEFAULT_WAIT`]), no new event for the [`idle`](Self::idle) time, or
/// more than [`COLLECT_CAPACITY`] events waiting to be taken (see
/// [`CollectStream::overflowed`]).
///
/// The collection is registered when it is created, and its timeout
/// counts from then, not from the `.await` or [`stream`](Self::stream).
#[must_use = "a collection does nothing until it is awaited"]
pub struct Collect<E> {
    registered: Result<Collecting<E>>,
    timeout: Duration,
    idle: Option<Duration>,
    max: Option<usize>,
}

impl<E> Collect<E> {
    /// Stops after `max` events.
    pub fn max(mut self, max: u32) -> Self {
        self.max = Some(usize::try_from(max).unwrap_or(usize::MAX));
        self
    }

    /// Stops when the whole collection has taken `timeout`, counted from
    /// the call that started it.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Stops when no matching event came for `idle`, counted from the call
    /// that started the collection and again from each event taken from it
    /// ([`CollectStream::next`] tells what that means for a slow handler).
    pub fn idle(mut self, idle: Duration) -> Self {
        self.idle = Some(idle);
        self
    }

    /// A collection that fails with `error` when it is awaited or streamed.
    pub(crate) fn failed(error: Error) -> Self {
        Self {
            registered: Err(error),
            timeout: DEFAULT_WAIT,
            idle: None,
            max: None,
        }
    }
}

impl<E> fmt::Debug for Collect<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Collect")
            .field("timeout", &self.timeout)
            .field("idle", &self.idle)
            .field("max", &self.max)
            .finish_non_exhaustive()
    }
}

impl<E: Send + 'static> Collect<E> {
    /// The events one at a time, as they arrive, instead of all at the
    /// end. The same limits apply; [`next`](CollectStream::next) gives
    /// `None` once one is reached.
    ///
    /// # Errors
    ///
    /// Outside a gateway client, when too many waits are open, or when the
    /// client does not ask for the intents the event needs.
    pub fn stream(self) -> Result<CollectStream<E>> {
        let Collecting {
            receiver,
            clock,
            started,
            overflowed,
        } = self.registered?;
        let left = started
            .saturating_add(self.timeout)
            .saturating_duration_since(clock.mono());
        let deadline = Box::pin(clock.sleep(crate::waiting::capped(left)));
        let mut stream = CollectStream {
            receiver: Some(receiver),
            clock,
            deadline,
            idle: self.idle,
            idle_end: self.idle.map(|idle| started.saturating_add(idle)),
            left: self.max.unwrap_or(usize::MAX),
            overflowed,
        };
        if stream.left == 0 {
            stream.finish();
        }
        Ok(stream)
    }
}

impl<E: Send + 'static> std::future::IntoFuture for Collect<E> {
    type Output = Result<Vec<E>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// The events collected, in the order they arrived; possibly none.
    ///
    /// # Errors
    ///
    /// Outside a gateway client, when too many waits are open, or when the
    /// client does not ask for the intents the event needs.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut stream = self.stream()?;
            let mut events = Vec::new();
            while let Some(event) = stream.next().await {
                events.push(event);
            }
            Ok(events)
        })
    }
}

/// Collected events one at a time, from [`Collect::stream`]. Dropping it
/// ends the collection.
///
/// It holds up to [`COLLECT_CAPACITY`] events that [`next`](Self::next)
/// has not given out yet. A matching event that finds it full ends the
/// collection (rather than piling up events without bound): `next` gives
/// the events already held, then `None`, and
/// [`overflowed`](Self::overflowed) tells this end apart.
pub struct CollectStream<E> {
    /// `None` once the collection ended; dropping the receiver removes
    /// the wait at the next event.
    receiver: Option<tokio::sync::mpsc::Receiver<E>>,
    clock: Arc<dyn Clock>,
    deadline: BoxFuture<'static, ()>,
    idle: Option<Duration>,
    /// When the idle time is over, unless an event comes before.
    idle_end: Option<rda_base::time::Mono>,
    left: usize,
    overflowed: Arc<std::sync::atomic::AtomicBool>,
}

impl<E> CollectStream<E> {
    /// The next matching event, or `None` once the collection reached its
    /// maximum, its timeout or an idle gap, or overflowed; later calls
    /// give `None` too.
    ///
    /// The [`idle`](Collect::idle) time starts again when this gives an
    /// event, not when it is called, so it also runs out in a `select!`
    /// that calls `next` again and again. What the handler does between two
    /// calls counts. An event that came meanwhile is given all the same,
    /// even when the time is over by then.
    pub async fn next(&mut self) -> Option<E> {
        let clock = &self.clock;
        let idle_end = self.idle_end;
        let receiver = self.receiver.as_mut()?;
        let idle = async {
            match idle_end {
                Some(end) => clock.sleep_until(end).await,
                None => std::future::pending().await,
            }
        };
        let deadline = &mut self.deadline;
        let event = crate::waiting::waiting(async {
            tokio::select! {
                // An event already held wins over a timer that fired at
                // the same time.
                biased;
                event = receiver.recv() => event,
                () = deadline => None,
                () = idle => None,
            }
        })
        .await;
        match event {
            Some(_) => {
                let now = self.clock.mono();
                self.idle_end = self.idle.map(|idle| now.saturating_add(idle));
                self.left -= 1;
                if self.left == 0 {
                    self.finish();
                }
            }
            None => self.finish(),
        }
        event
    }

    /// Whether the collection ended because more than
    /// [`COLLECT_CAPACITY`] events were waiting to be taken: the
    /// collector did not keep up, and events after that were not
    /// collected.
    pub fn overflowed(&self) -> bool {
        self.overflowed.load(Ordering::Relaxed)
    }

    /// Ends the collection: drops the receiver, so the wait is removed
    /// and buffers nothing more.
    fn finish(&mut self) {
        self.receiver = None;
    }
}

impl<E> fmt::Debug for CollectStream<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CollectStream")
            .field("left", &self.left)
            .field("ended", &self.receiver.is_none())
            .field("overflowed", &self.overflowed())
            .finish_non_exhaustive()
    }
}

/// Starts waiting for the first `E` that `filter` accepts. Registered at
/// once, so an event arriving before the `.await` is not missed.
pub(crate) fn wait_for<E, F>(states: &States, filter: F) -> WaitFor<E>
where
    E: Event,
    F: Fn(&E) -> bool + Send + 'static,
{
    let registered = states.get::<EventWaiters>().and_then(|waiters| {
        waiters.check_delivered::<E>("wait_for")?;
        Ok((waiters.register(filter)?, Arc::clone(&waiters.clock)))
    });
    WaitFor {
        registered,
        timeout: DEFAULT_WAIT,
    }
}

/// A wait for one event: see [`EventCtx::wait_for`].
#[must_use = "a wait does nothing until it is awaited"]
pub struct WaitFor<E> {
    registered: Result<(tokio::sync::oneshot::Receiver<E>, Arc<dyn Clock>)>,
    timeout: Duration,
}

impl<E> WaitFor<E> {
    /// How long to wait; default [`DEFAULT_WAIT`]. In the handler of an
    /// interaction the wait ends shortly before the handler's own time limit
    /// (14 minutes by default); a task started with `ctx.spawn` can wait longer.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// A wait that fails with `error` when awaited.
    pub(crate) fn failed(error: Error) -> Self {
        Self {
            registered: Err(error),
            timeout: DEFAULT_WAIT,
        }
    }
}

impl<E> fmt::Debug for WaitFor<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitFor")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl<E: Send + 'static> std::future::IntoFuture for WaitFor<E> {
    type Output = Result<Option<E>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// The event, or `None` when the timeout passes first (not an error).
    ///
    /// # Errors
    ///
    /// Outside a gateway client, when too many waits are open, or when the
    /// client does not ask for the intents the event needs.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let (receiver, clock) = self.registered?;
            let timeout = crate::waiting::capped(self.timeout);
            crate::waiting::waiting(async {
                tokio::select! {
                    // After a busy moment both may be ready.
                    biased;
                    event = receiver => Ok(event.ok()),
                    () = clock.sleep(timeout) => Ok(None),
                }
            })
            .await
        })
    }
}

/// Ends the waits for clicks on the messages `payload` says are deleted.
fn end_waits_on_deleted(
    payload: &Payload,
    components: &rda_gateway::waiter::Registry<crate::interaction::IncomingInteraction>,
) {
    use rda_gateway::waiter::{EndReason, WaitKey};
    let end = |message| components.end_waiters(&WaitKey::Message(message), EndReason::Deleted);
    match payload {
        Payload::Event(DispatchEvent::MessageDelete(deleted)) => {
            end(deleted.id);
        }
        Payload::Event(DispatchEvent::MessageDeleteBulk(deleted)) => {
            for message in &deleted.ids {
                end(*message);
            }
        }
        _ => {}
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_reply_flags_with_a_condition_match_the_plain_ones() {
        let reply = || MessageReply {
            http: None,
            outgoing: None,
            channel_id: rda_model::id::ChannelId::new(1).unwrap(),
            message_id: rda_model::id::MessageId::new(2).unwrap(),
            reply: Reply::new(),
            ping_reply: false,
        };
        assert!(reply().ping_reply_if(true).ping_reply);
        assert!(!reply().ping_reply().ping_reply_if(false).ping_reply);
        assert_eq!(reply().tts_if(true).reply, Reply::new().tts());
        assert_eq!(reply().tts().tts_if(false).reply, Reply::new());
    }

    #[test]
    fn events_bring_their_intents_and_match_only_their_dispatch() {
        assert!(intents_of::<GuildMemberAdd>().contains(Intents::GUILD_MEMBERS));
        assert!(intents_of::<PresenceUpdate>().contains(Intents::GUILD_PRESENCES));
        assert!(intents_of::<AnyEvent>().is_empty());
        let deleted = DispatchEvent::GuildDelete(Box::new(
            rda_model::json::FromJson::from_json(
                &mut br#"{"id": "1", "unavailable": true}"#.to_vec(),
            )
            .unwrap(),
        ));
        let delete = GuildDelete::from_dispatch(&deleted).unwrap();
        assert!(delete.is_unavailable() && !delete.is_removed());
        assert!(delete.old.is_none(), "filled from the cache only");
        assert!(GuildCreate::from_dispatch(&deleted).is_none());
        assert_eq!(
            AnyEvent::from_dispatch(&deleted).unwrap().kind(),
            EventKind::GuildDelete
        );
    }

    #[test]
    fn a_parse_error_names_its_event_sequence_number_and_guild() {
        let payload = rda_gateway::pipeline::process::parse(bytes::Bytes::from_static(
            br#"{"op":0,"s":42,"t":"CHANNEL_UPDATE","d":{"id":"9","guild_id":"5","type":"x"}}"#,
        ));
        let failed = EventParseError::from_payload(&payload).unwrap();
        assert_eq!(failed.kind(), EventKind::ChannelUpdate);
        assert_eq!(failed.seq(), Some(42));
        assert_eq!(failed.guild_id().map(|id| id.get()), Some(5));
    }

    #[test]
    fn an_oversized_notice_becomes_an_oversized_event_and_nothing_else() {
        use rda_gateway::shard::task::OversizedMessage;

        let guild = rda_model::id::GuildId::new(7);
        let dropped = Payload::Lifecycle(Lifecycle::Oversized(OversizedMessage::new(
            Some(EventKind::GuildCreate),
            guild,
            40 << 20,
        )));
        let event = OversizedEvent::from_payload(&dropped).unwrap();
        assert_eq!(event.kind(), Some(EventKind::GuildCreate));
        assert_eq!(event.name(), Some("GUILD_CREATE"));
        assert_eq!(event.guild_id(), guild);
        assert_eq!(event.bytes(), 40 << 20);
        assert!(EventParseError::from_payload(&dropped).is_none());
        let unread = Payload::Lifecycle(Lifecycle::Oversized(OversizedMessage::new(
            None,
            None,
            1 << 30,
        )));
        let event = OversizedEvent::from_payload(&unread).unwrap();
        assert_eq!(
            (event.kind(), event.name(), event.guild_id()),
            (None, None, None)
        );
        let other = Payload::Lifecycle(Lifecycle::disconnected(None, true));
        assert!(OversizedEvent::from_payload(&other).is_none());
    }

    #[cfg(feature = "cache")]
    #[test]
    fn delete_events_take_only_their_own_old_value() {
        let dispatch = |kind, json: &str| {
            DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
        };
        let role = dispatch(
            EventKind::GuildRoleDelete,
            r#"{"guild_id":"1","role_id":"2"}"#,
        );
        let thread = dispatch(
            EventKind::ThreadCreate,
            r#"{"id":"3","guild_id":"1","type":11,"name":"t","parent_id":"4","owner_id":"1","message_count":0,"member_count":1,"flags":0,"total_message_sent":0,"thread_metadata":{"archived":false,"auto_archive_duration":60,"locked":false}}"#,
        );
        let DispatchEvent::ThreadCreate(thread) = thread else {
            unreachable!()
        };
        let old = rda_cache::OldValue::Thread(Arc::new(rda_model::channel::Thread::from(&*thread)));
        let event = GuildRoleDelete::from_dispatch(&role)
            .unwrap()
            .with_old(&old);
        assert!(event.old.is_none(), "a value of another kind is ignored");
        let bulk = dispatch(
            EventKind::MessageDeleteBulk,
            r#"{"ids":["5","6"],"channel_id":"4"}"#,
        );
        let event = MessageDeleteBulk::from_dispatch(&bulk).unwrap();
        assert!(event.old.is_empty());
        assert_eq!(event.ids.len(), 2);
    }

    /// A REST client for tests that never sends anything.
    fn test_http() -> Http {
        let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
        let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
        let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
            .build(&runtime, Arc::new(clock))
            .unwrap();
        http
    }

    fn guild_delete(shard: u32, seq: u64) -> Envelope {
        let frame = format!(
            r#"{{"op":0,"s":{seq},"t":"GUILD_DELETE","d":{{"id":"1","unavailable":true}}}}"#
        );
        let mut envelope = Envelope::new(
            shard,
            rda_base::time::Mono::from_nanos(seq),
            rda_gateway::pipeline::process::parse(bytes::Bytes::from(frame)),
        );
        envelope.seq = Some(seq);
        envelope
    }

    /// Hands the first `full` envelopes back, then takes everything.
    struct FullAtFirst(std::sync::atomic::AtomicUsize);

    impl rda_gateway::dispatch::Dispatch for FullAtFirst {
        fn try_dispatch(
            &self,
            envelope: Envelope,
        ) -> std::result::Result<(), rda_gateway::dispatch::Overflow> {
            let left = self.0.load(Ordering::Relaxed);
            if left == 0 {
                return Ok(());
            }
            self.0.store(left - 1, Ordering::Relaxed);
            Err(rda_gateway::dispatch::Overflow(envelope))
        }

        fn abandon_heaviest_key(&self) -> usize {
            0
        }
    }

    fn received<E>(receiver: &mut tokio::sync::mpsc::UnboundedReceiver<E>) -> usize {
        std::iter::from_fn(|| receiver.try_recv().ok()).count()
    }

    #[tokio::test]
    async fn an_envelope_the_executor_hands_back_reaches_the_waits_once() {
        use rda_gateway::dispatch::Dispatch;

        let clock: Arc<dyn Clock> = Arc::new(rda_rt::test::TestClock::new(
            rda_base::time::Wall::from_unix_millis(0),
        ));
        let mut states = States::default();
        states.insert(EventWaiters::new(Arc::clone(&clock)));
        let waiters: State<EventWaiters> = states.get().unwrap();
        let mut events = waiters.register_many(|_: &AnyEvent| true).unwrap();
        let dispatch = WaitingDispatch {
            own: OwnMessages {
                included: false,
                bot: Arc::default(),
                application: Arc::default(),
            },
            waiters,
            components: rda_gateway::waiter::Registry::new(clock),
            http: test_http(),
            outgoing: Chain::default(),
            executor: Arc::new(FullAtFirst(std::sync::atomic::AtomicUsize::new(2))),
        };

        let mut envelope = guild_delete(0, 1);
        for _ in 0..2 {
            let Err(rda_gateway::dispatch::Overflow(back)) = dispatch.try_dispatch(envelope) else {
                panic!("the executor is full");
            };
            envelope = back;
        }
        assert!(dispatch.try_dispatch(envelope).is_ok());
        assert_eq!(received(&mut events), 1, "three offers, one event");

        // The next envelopes are new events again.
        assert!(dispatch.try_dispatch(guild_delete(0, 2)).is_ok());
        assert!(dispatch.try_dispatch(guild_delete(1, 2)).is_ok());
        assert_eq!(received(&mut events), 2);
    }

    #[tokio::test]
    async fn a_panicking_wait_filter_ends_only_its_own_wait() {
        let clock: Arc<dyn Clock> = Arc::new(rda_rt::test::TestClock::new(
            rda_base::time::Wall::from_unix_millis(0),
        ));
        let waiters = EventWaiters::new(clock);
        let http = test_http();
        let outgoing = Chain::default();
        let mut broken = waiters
            .register_many(|_: &AnyEvent| -> bool { panic!("filter bug") })
            .unwrap();
        let mut events = waiters.register_many(|_: &AnyEvent| true).unwrap();

        waiters.feed(&guild_delete(0, 1), false, &http, &outgoing);
        waiters.feed(&guild_delete(0, 2), false, &http, &outgoing);
        assert_eq!(received(&mut events), 2, "later events still arrive");
        assert_eq!(received(&mut broken), 0);
        assert!(
            matches!(
                broken.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Disconnected)
            ),
            "the panicking wait was removed"
        );
        assert_eq!(waiters.waiters.lock().unwrap().len(), 1);
    }

    /// Where the payload of an event is in memory.
    fn address<T>(payload: &T) -> usize {
        std::ptr::from_ref(payload).addr()
    }

    #[tokio::test]
    async fn everybody_who_takes_an_event_shares_one_copy() {
        let (states, _clock) = waiting_states();
        let waiters = states.get::<EventWaiters>().unwrap();
        let mut wait = waiters.register_many(|_: &GuildDelete| true).unwrap();
        let mut whole = waiters.register_many(|_: &AnyEvent| true).unwrap();
        // The events are kept until the end: a copy that is freed could
        // leave its address to the next one.
        let seen: Arc<std::sync::Mutex<(Vec<GuildDelete>, Vec<AnyEvent>)>> = Arc::default();
        let mut handlers = Handlers::default();
        for _ in 0..2 {
            let seen = Arc::clone(&seen);
            handlers.add(move |event: GuildDelete| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock().unwrap().0.push(event);
                    Ok(())
                }
            });
        }
        let any = Arc::clone(&seen);
        handlers.add(move |event: AnyEvent| {
            let any = Arc::clone(&any);
            async move {
                any.lock().unwrap().1.push(event);
                Ok(())
            }
        });
        let (http, outgoing) = (test_http(), Chain::default());
        let dispatcher = Dispatcher::new(
            handlers,
            states.clone(),
            false,
            Chain::default(),
            Chain::default(),
        )
        .with_http(http.clone());
        let mut stream = dispatcher.subscribe::<GuildDelete>();

        let envelope = guild_delete(0, 1);
        waiters.feed(&envelope, false, &http, &outgoing);
        dispatcher.handle(envelope).await;

        let (mut events, mut dispatches) = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!((events.len(), dispatches.len()), (2, 1));
        events.push(wait.try_recv().unwrap());
        events.push(stream.next().await.unwrap());
        dispatches.push(whole.try_recv().unwrap());
        let first = address(events[0].payload());
        assert!(events.iter().all(|event| address(event.payload()) == first));
        assert_eq!(address(&*dispatches[0]), address(&*dispatches[1]));
        // Nothing but the events holds it, so the last one can take it out.
        let last = events.pop().unwrap();
        drop(events);
        assert!(Arc::try_unwrap(last.into_payload()).is_ok());
    }

    #[tokio::test]
    async fn an_event_is_offered_only_to_waits_that_can_take_it() {
        let (states, _clock) = waiting_states();
        let waiters = states.get::<EventWaiters>().unwrap();
        let _own = waiters.register_many(|_: &GuildDelete| true).unwrap();
        let _any = waiters.register_many(|_: &AnyEvent| true).unwrap();
        let _message = waiters.register_many(|_: &MessageCreate| true).unwrap();
        let _unknown = waiters.register_many(|_: &UnknownEvent| true).unwrap();
        let _hidden = waiters.register_many(|_: &ChannelHidden| true).unwrap();
        let list = waiters.waiters.lock().unwrap();
        assert_eq!(list.for_payload(&guild_delete(0, 1).payload).len(), 2);
        let unknown = rda_gateway::pipeline::process::parse(bytes::Bytes::from_static(
            br#"{"op":0,"s":1,"t":"SOMETHING_NEW","d":{}}"#,
        ));
        assert_eq!(list.for_payload(&unknown).len(), 2);
    }

    #[tokio::test]
    async fn waits_nobody_waits_for_go_without_an_event_of_their_kind() {
        let (states, _clock) = waiting_states();
        let waiters = states.get::<EventWaiters>().unwrap();
        let (http, outgoing) = (test_http(), Chain::default());
        let kept = waiters.register_many(|_: &MessageCreate| true).unwrap();
        for _ in 1..MAX_WAITERS {
            drop(waiters.register_many(|_: &MessageCreate| true).unwrap());
        }
        assert_eq!(open_waits(&states), MAX_WAITERS);
        let another = waiters.register_many(|_: &MessageCreate| true);
        assert!(another.is_ok(), "the list is full of waits that ended");
        assert_eq!(open_waits(&states), 2);
        drop(another);
        for seq in 0..u64::from(PRUNE_EVERY) {
            waiters.feed(&guild_delete(0, seq), false, &http, &outgoing);
        }
        assert_eq!(open_waits(&states), 1);
        drop(kept);
        assert_eq!(waiters.counts(), (0, 0));
    }

    /// Counts the timers it makes.
    struct CountingClock {
        clock: rda_rt::test::TestClock,
        timers: std::sync::atomic::AtomicUsize,
    }

    impl Clock for CountingClock {
        fn mono(&self) -> rda_base::time::Mono {
            self.clock.mono()
        }
        fn wall(&self) -> rda_base::time::Wall {
            self.clock.wall()
        }
        fn boot(&self) -> rda_base::time::Boot {
            self.clock.boot()
        }
        fn sleep_until(&self, deadline: rda_base::time::Mono) -> rda_base::time::Sleep {
            self.timers.fetch_add(1, Ordering::Relaxed);
            self.clock.sleep_until(deadline)
        }
        fn epoch(&self) -> rda_base::time::ClockEpoch {
            self.clock.epoch()
        }
        fn subscribe_jumps(&self) -> rda_base::time::ClockJumps {
            self.clock.subscribe_jumps()
        }
    }

    #[tokio::test]
    async fn a_handler_that_ends_at_once_needs_no_timer() {
        use rda_gateway::dispatch::Dispatch as _;

        let clock = Arc::new(CountingClock {
            clock: rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0)),
            timers: std::sync::atomic::AtomicUsize::new(0),
        });
        let ran = Arc::new(tokio::sync::Semaphore::new(0));
        let mut handlers = Handlers::default();
        let counter = Arc::clone(&ran);
        handlers.add(move |_: GuildDelete| {
            let counter = Arc::clone(&counter);
            async move {
                counter.add_permits(1);
                Ok(())
            }
        });
        let tracker = rda_rt::tokio::TaskTracker::new();
        let dispatcher = Dispatcher::new(
            handlers,
            waiting_states().0,
            false,
            Chain::default(),
            Chain::default(),
        )
        .with_http(test_http())
        .with_limits(Limits {
            clock: Arc::clone(&clock) as Arc<dyn Clock>,
            tracker: tracker.clone(),
            limit: rda_base::time::secs(60),
        });
        let executor = crate::executor::Executor::new(
            dispatcher,
            Arc::clone(&clock) as Arc<dyn Clock>,
            tracker,
            crate::executor::ExecutorConfig::default(),
        );
        assert!(executor.try_dispatch(guild_delete(0, 1)).is_ok());
        ran.acquire().await.unwrap().forget();
        assert_eq!(clock.timers.load(Ordering::Relaxed), 0);
    }

    /// Shared values with the waits of a test clock.
    fn waiting_states() -> (States, rda_rt::test::TestClock) {
        let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
        let mut states = States::default();
        states.insert(EventWaiters::new(Arc::new(clock.clone())));
        (states, clock)
    }

    #[tokio::test(start_paused = true)]
    async fn waits_for_events_the_intents_never_deliver_fail_at_once() {
        let (states, _clock) = waiting_states();
        let waiters = states.get::<EventWaiters>().unwrap();
        // Before the client's intents are known, nothing is refused.
        assert_eq!(
            undelivered::<MessageCreate>(Intents::GUILDS),
            Some(intents_of::<MessageCreate>())
        );
        let early = wait_for(&states, |_: &MessageCreate| true);
        assert!(early.registered.is_ok());
        drop(early);
        let open = open_waits(&states);

        waiters.set_intents(Intents::GUILDS | Intents::DIRECT_MESSAGES);
        let error = wait_for(&states, |_: &GuildMemberAdd| true)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("`wait_for` for `GuildMemberAdd`"), "{error}");
        assert!(error.contains("GUILD_MEMBERS"), "{error}");
        let error = collect(&states, |_: &ReactionAdd| true)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("GUILD_MESSAGE_REACTIONS or DIRECT_MESSAGE_REACTIONS"),
            "{error}"
        );
        assert_eq!(open_waits(&states), open, "nothing was registered");

        // One of several intents is enough, and some events need none.
        assert!(
            wait_for(&states, |_: &MessageCreate| true)
                .registered
                .is_ok()
        );
        assert!(
            wait_for(&states, |_: &ChannelCreate| true)
                .registered
                .is_ok()
        );
        assert!(wait_for(&states, |_: &AnyEvent| true).registered.is_ok());
        assert!(
            wait_for(&states, |_: &EntitlementCreate| true)
                .registered
                .is_ok()
        );
    }

    fn open_waits(states: &States) -> usize {
        states
            .get::<EventWaiters>()
            .unwrap()
            .waiters
            .lock()
            .unwrap()
            .len()
    }

    #[tokio::test(start_paused = true)]
    async fn a_collection_lets_go_of_its_wait_when_it_ends() {
        let (states, _clock) = waiting_states();
        let waiters = states.get::<EventWaiters>().unwrap();
        let (http, outgoing) = (test_http(), Chain::default());
        let mut stream = collect(&states, |_: &AnyEvent| true)
            .max(1)
            .stream()
            .unwrap();
        waiters.feed(&guild_delete(0, 1), false, &http, &outgoing);
        assert!(stream.next().await.is_some());
        assert!(stream.next().await.is_none(), "ended after one event");
        // The next event finds the wait's receiver gone and removes it,
        // instead of buffering events nobody takes.
        waiters.feed(&guild_delete(0, 2), false, &http, &outgoing);
        assert_eq!(open_waits(&states), 0);
        drop(stream);
    }

    #[tokio::test(start_paused = true)]
    async fn a_collection_that_overflows_ends_after_the_held_events() {
        let (states, _clock) = waiting_states();
        let waiters = states.get::<EventWaiters>().unwrap();
        let (http, outgoing) = (test_http(), Chain::default());
        let mut stream = collect(&states, |_: &AnyEvent| true).stream().unwrap();
        for seq in 0..=COLLECT_CAPACITY as u64 {
            waiters.feed(&guild_delete(0, seq), false, &http, &outgoing);
        }
        assert_eq!(open_waits(&states), 0, "the full collection ended");
        let mut taken = 0;
        while stream.next().await.is_some() {
            taken += 1;
        }
        assert_eq!(taken, COLLECT_CAPACITY);
        assert!(stream.overflowed());
    }

    #[tokio::test(start_paused = true)]
    async fn a_collection_times_out_counting_from_its_start() {
        let (states, clock) = waiting_states();
        let collection = collect(&states, |_: &AnyEvent| true).timeout(Duration::from_secs(10));
        clock.advance(Duration::from_secs(10)).await;
        let started = clock.mono();
        let events = collection.await.unwrap();
        assert!(events.is_empty());
        assert_eq!(clock.mono(), started, "no further wait at the `.await`");
    }

    #[tokio::test(start_paused = true)]
    async fn the_idle_time_of_a_collection_runs_on_in_a_select_loop() {
        let (states, clock) = waiting_states();
        let waiters = states.get::<EventWaiters>().unwrap();
        let (http, outgoing) = (test_http(), Chain::default());
        let mut stream = collect(&states, |_: &AnyEvent| true)
            .idle(Duration::from_secs(10))
            .stream()
            .unwrap();
        let started = clock.mono();
        let (mut events, mut ticks) = (0, 0);
        loop {
            tokio::select! {
                biased;
                event = stream.next() => match event {
                    Some(_) => events += 1,
                    None => break,
                },
                () = clock.sleep(Duration::from_secs(4)) => {
                    ticks += 1;
                    assert!(ticks < 10, "the idle time never runs out");
                    if ticks == 2 {
                        waiters.feed(&guild_delete(0, 1), false, &http, &outgoing);
                    }
                }
            }
        }
        // The event came after 8 seconds.
        assert_eq!((events, ticks), (1, 4));
        let took = clock.mono().saturating_duration_since(started);
        assert_eq!(took.as_secs(), 18);
    }

    #[tokio::test(start_paused = true)]
    async fn an_event_that_came_while_the_handler_was_busy_is_given() {
        let (states, clock) = waiting_states();
        let waiters = states.get::<EventWaiters>().unwrap();
        let (http, outgoing) = (test_http(), Chain::default());
        let mut stream = collect(&states, |_: &AnyEvent| true)
            .idle(Duration::from_secs(10))
            .stream()
            .unwrap();
        clock.advance(Duration::from_secs(12)).await;
        waiters.feed(&guild_delete(0, 1), false, &http, &outgoing);
        clock.advance(Duration::from_secs(3)).await;
        assert!(stream.next().await.is_some(), "the idle time is over");
        let given = clock.mono();
        assert!(stream.next().await.is_none());
        let waited = clock.mono().saturating_duration_since(given);
        assert_eq!(waited.as_secs(), 10, "counted from the event");

        let mut stream = collect(&states, |_: &AnyEvent| true)
            .idle(Duration::from_secs(10))
            .stream()
            .unwrap();
        clock.advance(Duration::from_secs(12)).await;
        let called = clock.mono();
        assert!(stream.next().await.is_none());
        assert_eq!(clock.mono(), called, "nothing came, and the time is over");
    }

    #[cfg(feature = "cache")]
    #[tokio::test]
    async fn the_event_context_reads_member_models() {
        use rda_cache::{Cache, CacheModel, CachePolicy, CachedMember, MemberPolicy};
        use rda_model::id::{GuildId, UserId};

        struct MemberId(UserId);
        impl CacheModel<CachedMember> for MemberId {
            fn from_full(member: &CachedMember) -> Self {
                Self(member.user_id)
            }
        }

        let cache = Cache::with_policy(
            CachePolicy::default().member_model::<MemberId>(MemberPolicy::all()),
        );
        let dispatch = |kind, json: &str| {
            DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
        };
        cache.apply(&dispatch(
            EventKind::GuildCreate,
            r#"{"id":"1","unavailable":true}"#,
        ));
        cache.apply(&dispatch(
            EventKind::GuildMemberAdd,
            r#"{"guild_id":"1","roles":[],"user":{"id":"5","username":"u","discriminator":"0","global_name":null,"avatar":null},"nick":null,"avatar":null,"premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,"deaf":false,"mute":false,"flags":0}"#,
        ));
        let mut states = States::default();
        states.insert(Arc::new(cache));
        let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
        let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
        let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
            .build(&runtime, Arc::new(clock))
            .unwrap();
        let ctx = EventCtx {
            own_message: false,
            http,
            states,
            shard: 0,
            outgoing: Chain::default(),
            bot: None,
            application: None,
            event: audit::EventMark {
                shard: 0,
                seq: None,
                received_at: rda_base::time::Mono::ZERO,
            },
            replay: false,
            dedup: None,
        };
        let (guild, user) = (GuildId::new(1).unwrap(), UserId::new(5).unwrap());
        let model = ctx.member_model::<MemberId>(guild, user).unwrap();
        assert_eq!(model.0, user);
        assert!(
            ctx.member_model::<MemberId>(guild, UserId::new(6).unwrap())
                .is_none()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn the_event_context_reads_guild_settings_from_the_store() {
        use crate::config::ConfigSection;

        #[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
        struct Greeting {
            text: String,
        }

        impl ConfigSection for Greeting {
            const NAME: &'static str = "greeting";
        }

        let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
        let ctx = |states| EventCtx {
            own_message: false,
            http: test_http(),
            states,
            shard: 0,
            outgoing: Chain::default(),
            bot: None,
            application: None,
            event: audit::EventMark {
                shard: 0,
                seq: None,
                received_at: rda_base::time::Mono::ZERO,
            },
            replay: false,
            dedup: None,
        };
        let guild = rda_model::id::GuildId::new(1).unwrap();
        let error = ctx(States::default())
            .guild_config::<Greeting>(guild)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("ClientBuilder::store"), "{error}");

        let mut states = States::default();
        states.insert(crate::store::Store::in_memory_with_clock(Arc::new(clock)));
        let ctx = ctx(states);
        let mut greeting = ctx.guild_config::<Greeting>(guild).await.unwrap();
        assert_eq!(
            greeting.text, "",
            "a guild without settings gets the default"
        );
        greeting
            .update(|greeting| greeting.text = "Hallo".to_owned())
            .await
            .unwrap();
        let read = ctx.guild_config::<Greeting>(guild).await.unwrap();
        assert_eq!((read.guild(), read.text.as_str()), (guild, "Hallo"));
        let other = ctx
            .guild_config::<Greeting>(rda_model::id::GuildId::new(2).unwrap())
            .await;
        assert_eq!(other.unwrap().text, "");
    }
}
