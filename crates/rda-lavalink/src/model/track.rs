//! Tracks and the results of loading them.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::millis;

/// A playable track, as Lavalink returns it from
/// `GET /v4/loadtracks`.
///
/// [`encoded`](Self::encoded) is what Lavalink plays; the rest describes
/// it. Keep the whole track to play it later: it is cheap to clone, and
/// [`user_data`](Self::user_data) can carry your own data (such as who
/// asked for it), which Lavalink returns in its events.
// lavalink: lavalink.dev/api/rest, "Track": encoded, info, pluginInfo,
// userData.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Track {
    /// The track as Lavalink encodes it (base64); what a player plays.
    pub encoded: String,
    /// What the track is.
    pub info: TrackInfo,
    /// Extra data from Lavalink plugins; an empty object without plugins.
    #[serde(default)]
    pub plugin_info: Value,
    /// Data you attached when playing it; returned unchanged in events.
    #[serde(default)]
    pub user_data: Value,
}

/// The description of a [`Track`].
// lavalink: lavalink.dev/api/rest, "Track Info".
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct TrackInfo {
    /// The identifier at its source (such as a video ID).
    pub identifier: String,
    /// Whether the player can seek in it.
    #[serde(default)]
    pub is_seekable: bool,
    /// The author or artist.
    #[serde(default)]
    pub author: String,
    /// Its length; meaningless for a stream.
    #[serde(with = "millis", default)]
    pub length: Duration,
    /// Whether it is a live stream (no end, no seeking).
    #[serde(default)]
    pub is_stream: bool,
    /// Where playback starts.
    #[serde(with = "millis", default)]
    pub position: Duration,
    /// The title.
    #[serde(default)]
    pub title: String,
    /// Its address, when it has one.
    #[serde(default)]
    pub uri: Option<String>,
    /// The address of its artwork, when it has one.
    #[serde(default)]
    pub artwork_url: Option<String>,
    /// Its International Standard Recording Code, when known.
    #[serde(default)]
    pub isrc: Option<String>,
    /// The name of the source manager that loaded it (`youtube`,
    /// `soundcloud`, `http`, ...).
    #[serde(default)]
    pub source_name: String,
}

/// The answer to `GET /v4/loadtracks`.
///
/// Which variant arrives depends on the identifier: a link to one track
/// gives [`Track`](Self::Track), a playlist link
/// [`Playlist`](Self::Playlist), a search prefix such as `ytsearch:`
/// [`Search`](Self::Search).
// lavalink: lavalink.dev/api/rest, "Track Loading Result": loadType is
// track, playlist, search, empty or error, with matching data.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum LoadResult {
    /// One track.
    Track(Box<Track>),
    /// A playlist.
    Playlist(Playlist),
    /// Search results, best match first; may be empty.
    Search(Vec<Track>),
    /// Nothing matched the identifier.
    Empty,
    /// Loading failed.
    Error(Exception),
    /// A result type this version does not know (a newer Lavalink or a
    /// plugin), with its raw data.
    #[non_exhaustive]
    Unknown {
        /// The `loadType`.
        load_type: String,
        /// The `data`.
        data: Value,
    },
}

impl LoadResult {
    /// The tracks of the result, in order: one for a track, all for a
    /// playlist or search, none otherwise. To add what a member asked for to
    /// a queue, use [`playlist_or_first`](Self::playlist_or_first), which
    /// takes only one match of a search.
    pub fn tracks(&self) -> &[Track] {
        match self {
            Self::Track(track) => std::slice::from_ref(&**track),
            Self::Playlist(playlist) => &playlist.tracks,
            Self::Search(tracks) => tracks,
            _ => &[],
        }
    }

    /// The track to play for the result: the track, the playlist's
    /// selected track (or its first), or the best search match.
    pub fn first(&self) -> Option<&Track> {
        match self {
            Self::Playlist(playlist) => playlist.selected().or(playlist.tracks.first()),
            other => other.tracks().first(),
        }
    }

    /// What a member who asked for this wants to hear: the whole playlist, or
    /// else the track or the best search match alone. Empty when nothing was
    /// found.
    ///
    /// A playlist starts at its beginning, also when the link pointed at one
    /// of its tracks ([`Playlist::selected`]).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(lavalink: rda_lavalink::Lavalink, player: rda_lavalink::Player, query: &str)
    /// # -> Result<(), rda_lavalink::Error> {
    /// let found = lavalink.load(query).await?;
    /// match found.playlist_or_first() {
    ///     [] => println!("nothing found"),
    ///     tracks => {
    ///         player.enqueue_all(tracks.to_vec()).await?;
    ///         println!("added {} tracks", tracks.len());
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    pub fn playlist_or_first(&self) -> &[Track] {
        match self {
            Self::Playlist(playlist) => &playlist.tracks,
            other => {
                let first = other.first().map(std::slice::from_ref);
                first.unwrap_or_default()
            }
        }
    }
}

impl<'de> Deserialize<'de> for LoadResult {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Raw {
            load_type: String,
            #[serde(default)]
            data: Value,
        }
        let raw = Raw::deserialize(deserializer)?;
        let parse = |data: Value| -> Result<Self, serde_json::Error> {
            Ok(match raw.load_type.as_str() {
                "track" => Self::Track(serde_json::from_value(data)?),
                "playlist" => Self::Playlist(serde_json::from_value(data)?),
                "search" => Self::Search(serde_json::from_value(data)?),
                "empty" => Self::Empty,
                "error" => Self::Error(serde_json::from_value(data)?),
                _ => Self::Unknown {
                    load_type: raw.load_type.clone(),
                    data,
                },
            })
        };
        parse(raw.data).map_err(serde::de::Error::custom)
    }
}

/// A playlist from a [`LoadResult`].
// lavalink: lavalink.dev/api/rest, "Playlist Result Data" and "Playlist
// Info".
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Playlist {
    /// Its name and selected track.
    pub info: PlaylistInfo,
    /// Extra data from Lavalink plugins.
    #[serde(default)]
    pub plugin_info: Value,
    /// Its tracks, in order.
    #[serde(default)]
    pub tracks: Vec<Track>,
}

impl Playlist {
    /// The track the link pointed at, if it named one.
    pub fn selected(&self) -> Option<&Track> {
        self.tracks.get(self.info.selected_track?)
    }
}

/// The name of a [`Playlist`] and its selected track.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PlaylistInfo {
    /// The playlist's name.
    #[serde(default)]
    pub name: String,
    /// The index in [`Playlist::tracks`] of the track the link pointed at;
    /// `None` when it pointed at the playlist only.
    #[serde(deserialize_with = "selection", default)]
    pub selected_track: Option<usize>,
}

/// Reads an index, where `-1` means none.
fn selection<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<usize>, D::Error> {
    let index = Option::<i64>::deserialize(deserializer)?;
    Ok(index.and_then(|index| usize::try_from(index).ok()))
}

/// Why loading or playing a track failed, from Lavalink.
// lavalink: lavalink.dev/api/websocket, "Exception Object": message,
// severity, cause, causeStackTrace.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct Exception {
    /// The message, when there is one.
    #[serde(default)]
    pub message: Option<String>,
    /// How bad it is.
    #[serde(default)]
    pub severity: Severity,
    /// The cause, as Lavalink describes it.
    #[serde(default)]
    pub cause: String,
    /// The stack trace of the cause, for the log; `None` from a node that
    /// does not send it.
    #[serde(default)]
    pub cause_stack_trace: Option<String>,
}

impl fmt::Display for Exception {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.message {
            Some(message) => write!(f, "{message} ({:?}; {})", self.severity, self.cause),
            None => write!(f, "{} ({:?})", self.cause, self.severity),
        }
    }
}

/// The severity of an [`Exception`].
// lavalink: lavalink.dev/api/websocket, "Severity": common, suspicious,
// fault.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Severity {
    /// An expected failure, such as an unavailable video; the message is
    /// fit for users.
    Common,
    /// A failure with an unclear cause, such as an unexpected response
    /// from the source.
    Suspicious,
    /// A bug or an unknown failure; check the Lavalink logs.
    #[default]
    Fault,
    /// A severity this version does not know.
    Unknown(String),
}

impl<'de> Deserialize<'de> for Severity {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Ok(match name.as_str() {
            "common" => Self::Common,
            "suspicious" => Self::Suspicious,
            "fault" => Self::Fault,
            _ => Self::Unknown(name),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::model::fixtures::track_json;

    #[test]
    fn every_load_type_parses() {
        let track: LoadResult =
            serde_json::from_value(json!({"loadType": "track", "data": track_json("a")})).unwrap();
        assert_eq!(track.first().unwrap().info.length, Duration::from_secs(215));
        assert_eq!(track.playlist_or_first(), track.tracks());

        let playlist: LoadResult = serde_json::from_value(json!({"loadType": "playlist", "data": {
            "info": {"name": "Mix", "selectedTrack": 1},
            "pluginInfo": {},
            "tracks": [track_json("a"), track_json("b")]
        }}))
        .unwrap();
        assert_eq!(playlist.tracks().len(), 2);
        assert_eq!(playlist.playlist_or_first(), playlist.tracks());
        assert_eq!(
            playlist.first().unwrap().info.title,
            "b",
            "the selected track"
        );

        let search: LoadResult = serde_json::from_value(json!({"loadType": "search", "data": [
            track_json("c"), track_json("d")
        ]}))
        .unwrap();
        assert_eq!(search.first().unwrap().info.title, "c");
        assert_eq!(search.playlist_or_first(), &search.tracks()[..1]);

        let empty: LoadResult =
            serde_json::from_value(json!({"loadType": "empty", "data": {}})).unwrap();
        assert_eq!(empty, LoadResult::Empty);
        assert!(empty.first().is_none() && empty.playlist_or_first().is_empty());

        let error: LoadResult = serde_json::from_value(json!({"loadType": "error", "data": {
            "message": "Video unavailable", "severity": "common", "cause": "Exception"
        }}))
        .unwrap();
        let LoadResult::Error(exception) = error else {
            panic!("an error");
        };
        assert_eq!(exception.severity, Severity::Common);
        assert!(exception.to_string().contains("Video unavailable"));
    }

    #[test]
    fn unknown_types_and_severities_do_not_fail() {
        let unknown: LoadResult =
            serde_json::from_value(json!({"loadType": "album", "data": {"x": 1}})).unwrap();
        assert!(
            matches!(unknown, LoadResult::Unknown { ref load_type, .. } if load_type == "album")
        );
        let severity: Severity = serde_json::from_value(json!("odd")).unwrap();
        assert_eq!(severity, Severity::Unknown("odd".into()));
    }

    #[test]
    fn a_playlist_without_selection_plays_its_first_track() {
        let playlist: Playlist = serde_json::from_value(json!({
            "info": {"name": "Mix", "selectedTrack": -1},
            "tracks": [track_json("a")]
        }))
        .unwrap();
        assert!(playlist.selected().is_none());
        assert_eq!(
            LoadResult::Playlist(playlist).first().unwrap().info.title,
            "a"
        );
    }

    #[test]
    fn tracks_round_trip() {
        let track: Track = serde_json::from_value(track_json("a")).unwrap();
        let again: Track = serde_json::from_value(serde_json::to_value(&track).unwrap()).unwrap();
        assert_eq!(track, again);
    }
}
