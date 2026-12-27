//! The state of the bot's connections as events: shards that connect,
//! resume, disconnect or lose their session, and the moment every shard is
//! ready.

use rda_gateway::dispatch::{Envelope, Lifecycle, Payload};
use rda_model::gateway::{DispatchEvent, EventKind, GatewayCloseCode};

use super::{Event, EventImpl};

/// The name event errors report for `notice`; `None` for a notice no
/// handler takes.
pub(super) fn notice_name(notice: &Lifecycle) -> Option<&'static str> {
    match notice {
        Lifecycle::Disconnected { .. } => Some("SHARD_DISCONNECTED"),
        Lifecycle::SessionInvalidated => Some("SESSION_INVALIDATED"),
        Lifecycle::AllShardsReady { .. } => Some("ALL_SHARDS_READY"),
        Lifecycle::GuildLeft { .. } => Some("GUILD_LEFT"),
        _ => None,
    }
}

/// Makes `$name` an event read from `$envelope` by `$read`.
macro_rules! shard_event {
    ($name:ident, $envelope:ident => $read:expr) => {
        impl Event for $name {
            const KINDS: &'static [EventKind] = &[];

            fn from_dispatch(_: &DispatchEvent) -> Option<Self> {
                None
            }
        }

        impl EventImpl for $name {
            const DISPATCH: bool = false;

            fn from_envelope($envelope: &Envelope) -> Option<Self> {
                $read
            }
        }
    };
}

/// A shard connected and started a new session: Discord sent `READY`.
///
/// It comes for each shard at start-up, and again whenever a shard had to
/// start over instead of resuming. The shard's servers arrive after it, so
/// the cache is still filling up; wait for [`AllShardsReady`] to work with
/// all servers. [`Ready`](super::Ready) is the same moment with Discord's
/// data; this event is for code that only follows the connection.
///
/// Its handlers run before those of [`Ready`](super::Ready), one shard
/// event after the other, and never hold up a connection. When Discord
/// makes a running bot use more shards, the shards that take over connect
/// next to the old ones and may not be announced.
///
/// Behind the gateway proxy it reaches one worker of the group, because the
/// proxy forwards Discord's own events.
///
/// # Examples
///
/// ```
/// use rda::prelude::*;
///
/// # fn build(builder: ClientBuilder) -> ClientBuilder {
/// builder.on(async |connected: ShardConnected| {
///     println!("shard {} is online", connected.shard);
///     Ok(())
/// })
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ShardConnected {
    /// The shard's number.
    pub shard: u32,
}

shard_event!(ShardConnected, envelope => match &envelope.payload {
    Payload::Event(DispatchEvent::Ready(_)) => Some(Self { shard: envelope.shard }),
    // The session started even if RDA could not read all of its READY.
    Payload::ParseError(failed) if failed.kind == EventKind::Ready => Some(Self { shard: envelope.shard }),
    _ => None,
});

/// A shard is back after its connection was lost, on the same session:
/// Discord sent `RESUMED`, after every event the shard missed meanwhile.
/// Nothing was lost, and the cache is up to date.
///
/// It also comes at start-up, in place of [`ShardConnected`], when the bot
/// continues the session of an earlier process (see `rda::persist`).
///
/// Behind the gateway proxy it reaches one worker of the group, like
/// [`ShardConnected`].
// discord: developers/events/gateway-events.mdx, "Resumed".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ShardResumed {
    /// The shard's number.
    pub shard: u32,
}

shard_event!(ShardResumed, envelope => match &envelope.payload {
    Payload::Event(DispatchEvent::Resumed) => Some(Self { shard: envelope.shard }),
    _ => None,
});

/// A shard lost its connection.
///
/// This is normal: Discord asks every connection to reconnect from time to
/// time, and the shard is back within seconds, without your help. Either
/// [`ShardResumed`] follows, or [`SessionInvalidated`] and then
/// [`ShardConnected`]. Use the event for logs and status pages, not to
/// reconnect.
///
/// It comes once for each connection that was up, however many attempts
/// the shard needs to come back. A shard that gives up for good sends it
/// with [`will_reconnect`](Self::will_reconnect) `false`, even if it was
/// offline already; the client then stops with an error (or, when Discord
/// demands more shards, replaces its shards if it may), so a handler may
/// not get to run any more: read the error of
/// [`Client::run`](crate::client::Client::run) for that case.
///
/// A client that shuts down does not send it (use
/// [`Shutdown`](super::Shutdown)), and neither does a worker behind the
/// gateway proxy, whose connections the proxy holds.
///
/// # Examples
///
/// ```
/// use rda::prelude::*;
///
/// # fn build(builder: ClientBuilder) -> ClientBuilder {
/// builder.on(async |lost: ShardDisconnected| {
///     println!("shard {} is offline (code {:?})", lost.shard, lost.code);
///     Ok(())
/// })
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ShardDisconnected {
    /// The shard's number.
    pub shard: u32,
    /// Discord's close code, if it sent one; `None` when the connection
    /// broke or the shard closed it, as Discord asks it to with a
    /// reconnect request.
    pub code: Option<u16>,
    /// Whether the shard tries to come back. `false` only for a problem
    /// that connecting again cannot solve, such as an invalid token.
    pub will_reconnect: bool,
}

shard_event!(ShardDisconnected, envelope => match &envelope.payload {
    Payload::Lifecycle(Lifecycle::Disconnected { code, will_reconnect }) => Some(Self {
        shard: envelope.shard,
        code: *code,
        will_reconnect: *will_reconnect,
    }),
    _ => None,
});

/// A shard's session ended and cannot be resumed: the shard starts a new
/// one, and what happened on Discord since the connection was lost never
/// reaches the bot.
///
/// It comes after the [`ShardDisconnected`] of the lost connection, and
/// [`ShardConnected`] follows once the new session runs. The cache repairs
/// itself, since every server arrives again; missed messages, reactions and
/// button clicks do not. A bot that counts or mirrors such events can note
/// the gap here and fetch what it needs over REST.
///
/// It also comes at start-up when Discord no longer knows the session the
/// bot saved at the last shutdown (see `rda::persist`). It does not come to
/// a worker behind the gateway proxy.
///
/// # Examples
///
/// ```
/// use rda::prelude::*;
///
/// # fn build(builder: ClientBuilder) -> ClientBuilder {
/// builder.on(async |lost: SessionInvalidated| {
///     println!("shard {} missed events; checking the open polls", lost.shard);
///     Ok(())
/// })
/// # }
/// ```
// discord: developers/events/gateway-events.mdx, "Invalid Session" (`d` is
// false: the session is not resumable).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SessionInvalidated {
    /// The shard's number.
    pub shard: u32,
}

shard_event!(SessionInvalidated, envelope => match &envelope.payload {
    Payload::Lifecycle(Lifecycle::SessionInvalidated) => Some(Self { shard: envelope.shard }),
    _ => None,
});

/// The bot is fully started: every shard of this process connected, and
/// with the `GUILDS` intent its servers arrived, so the cache is complete.
/// The place for work that needs all servers.
///
/// It comes **once per run** of the client. A shard that reconnects later
/// does not send it again, and one that drops out again while the others
/// still start does not hold it back. A server that Discord does not send
/// (an outage) is waited for 15 seconds at most.
///
/// With several processes each one sends it for its own shards. A worker
/// behind the gateway proxy runs no shards and never sends it.
///
/// # Examples
///
/// ```
/// use rda::prelude::*;
///
/// # fn build(builder: ClientBuilder) -> ClientBuilder {
/// builder.on(async |ready: AllShardsReady| {
///     println!("online with {} shards", ready.shards);
///     Ok(())
/// })
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AllShardsReady {
    /// How many shards this process runs.
    pub shards: u32,
}

shard_event!(AllShardsReady, envelope => match envelope.payload {
    Payload::Lifecycle(Lifecycle::AllShardsReady { shards }) => Some(Self { shards }),
    _ => None,
});

impl ShardDisconnected {
    /// Why Discord closed the connection, from its [`code`](Self::code);
    /// `None` when it sent none.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::model::gateway::GatewayCloseCode;
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder.on(async |lost: ShardDisconnected| {
    ///     if lost.close_code() == Some(GatewayCloseCode::DisallowedIntents) {
    ///         println!("turn the privileged intents on in the Developer Portal");
    ///     }
    ///     Ok(())
    /// })
    /// # }
    /// ```
    pub fn close_code(&self) -> Option<GatewayCloseCode> {
        self.code.map(GatewayCloseCode::from_value)
    }
}

#[cfg(test)]
mod tests {
    use rda_base::time::Mono;

    use super::*;

    fn notice(shard: u32, notice: Lifecycle) -> Envelope {
        Envelope::new(shard, Mono::ZERO, Payload::Lifecycle(notice))
    }

    fn frame(shard: u32, frame: &'static [u8]) -> Envelope {
        let payload = rda_gateway::pipeline::process::parse(bytes::Bytes::from_static(frame));
        Envelope::new(shard, Mono::ZERO, payload)
    }

    fn read<E: Event>(envelope: &Envelope) -> Option<E> {
        E::from_envelope(envelope)
    }

    #[test]
    fn each_notice_becomes_only_its_own_event_with_its_shard() {
        let lost = notice(
            3,
            Lifecycle::Disconnected {
                code: Some(4009),
                will_reconnect: true,
            },
        );
        let event = ShardDisconnected {
            shard: 3,
            code: Some(4009),
            will_reconnect: true,
        };
        assert_eq!(read(&lost), Some(event));
        assert_eq!(read::<SessionInvalidated>(&lost), None);
        assert_eq!(read::<ShardConnected>(&lost), None);

        let invalid = notice(2, Lifecycle::SessionInvalidated);
        assert_eq!(read(&invalid), Some(SessionInvalidated { shard: 2 }));
        assert_eq!(read::<ShardDisconnected>(&invalid), None);

        let all = notice(0, Lifecycle::AllShardsReady { shards: 4 });
        assert_eq!(read(&all), Some(AllShardsReady { shards: 4 }));
        assert_eq!(read::<ShardConnected>(&all), None);
    }

    #[test]
    fn sessions_that_start_or_resume_are_read_from_their_dispatches() {
        let resumed = frame(1, br#"{"op":0,"s":9,"t":"RESUMED","d":{"_trace":[]}}"#);
        assert_eq!(read(&resumed), Some(ShardResumed { shard: 1 }));
        assert_eq!(read::<ShardConnected>(&resumed), None);

        // A READY RDA cannot read still means that the shard is connected.
        let unread = frame(5, br#"{"op":0,"s":1,"t":"READY","d":{"v":"?"}}"#);
        assert!(matches!(unread.payload, Payload::ParseError(_)));
        assert_eq!(read(&unread), Some(ShardConnected { shard: 5 }));
        assert_eq!(read::<ShardResumed>(&unread), None);
    }
}
