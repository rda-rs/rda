//! Events this version cannot name or read, and any event at all.

use std::ops::Deref;
use std::sync::Arc;

use rda_gateway::dispatch::{Lifecycle, Payload, Shared};
use rda_model::gateway::{DispatchEvent, EventKind};

use super::Event;
use super::sealed::EventImpl;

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
    /// REST unless `ClientBuilder::without_cache_refresh()` turned that off.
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
/// `ClientBuilder::without_cache_refresh()` turned that off; its voice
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

/// Every dispatch, for handlers that look at all of them. Asks for no
/// intents of its own: it sees what the other handlers' and the client's
/// intents bring.
///
/// It does not see the bot's own messages, unless the client
/// [includes them](crate::client::ClientBuilder::include_own_messages), nor
/// events RDA does not know or could not read.
#[derive(Clone, Debug)]
pub struct AnyEvent(pub(super) Arc<DispatchEvent>);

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
