//! What a Lavalink node sends over its websocket.

use std::time::Duration;

use rda_model::id::GuildId;
use rda_model::timestamp::Timestamp;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use super::millis;
use super::track::{Exception, Track};

/// One message from a node's websocket.
///
/// Parse one with [`Incoming::parse`]; a message with an unknown `op` is
/// [`Unknown`](Self::Unknown), never an error.
// lavalink: lavalink.dev/api/websocket, "OP Types": ready, playerUpdate,
// stats, event.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Incoming {
    /// The session is ready (first message of every connection).
    Ready(Ready),
    /// A player's position and connection, sent every few seconds while it
    /// plays.
    PlayerStateUpdate(PlayerStateUpdate),
    /// The node's load, sent every minute.
    Stats(Stats),
    /// Something happened to a player.
    Event(Event),
    /// An `op` this version does not know.
    #[non_exhaustive]
    Unknown {
        /// The `op`.
        op: String,
    },
}

impl Incoming {
    /// Parses a text message from the websocket.
    ///
    /// # Errors
    ///
    /// A [`serde_json::Error`] when the message is not JSON or a known
    /// message lacks a required field.
    pub fn parse(text: &str) -> Result<Self, serde_json::Error> {
        #[derive(Deserialize)]
        struct Op {
            op: String,
        }
        let op = serde_json::from_str::<Op>(text)?.op;
        Ok(match op.as_str() {
            "ready" => Self::Ready(serde_json::from_str(text)?),
            "playerUpdate" => Self::PlayerStateUpdate(serde_json::from_str(text)?),
            "stats" => Self::Stats(serde_json::from_str(text)?),
            "event" => Self::Event(serde_json::from_str(text)?),
            _ => Self::Unknown { op },
        })
    }
}

/// The `ready` message: the node accepted the connection.
// lavalink: lavalink.dev/api/websocket, "Ready OP": resumed, sessionId.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Ready {
    /// Whether the previous session was resumed, players included.
    #[serde(default)]
    pub resumed: bool,
    /// The session ID, used in REST paths and to resume.
    pub session_id: String,
}

/// The `playerUpdate` message: what a player is doing now.
// lavalink: lavalink.dev/api/websocket, "Player Update OP": guildId, state.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PlayerStateUpdate {
    /// The player's guild.
    pub guild_id: GuildId,
    /// The player's state.
    pub state: PlayerState,
}

/// Where a player is and whether it is connected to Discord voice.
// lavalink: lavalink.dev/api/websocket, "Player State": time, position,
// connected, ping (-1 when not connected).
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PlayerState {
    /// When the node took this state; `None` for a player the node has not
    /// reported yet.
    #[serde(deserialize_with = "time", default)]
    pub time: Option<Timestamp>,
    /// The position in the track.
    #[serde(with = "millis", default)]
    pub position: Duration,
    /// Whether the node is connected to the Discord voice server.
    #[serde(default)]
    pub connected: bool,
    /// The round trip to the voice server; `None` when not connected.
    #[serde(deserialize_with = "ping", default)]
    pub ping: Option<Duration>,
}

/// Reads a time in Unix milliseconds.
fn time<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Timestamp>, D::Error> {
    Ok(Option::<i64>::deserialize(deserializer)?.and_then(Timestamp::from_unix_millis))
}

/// Reads a ping in milliseconds, where `-1` means none.
fn ping<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Duration>, D::Error> {
    let millis = Option::<i64>::deserialize(deserializer)?;
    Ok(millis
        .and_then(|millis| u64::try_from(millis).ok())
        .map(Duration::from_millis))
}

/// A node's load, from the `stats` message or `GET /v4/stats`.
// lavalink: lavalink.dev/api/websocket, "Stats OP": players,
// playingPlayers, uptime, memory, cpu, frameStats.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Stats {
    /// Players on the node.
    #[serde(default)]
    pub players: u32,
    /// Players that are playing a track.
    #[serde(default)]
    pub playing_players: u32,
    /// How long the node has run.
    #[serde(with = "millis", default)]
    pub uptime: Duration,
    /// Its memory, in bytes.
    #[serde(default)]
    pub memory: Memory,
    /// Its CPU load.
    #[serde(default)]
    pub cpu: Cpu,
    /// Audio frames of the last minute; absent from `GET /v4/stats`.
    #[serde(default)]
    pub frame_stats: Option<FrameStats>,
}

/// Memory use of a node, in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct Memory {
    /// Free memory.
    #[serde(default)]
    pub free: u64,
    /// Used memory.
    #[serde(default)]
    pub used: u64,
    /// Memory allocated by the JVM.
    #[serde(default)]
    pub allocated: u64,
    /// Memory the JVM may allocate.
    #[serde(default)]
    pub reservable: u64,
}

/// CPU load of a node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Cpu {
    /// CPU cores.
    #[serde(default)]
    pub cores: u32,
    /// Load of the whole system, from 0 to 1.
    #[serde(default)]
    pub system_load: f64,
    /// Load caused by Lavalink, from 0 to 1.
    #[serde(default)]
    pub lavalink_load: f64,
}

/// Audio frames a node sent in the last minute (3000 per player).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[non_exhaustive]
pub struct FrameStats {
    /// Frames sent to Discord, on average per player.
    #[serde(default)]
    pub sent: i64,
    /// Frames that were silence because no audio was ready.
    #[serde(default)]
    pub nulled: i64,
    /// Frames missing: expected minus sent and nulled.
    #[serde(default)]
    pub deficit: i64,
}

/// Something that happened to a player (the `event` message).
// lavalink: lavalink.dev/api/websocket, "Event OP" and "Event Types":
// TrackStartEvent, TrackEndEvent, TrackExceptionEvent, TrackStuckEvent,
// WebSocketClosedEvent.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Event {
    /// A track started.
    #[non_exhaustive]
    TrackStart {
        /// The player's guild.
        guild_id: GuildId,
        /// The track.
        track: Box<Track>,
    },
    /// A track ended.
    #[non_exhaustive]
    TrackEnd {
        /// The player's guild.
        guild_id: GuildId,
        /// The track.
        track: Box<Track>,
        /// Why it ended.
        reason: TrackEndReason,
    },
    /// A track failed while playing.
    #[non_exhaustive]
    TrackException {
        /// The player's guild.
        guild_id: GuildId,
        /// The track.
        track: Box<Track>,
        /// What went wrong.
        exception: Exception,
    },
    /// A track got stuck: no audio for longer than the threshold. It may
    /// still go on, so the client's queue does not move by itself; call
    /// [`Player::skip`](crate::Player::skip) to give the track up.
    #[non_exhaustive]
    TrackStuck {
        /// The player's guild.
        guild_id: GuildId,
        /// The track.
        track: Box<Track>,
        /// How long it waited for audio.
        threshold: Duration,
    },
    /// Discord closed the node's voice connection for the guild.
    #[non_exhaustive]
    WebSocketClosed {
        /// The player's guild.
        guild_id: GuildId,
        /// Discord's voice close code (4014: disconnected, 4006: session
        /// no longer valid, ...).
        code: u16,
        /// The close reason.
        reason: String,
        /// Whether Discord closed it (rather than the node).
        by_remote: bool,
    },
    /// An event type this version does not know, such as one of a plugin of
    /// the node.
    #[non_exhaustive]
    Unknown {
        /// The player's guild, when the event names one.
        guild_id: Option<GuildId>,
        /// The event's `type`.
        kind: String,
        /// Its other fields, as the node sent them: an object, empty for an
        /// event without any.
        data: Value,
    },
}

impl Event {
    /// The guild of the player the event is about.
    pub fn guild_id(&self) -> Option<GuildId> {
        match self {
            Self::TrackStart { guild_id, .. }
            | Self::TrackEnd { guild_id, .. }
            | Self::TrackException { guild_id, .. }
            | Self::TrackStuck { guild_id, .. }
            | Self::WebSocketClosed { guild_id, .. } => Some(*guild_id),
            Self::Unknown { guild_id, .. } => *guild_id,
        }
    }
}

impl<'de> Deserialize<'de> for Event {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            #[serde(rename = "type")]
            kind: String,
            guild_id: Option<GuildId>,
            #[serde(flatten)]
            rest: serde_json::Map<String, Value>,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Closed {
            code: u16,
            #[serde(default)]
            reason: String,
            #[serde(default)]
            by_remote: bool,
        }
        let raw = Raw::deserialize(deserializer)?;
        let field = |name: &str| raw.rest.get(name).cloned().unwrap_or(Value::Null);
        let known = |guild_id: Option<GuildId>| {
            guild_id.ok_or_else(|| serde::de::Error::custom("the event has no guildId"))
        };
        let track = || -> Result<Box<Track>, D::Error> {
            serde_json::from_value(field("track")).map_err(serde::de::Error::custom)
        };
        Ok(match raw.kind.as_str() {
            "TrackStartEvent" => Self::TrackStart {
                guild_id: known(raw.guild_id)?,
                track: track()?,
            },
            "TrackEndEvent" => Self::TrackEnd {
                guild_id: known(raw.guild_id)?,
                track: track()?,
                reason: serde_json::from_value(field("reason"))
                    .map_err(serde::de::Error::custom)?,
            },
            "TrackExceptionEvent" => Self::TrackException {
                guild_id: known(raw.guild_id)?,
                track: track()?,
                exception: serde_json::from_value(field("exception"))
                    .map_err(serde::de::Error::custom)?,
            },
            "TrackStuckEvent" => Self::TrackStuck {
                guild_id: known(raw.guild_id)?,
                track: track()?,
                threshold: Duration::from_millis(field("thresholdMs").as_u64().unwrap_or(0)),
            },
            "WebSocketClosedEvent" => {
                let closed: Closed = serde_json::from_value(Value::Object(raw.rest.clone()))
                    .map_err(serde::de::Error::custom)?;
                Self::WebSocketClosed {
                    guild_id: known(raw.guild_id)?,
                    code: closed.code,
                    reason: closed.reason,
                    by_remote: closed.by_remote,
                }
            }
            _ => {
                let mut data = raw.rest;
                // Says that this is an event, which is known here.
                data.remove("op");
                Self::Unknown {
                    guild_id: raw.guild_id,
                    kind: raw.kind,
                    data: Value::Object(data),
                }
            }
        })
    }
}

/// Why a track ended.
// lavalink: lavalink.dev/api/websocket, "Track End Reason": finished,
// loadFailed, stopped, replaced, cleanup; mayStartNext is true for
// finished and loadFailed only.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrackEndReason {
    /// It played to the end.
    Finished,
    /// It could not be loaded.
    LoadFailed,
    /// The player was stopped.
    Stopped,
    /// Another track replaced it.
    Replaced,
    /// The player was cleaned up (idle for a long time).
    Cleanup,
    /// A reason this version does not know.
    Unknown(String),
}

impl TrackEndReason {
    /// Whether a queue should start its next track: only after a track
    /// finished or failed to load. After a stop or replacement the code
    /// that stopped it decides what comes next.
    pub fn may_start_next(&self) -> bool {
        matches!(self, Self::Finished | Self::LoadFailed)
    }
}

impl<'de> Deserialize<'de> for TrackEndReason {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Ok(match name.as_str() {
            "finished" => Self::Finished,
            "loadFailed" => Self::LoadFailed,
            "stopped" => Self::Stopped,
            "replaced" => Self::Replaced,
            "cleanup" => Self::Cleanup,
            _ => Self::Unknown(name),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::model::fixtures::track_json;

    fn parse(value: Value) -> Incoming {
        Incoming::parse(&value.to_string()).unwrap()
    }

    #[test]
    fn ready_player_update_and_stats_parse() {
        let Incoming::Ready(ready) =
            parse(json!({"op": "ready", "resumed": true, "sessionId": "abc"}))
        else {
            panic!("ready");
        };
        assert!(ready.resumed);
        assert_eq!(ready.session_id, "abc");

        let Incoming::PlayerStateUpdate(update) =
            parse(json!({"op": "playerUpdate", "guildId": "7",
            "state": {"time": 1, "position": 1500, "connected": false, "ping": -1}}))
        else {
            panic!("player update");
        };
        assert_eq!(update.state.position, Duration::from_millis(1500));
        assert_eq!(update.state.ping, None);

        let Incoming::Stats(stats) = parse(json!({"op": "stats", "players": 3,
            "playingPlayers": 2, "uptime": 1000,
            "memory": {"free": 1, "used": 2, "allocated": 3, "reservable": 4},
            "cpu": {"cores": 4, "systemLoad": 0.5, "lavalinkLoad": 0.1},
            "frameStats": {"sent": 6000, "nulled": 10, "deficit": -10}}))
        else {
            panic!("stats");
        };
        assert_eq!(stats.playing_players, 2);
        assert_eq!(stats.frame_stats.unwrap().deficit, -10);
    }

    #[test]
    fn events_parse() {
        let event = |body: Value| match parse(body) {
            Incoming::Event(event) => event,
            other => panic!("{other:?}"),
        };
        let end = event(
            json!({"op": "event", "type": "TrackEndEvent", "guildId": "7",
            "track": track_json("a"), "reason": "finished"}),
        );
        assert!(matches!(&end, Event::TrackEnd { reason, .. } if reason.may_start_next()));
        assert_eq!(end.guild_id(), GuildId::new(7));

        let start = event(
            json!({"op": "event", "type": "TrackStartEvent", "guildId": "7",
            "track": track_json("a")}),
        );
        assert!(matches!(start, Event::TrackStart { .. }));

        let failed = event(
            json!({"op": "event", "type": "TrackExceptionEvent", "guildId": "7",
            "track": track_json("a"),
            "exception": {"message": "x", "severity": "fault", "cause": "y"}}),
        );
        assert!(matches!(failed, Event::TrackException { .. }));

        let stuck = event(
            json!({"op": "event", "type": "TrackStuckEvent", "guildId": "7",
            "track": track_json("a"), "thresholdMs": 10000}),
        );
        assert!(
            matches!(stuck, Event::TrackStuck { threshold, .. } if threshold == Duration::from_secs(10))
        );

        let closed = event(
            json!({"op": "event", "type": "WebSocketClosedEvent", "guildId": "7",
            "code": 4014, "reason": "Disconnected", "byRemote": true}),
        );
        assert!(matches!(
            closed,
            Event::WebSocketClosed {
                code: 4014,
                by_remote: true,
                ..
            }
        ));
    }

    #[test]
    fn unknown_ops_events_and_reasons_do_not_fail() {
        assert_eq!(
            parse(json!({"op": "future", "x": 1})),
            Incoming::Unknown {
                op: "future".into()
            }
        );
        let Incoming::Event(event) =
            parse(json!({"op": "event", "type": "LyricsEvent", "guildId": "7", "line": "La"}))
        else {
            panic!("event");
        };
        let Event::Unknown { kind, data, .. } = event else {
            panic!("unknown");
        };
        assert_eq!(
            (kind.as_str(), data),
            ("LyricsEvent", json!({"line": "La"}))
        );
        let reason: TrackEndReason = serde_json::from_value(json!("later")).unwrap();
        assert!(!reason.may_start_next());
        assert!(Incoming::parse("not json").is_err());
    }
}
