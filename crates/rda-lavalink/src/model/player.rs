//! Players as the REST API shows and changes them, and node information.

use std::fmt;
use std::time::Duration;

use rda_model::id::{ChannelId, GuildId};
use rda_model::patch::Patch;
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::Value;

use super::filters::Filters;
use super::message::PlayerState;
use super::track::Track;

/// A player as a node reports it.
// lavalink: lavalink.dev/api/rest, "Player": guildId, track, volume,
// paused, state, voice, filters.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PlayerInfo {
    /// The player's guild.
    pub guild_id: GuildId,
    /// The track it plays, if any.
    #[serde(default)]
    pub track: Option<Track>,
    /// Its volume, 0 to 1000 (100 is unchanged).
    #[serde(default = "full_volume")]
    pub volume: u16,
    /// Whether it is paused.
    #[serde(default)]
    pub paused: bool,
    /// Its position and connection.
    #[serde(default)]
    pub state: PlayerState,
    /// Its voice connection details.
    #[serde(default)]
    pub voice: Option<VoiceServer>,
    /// Its filters.
    #[serde(default)]
    pub filters: Filters,
}

fn full_volume() -> u16 {
    100
}

/// The Discord voice connection details a player connects with: the bot's
/// voice session ID from `VOICE_STATE_UPDATE` and the token and endpoint
/// from `VOICE_SERVER_UPDATE`.
// lavalink: lavalink.dev/api/rest, "Voice State": token, endpoint,
// sessionId, channelId (Lavalink 4.2 and later; older servers ignore it).
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct VoiceServer {
    /// The voice token.
    #[serde(default)]
    pub token: String,
    /// The voice server's host.
    #[serde(default)]
    pub endpoint: String,
    /// The bot's voice session ID.
    #[serde(default)]
    pub session_id: String,
    /// The voice channel the bot is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<ChannelId>,
}

impl VoiceServer {
    /// Connection details from the two voice events.
    pub fn new(
        token: impl Into<String>,
        endpoint: impl Into<String>,
        session_id: impl Into<String>,
        channel_id: Option<ChannelId>,
    ) -> Self {
        Self {
            token: token.into(),
            endpoint: endpoint.into(),
            session_id: session_id.into(),
            channel_id,
        }
    }
}

impl fmt::Debug for VoiceServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The token lets anyone send audio as the bot: never log it.
        f.debug_struct("VoiceServer")
            .field("token", &"[redacted]")
            .field("endpoint", &self.endpoint)
            .field("session_id", &self.session_id)
            .field("channel_id", &self.channel_id)
            .finish()
    }
}

/// What to play, in a [`PlayerUpdate`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum TrackUpdate {
    /// Play a loaded track, with optional data returned in its events.
    #[non_exhaustive]
    Play {
        /// The track's [`encoded`](Track::encoded) form.
        encoded: String,
        /// Data to attach; `Value::Null` for none.
        user_data: Value,
    },
    /// Load and play an identifier (a URL or a search such as
    /// `ytsearch:...`) in one step.
    Identifier(String),
    /// Stop the current track.
    Stop,
}

impl TrackUpdate {
    /// [`Play`](Self::Play) the track with this
    /// [`encoded`](Track::encoded) form, with `user_data` returned in its
    /// events (`Value::Null` for none).
    pub fn play(encoded: impl Into<String>, user_data: Value) -> Self {
        Self::Play {
            encoded: encoded.into(),
            user_data,
        }
    }
}

/// A change to a player, sent with
/// [`Rest::update_player`](crate::rest::Rest::update_player). Fields left
/// `None` stay as they are.
// lavalink: lavalink.dev/api/rest, "Update Player": track (encoded,
// identifier, userData), position, endTime, volume, paused, filters, voice.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct PlayerUpdate {
    /// The track to play or stop.
    pub track: Option<TrackUpdate>,
    /// Where to seek to.
    pub position: Option<Duration>,
    /// Where to stop the track; [`Patch::Null`] plays it to its end after
    /// all.
    pub end_time: Patch<Duration>,
    /// The volume, 0 to 1000.
    pub volume: Option<u16>,
    /// Whether to pause.
    pub paused: Option<bool>,
    /// The filters; replaces all filters.
    pub filters: Option<Filters>,
    /// The voice connection details.
    pub voice: Option<VoiceServer>,
}

impl Serialize for PlayerUpdate {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let millis = |duration: &Duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
        let mut map = serializer.serialize_map(None)?;
        match &self.track {
            Some(TrackUpdate::Play { encoded, user_data }) => {
                let mut track = serde_json::Map::new();
                track.insert("encoded".into(), Value::from(encoded.as_str()));
                if !user_data.is_null() {
                    track.insert("userData".into(), user_data.clone());
                }
                map.serialize_entry("track", &track)?;
            }
            Some(TrackUpdate::Identifier(identifier)) => {
                map.serialize_entry("track", &serde_json::json!({ "identifier": identifier }))?;
            }
            // lavalink: lavalink.dev/api/rest, "Update Player Track":
            // `encoded: null` stops the current track.
            Some(TrackUpdate::Stop) => {
                map.serialize_entry("track", &serde_json::json!({ "encoded": null }))?;
            }
            None => {}
        }
        if let Some(position) = &self.position {
            map.serialize_entry("position", &millis(position))?;
        }
        match &self.end_time {
            Patch::Absent => {}
            Patch::Null => map.serialize_entry("endTime", &None::<u64>)?,
            Patch::Set(end_time) => map.serialize_entry("endTime", &millis(end_time))?,
        }
        if let Some(volume) = self.volume {
            map.serialize_entry("volume", &volume)?;
        }
        if let Some(paused) = self.paused {
            map.serialize_entry("paused", &paused)?;
        }
        if let Some(filters) = &self.filters {
            map.serialize_entry("filters", filters)?;
        }
        if let Some(voice) = &self.voice {
            map.serialize_entry("voice", voice)?;
        }
        map.end()
    }
}

/// What a node runs, from `GET /v4/info`.
// lavalink: lavalink.dev/api/rest, "Lavalink Info".
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Info {
    /// The Lavalink version.
    #[serde(default)]
    pub version: Version,
    /// The names of its source managers (`youtube`, `http`, ...).
    #[serde(default)]
    pub source_managers: Vec<String>,
    /// The names of the filters it supports.
    #[serde(default)]
    pub filters: Vec<String>,
    /// Its plugins.
    #[serde(default)]
    pub plugins: Vec<Plugin>,
}

/// A Lavalink version.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Version {
    /// The full version, such as `4.0.8`.
    #[serde(default)]
    pub semver: String,
    /// The major version.
    #[serde(default)]
    pub major: u32,
    /// The minor version.
    #[serde(default)]
    pub minor: u32,
    /// The patch version.
    #[serde(default)]
    pub patch: u32,
}

/// A plugin of a node.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct Plugin {
    /// Its name.
    #[serde(default)]
    pub name: String,
    /// Its version.
    #[serde(default)]
    pub version: String,
}

/// The body of a failed REST request.
// lavalink: lavalink.dev/api/rest, "Error Responses": timestamp, status,
// error, trace, message, path.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct ErrorResponse {
    /// The HTTP status.
    #[serde(default)]
    pub status: u16,
    /// The status text.
    #[serde(default)]
    pub error: String,
    /// What went wrong.
    #[serde(default)]
    pub message: String,
    /// The request path.
    #[serde(default)]
    pub path: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn updates_send_only_what_changes() {
        let play = PlayerUpdate {
            track: Some(TrackUpdate::Play {
                encoded: "abc".into(),
                user_data: json!({"requester": "1"}),
            }),
            position: Some(Duration::from_secs(2)),
            volume: Some(50),
            ..PlayerUpdate::default()
        };
        assert_eq!(
            serde_json::to_value(&play).unwrap(),
            json!({"track": {"encoded": "abc", "userData": {"requester": "1"}},
                   "position": 2000, "volume": 50})
        );
        let stop = PlayerUpdate {
            track: Some(TrackUpdate::Stop),
            paused: Some(false),
            ..PlayerUpdate::default()
        };
        assert_eq!(
            serde_json::to_value(&stop).unwrap(),
            json!({"track": {"encoded": null}, "paused": false})
        );
        let voice = PlayerUpdate {
            voice: Some(VoiceServer::new("t", "e", "s", None)),
            track: Some(TrackUpdate::Identifier("ytsearch:x".into())),
            ..PlayerUpdate::default()
        };
        assert_eq!(
            serde_json::to_value(&voice).unwrap(),
            json!({"track": {"identifier": "ytsearch:x"},
                   "voice": {"token": "t", "endpoint": "e", "sessionId": "s"}})
        );
    }

    #[test]
    fn players_and_info_parse_and_hide_the_token() {
        let player: PlayerInfo = serde_json::from_value(json!({
            "guildId": "7", "track": null, "volume": 80, "paused": true,
            "state": {"time": 0, "position": 0, "connected": true, "ping": 20},
            "voice": {"token": "secret", "endpoint": "e", "sessionId": "s"},
            "filters": {}
        }))
        .unwrap();
        assert_eq!(player.volume, 80);
        assert!(!format!("{player:?}").contains("secret"));

        let info: Info = serde_json::from_value(json!({
            "version": {"semver": "4.0.8", "major": 4, "minor": 0, "patch": 8, "preRelease": null},
            "buildTime": 1, "git": {}, "jvm": "21", "lavaplayer": "2",
            "sourceManagers": ["http"], "filters": ["volume"], "plugins": []
        }))
        .unwrap();
        assert_eq!(info.version.major, 4);
    }

    #[test]
    fn the_end_of_a_track_is_set_and_taken_back() {
        let update = |end_time| PlayerUpdate {
            end_time,
            ..PlayerUpdate::default()
        };
        let body = |update: &PlayerUpdate| serde_json::to_value(update).unwrap();
        assert_eq!(body(&update(Patch::Absent)), json!({}));
        assert_eq!(body(&update(Patch::Null)), json!({"endTime": null}));
        let end = Patch::Set(Duration::from_secs(90));
        assert_eq!(body(&update(end)), json!({"endTime": 90_000}));
    }
}
