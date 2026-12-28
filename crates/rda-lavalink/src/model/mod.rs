//! The Lavalink v4 protocol: tracks, load results, websocket messages,
//! player state and filters.
//!
//! Parsing is tolerant like the rest of RDA: unknown fields are ignored, and
//! unknown load types, messages, events, end reasons and severities become
//! `Unknown` variants instead of errors, so a newer Lavalink server (or a
//! plugin) never breaks the client.

pub mod filters;
pub mod message;
pub mod player;
pub mod track;

pub use filters::Filters;
pub use message::{Event, Incoming, PlayerState, PlayerStateUpdate, Ready, Stats, TrackEndReason};
pub use player::{PlayerInfo, PlayerUpdate, TrackUpdate, VoiceServer};
pub use track::{Exception, LoadResult, Playlist, Severity, Track, TrackInfo};

/// Serializes a [`Duration`](std::time::Duration) as Lavalink's
/// milliseconds; negative or fractional values read as zero or truncated.
pub(crate) mod millis {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer>(
        value: &Duration,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(u64::try_from(value.as_millis()).unwrap_or(u64::MAX))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Duration, D::Error> {
        let millis = f64::deserialize(deserializer)?;
        Ok(if millis.is_finite() && millis > 0.0 {
            Duration::from_millis(millis as u64)
        } else {
            Duration::ZERO
        })
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use serde_json::{Value, json};

    /// A track as Lavalink sends it, with a field this version does not know.
    pub(crate) fn track_json(title: &str) -> Value {
        json!({
            "encoded": format!("enc-{title}"),
            "info": {
                "identifier": title, "isSeekable": true, "author": "Band",
                "length": 215_000, "isStream": false, "position": 0,
                "title": title, "uri": "https://example.com/t",
                "artworkUrl": null, "isrc": null, "sourceName": "http",
                "someNewField": 1
            },
            "pluginInfo": {}, "userData": {}
        })
    }
}
