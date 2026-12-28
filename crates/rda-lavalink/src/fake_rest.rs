//! What both fake nodes, the one for this crate's own tests and the one of
//! `testing`, know about Lavalink's REST API.

use serde_json::{Value, json};

/// The body of an error answer.
pub(crate) fn error(status: u16, message: &str) -> Value {
    json!({"timestamp": 0, "status": status, "error": message, "message": message, "path": "/"})
}

/// A player as a node makes it.
pub(crate) fn new_player(guild: &str) -> Value {
    json!({"guildId": guild, "track": null, "volume": 100, "paused": false,
           "state": {"time": 0, "position": 0, "connected": false, "ping": -1},
           "voice": {"token": "", "endpoint": "", "sessionId": ""}, "filters": {}})
}

/// Applies a player update the way Lavalink does. `track` reads a track from
/// its encoded form or its identifier.
pub(crate) fn apply(player: &mut Value, update: &Value, track: impl Fn(&str) -> Value) {
    if let Some(new) = update.get("track") {
        player["track"] = match (new.get("encoded"), new.get("identifier")) {
            (Some(Value::String(encoded)), _) => {
                let mut track = track(encoded);
                if let Some(data) = new.get("userData") {
                    track["userData"] = data.clone();
                }
                track
            }
            (_, Some(Value::String(identifier))) => track(identifier),
            _ => Value::Null,
        };
    }
    for key in ["volume", "paused", "filters", "voice"] {
        if let Some(value) = update.get(key) {
            player[key] = value.clone();
        }
    }
    if let Some(position) = update.get("position") {
        player["state"]["position"] = position.clone();
    }
}

/// Undoes the percent-encoding of a query value.
pub(crate) fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let code = (bytes[i] == b'%')
            .then(|| value.get(i + 1..i + 3))
            .flatten()
            .and_then(|code| u8::from_str_radix(code, 16).ok());
        out.push(code.unwrap_or(bytes[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}
