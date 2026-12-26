//! A fake Lavalink node for the tests: the REST API behind a
//! [`Transport`] and a real websocket server, with enough behaviour to
//! check what the client sends.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use std::future::poll_fn;
use std::pin::Pin;

use bytes::Bytes;
use futures_core::Stream;
use futures_sink::Sink;
use http::{Method, Request, Response, StatusCode};
use rda_base::rt::BoxFuture;
use rda_http::transport::{Transport, TransportError, TransportErrorKind};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_websockets::{Message, ServerBuilder};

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
    /// Player updates that play one of these encoded tracks are refused.
    pub(crate) refused: Vec<String>,
    /// How many of the next player updates that play a track fail with a
    /// 503, as from a proxy in front of a node that restarts.
    pub(crate) busy: usize,
    /// These encoded tracks fail to load: the node says so with an event
    /// before it answers the player update.
    pub(crate) broken: Vec<String>,
    /// Sessions given out so far.
    pub(crate) sessions: u32,
    /// The headers of each websocket connection, in order.
    pub(crate) connections: Vec<HashMap<String, String>>,
    /// How long the next player updates that carry a voice connection
    /// take before the node handles them, one entry per update; updates
    /// past the list are handled at once. A held update is neither
    /// recorded nor applied until its time is up.
    pub(crate) voice_delays: std::collections::VecDeque<std::time::Duration>,
    /// How many voice updates have been held back so far.
    pub(crate) voice_held: u32,
    /// Sends to the connected client; `None` closes the connection.
    outbox: Option<mpsc::UnboundedSender<Option<String>>>,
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

    /// Sends a message to the connected client, if any.
    pub(crate) fn push(&self, message: &Value) {
        if let Some(outbox) = &self.state().outbox {
            let _ = outbox.send(Some(message.to_string()));
        }
    }

    /// Closes the websocket connection; the session stays for a resume.
    pub(crate) fn drop_connection(&self) {
        if let Some(outbox) = self.state().outbox.take() {
            let _ = outbox.send(None);
        }
    }

    /// Takes the node down: closes the connection and refuses new ones and
    /// REST requests, and forgets the session, as a restarted node does.
    pub(crate) fn kill(&self) {
        self.drop_connection();
        let mut state = self.state();
        state.down = true;
        state.session = None;
        state.players.clear();
    }

    /// Whether a client is connected.
    pub(crate) fn is_connected(&self) -> bool {
        self.state().outbox.as_ref().is_some_and(|o| !o.is_closed())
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

    /// How long `request` is held back: the next of the
    /// [`voice_delays`](State::voice_delays) for a player update that
    /// carries a voice connection, else nothing.
    fn voice_delay(&self, request: &Request<Bytes>) -> std::time::Duration {
        let is_voice = request.method() == Method::PATCH
            && request.uri().path().contains("/players/")
            && serde_json::from_slice::<Value>(request.body())
                .is_ok_and(|body| !body["voice"].is_null());
        let mut state = self.state();
        if !is_voice {
            return std::time::Duration::ZERO;
        }
        match state.voice_delays.pop_front() {
            Some(delay) => {
                state.voice_held += 1;
                delay
            }
            None => std::time::Duration::ZERO,
        }
    }

    /// Whether `request` plays one of the [`broken`](State::broken) tracks.
    fn is_broken(&self, request: &Request<Bytes>) -> bool {
        let body: Value = serde_json::from_slice(request.body()).unwrap_or(Value::Null);
        let broken = &self.state().broken;
        let mut broken = broken.iter();
        broken.any(|track| body["track"]["encoded"] == track.as_str())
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
            (&Method::GET, ["", "v4", "decodetrack"]) => {
                let encoded = decode(path.split("encodedTrack=").nth(1).unwrap_or(""));
                decoded(&encoded)
            }
            (&Method::POST, ["", "v4", "decodetracks"]) => {
                let tracks = body.as_array().unwrap().iter();
                let tracks = tracks.map(|track| decoded(track.as_str().unwrap()).1);
                (StatusCode::OK, tracks.collect())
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
            (&Method::PATCH, ["", "v4", "sessions", _, "players", _])
                if state.busy > 0 && body["track"]["encoded"].is_string() =>
            {
                state.busy -= 1;
                (StatusCode::SERVICE_UNAVAILABLE, error(503, "Restarting"))
            }
            (&Method::PATCH, ["", "v4", "sessions", _, "players", _])
                if state
                    .refused
                    .iter()
                    .any(|track| body["track"]["encoded"] == track.as_str()) =>
            {
                (StatusCode::BAD_REQUEST, error(400, "Unplayable"))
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

/// The track of an encoded form, which begins with `enc-` here.
fn decoded(encoded: &str) -> (StatusCode, Value) {
    match encoded.strip_prefix("enc-") {
        Some(title) => (StatusCode::OK, track_json(title)),
        None => (StatusCode::BAD_REQUEST, error(400, "Not a track")),
    }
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

/// Waits until `condition` holds, for at most five seconds.
pub(crate) async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    use rda_base::time::Clock;

    let clock = rda_rt::tokio::RealClock::new();
    for _ in 0..500 {
        if condition() {
            return;
        }
        clock.sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

/// Serves one websocket connection of `node`.
async fn serve(node: Arc<FakeNode>, stream: tokio::net::TcpStream) {
    if node.state().down {
        return;
    }
    let Ok((request, mut socket)) = ServerBuilder::new().accept(stream).await else {
        return;
    };
    let headers: HashMap<String, String> = request
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                value.to_str().unwrap_or("").to_owned(),
            )
        })
        .collect();
    let (outbox, mut queued) = mpsc::unbounded_channel();
    let ready = {
        let mut state = node.state();
        state.connections.push(headers.clone());
        if headers.get("authorization").map(String::as_str) != Some(PASSWORD) {
            return;
        }
        // lavalink: lavalink.dev/api/websocket, "Resuming": a session
        // marked resumable is resumed when its ID comes in Session-Id.
        let offered = headers.get("session-id");
        let resumed = state.resuming && offered.is_some() && offered == state.session.as_ref();
        if !resumed {
            state.sessions += 1;
            state.session = Some(format!("session-{}", state.sessions));
            state.resuming = false;
            state.players.clear();
        }
        state.outbox = Some(outbox);
        json!({"op": "ready", "resumed": resumed, "sessionId": state.session})
    };
    if !send(&mut socket, ready.to_string()).await {
        return;
    }
    loop {
        tokio::select! {
            incoming = poll_fn(|cx| Pin::new(&mut socket).poll_next(cx)) => {
                if !matches!(incoming, Some(Ok(_))) {
                    return;
                }
            }
            queued = queued.recv() => match queued {
                Some(Some(text)) => {
                    if !send(&mut socket, text).await {
                        return;
                    }
                }
                _ => return,
            }
        }
    }
}

async fn send<S>(socket: &mut S, text: String) -> bool
where
    S: Sink<Message, Error = tokio_websockets::Error> + Unpin,
{
    poll_fn(|cx| Pin::new(&mut *socket).poll_ready(cx))
        .await
        .is_ok()
        && Pin::new(&mut *socket)
            .start_send(Message::text(text))
            .is_ok()
        && poll_fn(|cx| Pin::new(&mut *socket).poll_flush(cx))
            .await
            .is_ok()
}

/// The network of fake nodes: routes each request to the node of its host.
#[derive(Default)]
pub(crate) struct FakeNet {
    nodes: Mutex<HashMap<String, Arc<FakeNode>>>,
}

impl FakeNet {
    /// Starts a node with a websocket server on a free local port; returns
    /// its address (`127.0.0.1:port`) and the node.
    pub(crate) async fn start_node(self: &Arc<Self>) -> (String, Arc<FakeNode>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let node = self.node(&address);
        let serving = Arc::clone(&node);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(Arc::clone(&serving), stream));
            }
        });
        (address, node)
    }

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
        let delay = node.voice_delay(&request);
        Box::pin(async move {
            if !delay.is_zero() {
                use rda_base::time::Clock;
                rda_rt::tokio::RealClock::new().sleep(delay).await;
            }
            let answer = node.handle(&request);
            if node.is_broken(&request) {
                use rda_base::time::Clock;
                let path = request.uri().path();
                let guild = path.rsplit('/').next().unwrap_or_default();
                let player = node.state().players.get(guild).cloned();
                node.push(
                    &json!({"op": "event", "type": "TrackEndEvent", "guildId": guild,
                    "track": player.unwrap_or_default()["track"], "reason": "loadFailed"}),
                );
                rda_rt::tokio::RealClock::new()
                    .sleep(std::time::Duration::from_millis(200))
                    .await;
            }
            answer.map(|(status, body)| {
                let body = if body.is_null() {
                    Bytes::new()
                } else {
                    Bytes::from(body.to_string())
                };
                Response::builder().status(status).body(body).unwrap()
            })
        })
    }
}
