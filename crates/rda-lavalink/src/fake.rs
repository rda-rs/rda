//! A fake Lavalink node for the tests: the REST API behind a
//! [`Transport`], with enough behaviour to check what the client sends.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use rda_base::rt::BoxFuture;
use rda_http::transport::{Transport, TransportError, TransportErrorKind};
use serde_json::{Value, json};

use crate::model::fixtures::track_json;

/// The password every fake node expects.
pub(crate) const PASSWORD: &str = "youshallnotpass";

/// One request a fake node received.
#[derive(Clone, Debug)]
pub(crate) struct Recorded {
    pub(crate) method: Method,
    pub(crate) path: String,
    pub(crate) body: Value,
}

#[derive(Default)]
pub(crate) struct State {
    /// The session the websocket gave out; player paths must name it.
    pub(crate) session: Option<String>,
    /// The last `resuming` the client asked for.
    pub(crate) resuming: bool,
    /// Players by guild ID, as the node reports them.
    pub(crate) players: BTreeMap<String, Value>,
    pub(crate) requests: Vec<Recorded>,
    /// Refuse connections, like a node that is down.
    pub(crate) down: bool,
}

/// One fake node, known by its host name.
#[derive(Default)]
pub(crate) struct FakeNode {
    state: Mutex<State>,
}

impl FakeNode {
    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    /// The requests so far with `method` whose path starts with `prefix`.
    pub(crate) fn requests(&self, method: &Method, prefix: &str) -> Vec<Recorded> {
        self.state()
            .requests
            .iter()
            .filter(|r| r.method == method && r.path.starts_with(prefix))
            .cloned()
            .collect()
    }

    fn handle(&self, request: &Request<Bytes>) -> Result<(StatusCode, Value), TransportError> {
        let mut state = self.state();
        if state.down {
            return Err(TransportError::new(TransportErrorKind::Connect, None));
        }
        let path = request
            .uri()
            .path_and_query()
            .map_or("", |p| p.as_str())
            .to_owned();
        let body = serde_json::from_slice(request.body()).unwrap_or(Value::Null);
        state.requests.push(Recorded {
            method: request.method().clone(),
            path: path.clone(),
            body: body.clone(),
        });
        if request.headers().get("authorization").map(|v| v.as_bytes()) != Some(PASSWORD.as_bytes())
        {
            return Ok((StatusCode::UNAUTHORIZED, error(401, "Unauthorized")));
        }
        let segments: Vec<&str> = path.split('?').next().unwrap_or("").split('/').collect();
        let method = request.method();
        Ok(match (method, segments.as_slice()) {
            (&Method::GET, ["", "v4", "loadtracks"]) => {
                let identifier = decode(path.split("identifier=").nth(1).unwrap_or(""));
                (StatusCode::OK, load(&identifier))
            }
            (&Method::GET, ["", "v4", "info"]) => (
                StatusCode::OK,
                json!({"version": {"semver": "4.0.8", "major": 4, "minor": 0, "patch": 8},
                       "sourceManagers": ["http"], "filters": ["volume"], "plugins": []}),
            ),
            (&Method::GET, ["", "v4", "stats"]) => (
                StatusCode::OK,
                json!({"players": state.players.len(), "playingPlayers": 0, "uptime": 1,
                       "memory": {}, "cpu": {"cores": 1, "systemLoad": 0.1, "lavalinkLoad": 0.1}}),
            ),
            (_, ["", "v4", "sessions", session, ..])
                if state.session.as_deref() != Some(*session) =>
            {
                (StatusCode::NOT_FOUND, error(404, "Session not found"))
            }
            (&Method::PATCH, ["", "v4", "sessions", _]) => {
                state.resuming = body["resuming"].as_bool().unwrap_or(false);
                (StatusCode::OK, body)
            }
            (&Method::PATCH, ["", "v4", "sessions", _, "players", guild]) => {
                let player = state
                    .players
                    .entry((*guild).to_owned())
                    .or_insert_with(|| new_player(guild));
                apply(player, &body);
                (StatusCode::OK, player.clone())
            }
            (&Method::DELETE, ["", "v4", "sessions", _, "players", guild]) => {
                state.players.remove(*guild);
                (StatusCode::NO_CONTENT, Value::Null)
            }
            _ => (StatusCode::NOT_FOUND, error(404, "Not Found")),
        })
    }
}

fn error(status: u16, message: &str) -> Value {
    json!({"timestamp": 0, "status": status, "error": message, "message": message, "path": "/"})
}

fn new_player(guild: &str) -> Value {
    json!({"guildId": guild, "track": null, "volume": 100, "paused": false,
           "state": {"time": 0, "position": 0, "connected": false, "ping": -1},
           "voice": {"token": "", "endpoint": "", "sessionId": ""}, "filters": {}})
}

/// Applies a player update the way Lavalink does.
fn apply(player: &mut Value, update: &Value) {
    if let Some(track) = update.get("track") {
        player["track"] = match (track.get("encoded"), track.get("identifier")) {
            (Some(Value::String(encoded)), _) => {
                let mut track = track_json(encoded.trim_start_matches("enc-"));
                if let Some(data) = update["track"].get("userData") {
                    track["userData"] = data.clone();
                }
                track
            }
            (_, Some(Value::String(identifier))) => track_json(identifier),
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

/// The load result for an identifier: `empty`, `broken` and `ytsearch:`
/// prefixes behave specially; anything else is one track of that title.
fn load(identifier: &str) -> Value {
    if identifier == "empty" {
        json!({"loadType": "empty", "data": {}})
    } else if identifier == "broken" {
        json!({"loadType": "error", "data": {"message": "Unavailable", "severity": "common", "cause": "x"}})
    } else if let Some(query) = identifier.strip_prefix("ytsearch:") {
        json!({"loadType": "search", "data": [track_json(query), track_json(&format!("{query} 2"))]})
    } else {
        json!({"loadType": "track", "data": track_json(identifier)})
    }
}

fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            out.push(u8::from_str_radix(&value[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

/// The network of fake nodes: routes each request to the node of its host.
#[derive(Default)]
pub(crate) struct FakeNet {
    nodes: Mutex<HashMap<String, Arc<FakeNode>>>,
}

impl FakeNet {
    /// The node at `host`, made on first use.
    pub(crate) fn node(&self, host: &str) -> Arc<FakeNode> {
        Arc::clone(
            self.nodes
                .lock()
                .unwrap()
                .entry(host.to_owned())
                .or_default(),
        )
    }
}

impl Transport for FakeNet {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> BoxFuture<'static, Result<Response<Bytes>, TransportError>> {
        let host = request
            .uri()
            .authority()
            .map(|a| a.to_string())
            .unwrap_or_default();
        let node = self.node(&host);
        let result = node.handle(&request).map(|(status, body)| {
            let body = if body.is_null() {
                Bytes::new()
            } else {
                Bytes::from(body.to_string())
            };
            Response::builder().status(status).body(body).unwrap()
        });
        Box::pin(async move { result })
    }
}
