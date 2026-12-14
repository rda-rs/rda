//! The player of one guild.

use std::fmt;
use std::time::Duration;

use rda_model::id::{ChannelId, GuildId};
use serde_json::Value;

use crate::client::Lavalink;
use crate::error::Error;
use crate::model::filters::Filters;
use crate::model::player::{PlayerInfo, PlayerUpdate, TrackUpdate};
use crate::model::track::Track;

/// The highest player volume Lavalink accepts.
// lavalink: lavalink.dev/api/rest, "Update Player": volume 0 to 1000.
pub const MAX_VOLUME: u16 = 1000;

/// Controls the playback of one guild: a handle, cheap to clone.
///
/// Get one from [`Lavalink::join`] (or [`Lavalink::player`] later). Each
/// command is one REST request to the player's node and returns the
/// player as the node reports it afterwards. A player that moved to
/// another node (its node went down) is controlled the same way.
#[derive(Clone)]
pub struct Player {
    client: Lavalink,
    guild: GuildId,
}

impl fmt::Debug for Player {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Player")
            .field("guild", &self.guild)
            .finish_non_exhaustive()
    }
}

/// What a player is doing, as the client last heard.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct PlayerSnapshot {
    /// The voice channel.
    pub channel_id: Option<ChannelId>,
    /// The node it plays on.
    pub node: String,
    /// The track, if one plays.
    pub track: Option<Track>,
    /// The position in it, estimated from the node's last report.
    pub position: Duration,
    /// Whether it is paused.
    pub paused: bool,
    /// Its volume.
    pub volume: u16,
    /// Whether the node is connected to the Discord voice server.
    pub connected: bool,
}

impl Player {
    pub(crate) fn new(client: Lavalink, guild: GuildId) -> Self {
        Self { client, guild }
    }

    /// The player's guild.
    pub fn guild_id(&self) -> GuildId {
        self.guild
    }

    /// What the player is doing, or `None` once it was destroyed.
    pub fn snapshot(&self) -> Option<PlayerSnapshot> {
        let now = self.client.inner.clock.mono();
        self.client.with_slot(self.guild, |slot| PlayerSnapshot {
            channel_id: slot.channel,
            node: self.client.node_name(slot.node).to_owned(),
            track: slot.track.clone(),
            position: slot.position(now),
            paused: slot.paused,
            volume: slot.volume,
            connected: slot.state.connected,
        })
    }

    async fn send(&self, update: PlayerUpdate) -> Result<PlayerInfo, Error> {
        self.client.update(self.guild, update).await
    }

    /// Plays `track` now, replacing the current one (which ends with
    /// [`Replaced`](crate::model::TrackEndReason::Replaced)), and unpauses.
    ///
    /// # Errors
    ///
    /// [`Error::NoPlayer`] after the player was destroyed,
    /// [`Error::NoSession`] while its node reconnects, or the request's
    /// error.
    pub async fn play(&self, track: &Track) -> Result<PlayerInfo, Error> {
        self.play_with(track, Value::Null).await
    }

    /// Plays `track` like [`play`](Self::play) with `user_data` attached,
    /// which comes back in the track's events (for example who asked for
    /// it).
    ///
    /// # Errors
    ///
    /// As [`play`](Self::play).
    pub async fn play_with(&self, track: &Track, user_data: Value) -> Result<PlayerInfo, Error> {
        self.send(PlayerUpdate {
            track: Some(TrackUpdate::Play {
                encoded: track.encoded.clone(),
                user_data,
            }),
            paused: Some(false),
            ..PlayerUpdate::default()
        })
        .await
    }

    /// Pauses (`true`) or resumes (`false`) playback.
    ///
    /// # Errors
    ///
    /// As [`play`](Self::play).
    pub async fn pause(&self, paused: bool) -> Result<PlayerInfo, Error> {
        self.send(PlayerUpdate {
            paused: Some(paused),
            ..PlayerUpdate::default()
        })
        .await
    }

    /// Jumps to `position` in the current track. Lavalink ignores it for a
    /// track that is not seekable (see [`TrackInfo::is_seekable`]).
    ///
    /// [`TrackInfo::is_seekable`]: crate::model::TrackInfo::is_seekable
    ///
    /// # Errors
    ///
    /// As [`play`](Self::play).
    pub async fn seek(&self, position: Duration) -> Result<PlayerInfo, Error> {
        self.send(PlayerUpdate {
            position: Some(position),
            ..PlayerUpdate::default()
        })
        .await
    }

    /// Sets the volume: 100 is unchanged, 0 silent, up to [`MAX_VOLUME`]
    /// (values above are clamped). Above 100 the sound may clip.
    ///
    /// # Errors
    ///
    /// As [`play`](Self::play).
    pub async fn set_volume(&self, volume: u16) -> Result<PlayerInfo, Error> {
        self.send(PlayerUpdate {
            volume: Some(volume.min(MAX_VOLUME)),
            ..PlayerUpdate::default()
        })
        .await
    }

    /// Replaces all filters; `Filters::default()` turns them off.
    ///
    /// # Errors
    ///
    /// As [`play`](Self::play).
    pub async fn set_filters(&self, filters: Filters) -> Result<PlayerInfo, Error> {
        self.send(PlayerUpdate {
            filters: Some(filters),
            ..PlayerUpdate::default()
        })
        .await
    }

    /// Stops the current track (it ends with
    /// [`Stopped`](crate::model::TrackEndReason::Stopped)). The player stays
    /// in the channel.
    ///
    /// # Errors
    ///
    /// As [`play`](Self::play).
    pub async fn stop(&self) -> Result<PlayerInfo, Error> {
        self.send(PlayerUpdate {
            track: Some(TrackUpdate::Stop),
            ..PlayerUpdate::default()
        })
        .await
    }

    /// Destroys the player and leaves the voice channel; same as
    /// [`Lavalink::leave`].
    ///
    /// # Errors
    ///
    /// [`Error::Voice`] when the leave cannot be sent to Discord.
    pub async fn destroy(&self) -> Result<(), Error> {
        self.client.leave(self.guild).await
    }
}
