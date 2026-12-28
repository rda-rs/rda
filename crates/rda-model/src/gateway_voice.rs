//! The seam between the main gateway and a voice backend.
//!
//! Joining a voice channel takes two parties that know nothing about each
//! other: the main gateway, which sends the bot's voice state (opcode 4) and
//! receives `VOICE_STATE_UPDATE` and `VOICE_SERVER_UPDATE`, and a voice
//! backend (a Lavalink client, or a local voice driver), which uses the
//! session ID, token and endpoint of those two events to connect to the
//! voice server.
//!
//! Two traits connect them without a dependency in either direction:
//!
//! - [`VoiceShardSender`] is implemented by whoever runs the shards (the
//!   `rda` client): the backend calls it to join, move or leave a channel.
//! - [`VoiceConnector`] is implemented by the backend: the shard runner
//!   forwards the voice events of the bot's own user to it, and tells it
//!   when a shard's session changed.
//!
//! The flow of a join: the backend calls
//! [`VoiceShardSender::update_voice_state`] with a channel; Discord answers
//! with a `VOICE_STATE_UPDATE` for the bot (its voice session ID) and a
//! `VOICE_SERVER_UPDATE` (token and endpoint), in either order; the runner
//! hands both to [`VoiceConnector`], which connects once it has both.
//!
//! # Examples
//!
//! A connector that only counts what it receives:
//!
//! ```
//! use std::sync::atomic::{AtomicUsize, Ordering};
//!
//! use rda_model::gateway::VoiceServerUpdate;
//! use rda_model::gateway::voice::{ShardSessionChange, VoiceConnector};
//! use rda_model::voice::VoiceState;
//!
//! #[derive(Default)]
//! struct Counting(AtomicUsize);
//!
//! impl VoiceConnector for Counting {
//!     fn on_voice_state(&self, _state: &VoiceState) {
//!         self.0.fetch_add(1, Ordering::Relaxed);
//!     }
//!     fn on_voice_server(&self, _server: &VoiceServerUpdate) {
//!         self.0.fetch_add(1, Ordering::Relaxed);
//!     }
//!     fn on_shard_session(&self, _shard: u32, _change: ShardSessionChange) {}
//! }
//! ```

use std::fmt;
use std::sync::Arc;

use rda_base::rt::{MaybeSend, MaybeSync};

use crate::gateway::VoiceServerUpdate;
use crate::id::{ChannelId, GuildId, UserId};
use crate::voice::VoiceState;

/// The bot's voice state in a guild (opcode 4, Update Voice State): joins,
/// moves to or leaves a voice channel.
///
/// Discord answers a join or move with a `VOICE_STATE_UPDATE` for the bot
/// and a `VOICE_SERVER_UPDATE`, which a voice backend needs to connect.
///
/// # Examples
///
/// ```
/// use rda_model::gateway::voice::VoiceStateRequest;
/// use rda_model::id::{ChannelId, GuildId};
///
/// let guild = GuildId::new(1).unwrap();
/// let channel = ChannelId::new(2).unwrap();
/// let join = VoiceStateRequest::join(guild, channel).self_deaf(true);
/// assert_eq!((join.channel_id, join.self_deaf), (Some(channel), true));
/// assert_eq!(VoiceStateRequest::leave(guild).channel_id, None);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct VoiceStateRequest {
    /// The guild.
    pub guild_id: GuildId,
    /// The channel to join, or `None` to leave.
    pub channel_id: Option<ChannelId>,
    /// Whether the bot shows as muted.
    pub self_mute: bool,
    /// Whether the bot shows as deafened.
    pub self_deaf: bool,
}

impl VoiceStateRequest {
    /// Joins the channel `channel_id` of `guild_id`, or moves there when the
    /// bot is already in another channel of the guild. Not muted or deafened.
    pub const fn join(guild_id: GuildId, channel_id: ChannelId) -> Self {
        Self::to(guild_id, Some(channel_id))
    }

    /// Leaves voice in `guild_id`.
    pub const fn leave(guild_id: GuildId) -> Self {
        Self::to(guild_id, None)
    }

    /// Joins `channel_id`, or leaves voice in `guild_id` when it is `None`.
    pub const fn to(guild_id: GuildId, channel_id: Option<ChannelId>) -> Self {
        Self {
            guild_id,
            channel_id,
            self_mute: false,
            self_deaf: false,
        }
    }

    /// Shows the bot as muted (it should then send no audio).
    #[must_use]
    pub const fn self_mute(mut self, muted: bool) -> Self {
        self.self_mute = muted;
        self
    }

    /// Shows the bot as deafened. Music bots usually set this: it tells
    /// users the bot does not listen, and does not change what it sends.
    #[must_use]
    pub const fn self_deaf(mut self, deafened: bool) -> Self {
        self.self_deaf = deafened;
        self
    }
}

/// Sends the bot's voice state for a guild over the main gateway (opcode 4,
/// Update Voice State): joins, moves to or leaves a voice channel.
///
/// Implemented by the code that runs the shards; it picks the shard of the
/// guild. Voice backends get one through [`VoiceConnector::attach`].
pub trait VoiceShardSender: MaybeSend + MaybeSync + 'static {
    /// Asks Discord for the voice state `state`: to put the bot into a
    /// channel, or to take it out of voice in a guild.
    ///
    /// The command is queued on the guild's shard and the call returns at
    /// once: the answer arrives as voice events through
    /// [`VoiceConnector`]. A shard that is disconnected sends it once it has
    /// a session again. No events follow when Discord refuses the command
    /// (the bot may not connect to the channel) or the connection breaks
    /// right after it was sent, so callers wait for them with a timeout.
    ///
    /// # Errors
    ///
    /// [`VoiceSendError`] when the command cannot be queued: the client is
    /// not running, or has no shard for the guild.
    fn update_voice_state(&self, state: VoiceStateRequest) -> Result<(), VoiceSendError>;

    /// The number of the shard that serves `guild`, or `None` when it is not
    /// known (the client is not running). A backend uses it to find the
    /// guilds a reconnected shard serves.
    fn shard_of(&self, guild: GuildId) -> Option<u32> {
        let _ = guild;
        None
    }
}

/// A voice state could not be queued for sending.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VoiceSendError {
    /// The client is not running, so there is no shard to send on. Send it
    /// again once the client runs.
    NotRunning,
    /// No running shard serves the guild.
    #[non_exhaustive]
    NoShard {
        /// The guild.
        guild: GuildId,
    },
    /// The shard refused the command; the text says why.
    Refused(String),
}

impl VoiceSendError {
    /// No running shard serves `guild`: for a [`VoiceShardSender`] of your
    /// own.
    pub const fn no_shard(guild: GuildId) -> Self {
        Self::NoShard { guild }
    }
}

impl fmt::Display for VoiceSendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => f.write_str(
                "the voice state cannot be sent because the client is not running; start it first",
            ),
            Self::NoShard { guild } => write!(
                f,
                "no running shard serves guild {guild}, so its voice state cannot be sent"
            ),
            Self::Refused(reason) => write!(f, "the shard refused the voice state: {reason}"),
        }
    }
}

impl std::error::Error for VoiceSendError {}

/// What happened to a shard's main gateway session, as told to
/// [`VoiceConnector::on_shard_session`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ShardSessionChange {
    /// The shard resumed its session: voice connections it carried are
    /// still valid.
    Resumed,
    /// The shard started a new session (`READY`). Discord drops the voice
    /// connections of the old session, so a backend sends the voice states
    /// of that shard's guilds again. Also sent for the first session.
    #[non_exhaustive]
    Reidentified {
        /// The bot's own user ID, from `READY`.
        user_id: UserId,
    },
    /// The shard has no connection to the gateway for now, or waits to be
    /// replaced by the shards of a larger count. Voice connections go on
    /// without it, but Discord answers no voice state until
    /// [`Resumed`](Self::Resumed) or [`Reidentified`](Self::Reidentified)
    /// follows: a backend does not count the time until then as time without
    /// an answer. May come more than once in a row.
    Offline,
    /// The shard stopped for good, or its guilds went to a shard of another
    /// process when the client started more shards: they have no voice here
    /// any more.
    Closed,
}

impl ShardSessionChange {
    /// The shard started a new session as the user `user_id`: to tell a
    /// [`VoiceConnector`] of your own in a test.
    pub const fn reidentified(user_id: UserId) -> Self {
        Self::Reidentified { user_id }
    }
}

/// A voice backend that receives the main gateway's voice events.
///
/// The shard runner calls these methods before the event reaches any
/// handler queue, so connection setup in a busy guild does not wait behind
/// other events. They must return quickly: hand the work to a task.
pub trait VoiceConnector: MaybeSend + MaybeSync + 'static {
    /// Gives the backend the way to send voice states. Called once when the
    /// client starts running, before any event; called again on a new run.
    /// The default ignores it.
    fn attach(&self, sender: Arc<dyn VoiceShardSender>) {
        let _ = sender;
    }

    /// A `VOICE_STATE_UPDATE` of the bot's own user (other users' voice
    /// states are not forwarded). `channel_id` is `None` when the bot left
    /// voice in the guild or was disconnected.
    fn on_voice_state(&self, state: &VoiceState);

    /// A `VOICE_SERVER_UPDATE`: the token and endpoint of a guild's voice
    /// server. A `None` endpoint means the voice server is being
    /// reallocated; another update follows.
    fn on_voice_server(&self, server: &VoiceServerUpdate);

    /// A shard's main gateway session changed; see [`ShardSessionChange`].
    ///
    /// When the client starts more shards while it runs, only the shards that
    /// serve are heard here. Once the new ones took over, each of them is
    /// reported as [`Reidentified`](ShardSessionChange::Reidentified), and
    /// [`VoiceShardSender::shard_of`] counts with them.
    fn on_shard_session(&self, shard: u32, change: ShardSessionChange);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_say_what_to_do() {
        let guild = GuildId::new(7).unwrap();
        assert!(VoiceSendError::NotRunning.to_string().contains("start it"));
        assert!(
            VoiceSendError::NoShard { guild }
                .to_string()
                .contains("guild 7")
        );
    }

    #[test]
    fn senders_do_not_know_shards_by_default() {
        struct Silent;
        impl VoiceShardSender for Silent {
            fn update_voice_state(&self, _: VoiceStateRequest) -> Result<(), VoiceSendError> {
                Ok(())
            }
        }
        assert_eq!(Silent.shard_of(GuildId::new(1).unwrap()), None);
    }
}
