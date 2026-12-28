//! [`FakeLavalink`]: a Lavalink server for tests, without a server and
//! without Discord (feature `test-util`).
//!
//! It gives a [`Lavalink`] like the real one: loads, joins, moves, the queue,
//! volumes, filters and events work as with a real server. Only nothing is
//! sent, and time does not pass by itself: a track plays until the test says
//! that it has ended, so a test of a long queue takes no time.
//!
//! Bots get it from `rda-test` (feature `lavalink`) as `rda_test::lavalink`.
//!
//! # Examples
//!
//! ```
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use rda_lavalink::testing::FakeLavalink;
//! use rda_model::id::{ChannelId, GuildId};
//!
//! let fake = FakeLavalink::new();
//! let guild = GuildId::new(1).unwrap();
//!
//! // What the bot does, with `fake.lavalink()` as its `State<Lavalink>`:
//! let lavalink = fake.lavalink();
//! let player = lavalink.join(guild, ChannelId::new(2).unwrap()).await?;
//! for title in ["Ode to Joy", "The Blue Danube"] {
//!     let found = lavalink.load(title).await?;
//!     player.enqueue(found.first().unwrap().clone()).await?;
//! }
//!
//! // What the test does:
//! assert_eq!(fake.next_track(1).await.info.title, "Ode to Joy");
//! fake.finish(1).await;
//! assert_eq!(fake.next_track(1).await.info.title, "The Blue Danube");
//! fake.kick(1);
//! assert!(lavalink.player(guild).is_none());
//! # Ok(()) }
//! ```

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use bytes::Bytes;
use http::{Method, Request, Response, StatusCode};
use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_http::transport::{Transport, TransportError, TransportErrorKind};
use rda_model::gateway::VoiceServerUpdate;
use rda_model::gateway::voice::{
    VoiceConnector, VoiceSendError, VoiceShardSender, VoiceStateRequest,
};
use rda_model::id::marker::{ChannelMarker, GuildMarker};
use rda_model::id::{ChannelId, GuildId, ToId, UserId};
use rda_model::voice::VoiceState;
use rda_rt::tokio::RealClock;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::client::{Inner, Lavalink};
use crate::fake_rest::{apply, decode, error, new_player};
use crate::model::message::Incoming;
use crate::model::player::PlayerInfo;
use crate::model::track::Track;
use crate::node::{NodeConfig, Signal};

/// How long [`FakeLavalink::next_track`] waits.
const PATIENCE: Duration = Duration::from_secs(10);

/// How long a track is that no test gave a length.
const LENGTH: Duration = Duration::from_secs(180);

/// The bot in the voice states.
const BOT: UserId = match UserId::new(1) {
    Some(id) => id,
    None => unreachable!(),
};

/// A Lavalink server for a test; see the [module](self). Clones share it.
///
/// # What it finds
///
/// [`Lavalink::load`] finds one track for every identifier, which has the
/// identifier as its title. A search (`ytsearch:Ode to Joy`) finds one track
/// with the title that was searched for. [`serve`](Self::serve),
/// [`serve_playlist`](Self::serve_playlist) and
/// [`fail_load`](Self::fail_load) change that for one identifier.
///
/// Servers and channels are plain numbers here, as in the rest of
/// `rda-test`. The methods panic for the number 0, which is no ID.
#[derive(Clone)]
pub struct FakeLavalink {
    lavalink: Lavalink,
    server: Arc<Server>,
}

impl fmt::Debug for FakeLavalink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeLavalink")
            .field("lavalink", &self.lavalink)
            .finish_non_exhaustive()
    }
}

impl Default for FakeLavalink {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeLavalink {
    /// A server with one connected node, called `test`, that every join
    /// succeeds on.
    ///
    /// # Panics
    ///
    /// Panics when the client cannot be built. It needs nothing from outside,
    /// so that is a bug.
    #[must_use]
    pub fn new() -> Self {
        let server = Arc::new(Server::default());
        let lavalink = Lavalink::builder()
            .node(NodeConfig::new("test", "lavalink.invalid", "test"))
            .user_id(BOT)
            .transport(Arc::clone(&server) as Arc<dyn Transport>)
            .fake()
            .build()
            .expect("a client with a node and a transport can be built");
        let _ = server.client.set(Arc::downgrade(&lavalink.inner));
        lavalink.pretend(Arc::clone(&server) as Arc<dyn VoiceShardSender>);
        lavalink.pretend_connected(server.new_session());
        Self { lavalink, server }
    }

    /// The client to give to the bot, as the state of a router or with
    /// `ClientBuilder::lavalink`. A client it is given to does not ask
    /// Discord for voice.
    #[must_use]
    pub fn lavalink(&self) -> Lavalink {
        self.lavalink.clone()
    }

    /// A track to give to [`serve`](Self::serve), or straight to a
    /// [`Player`](crate::Player). The fields of its
    /// [`info`](Track::info) can be changed; the server itself only knows
    /// the title and the length given here.
    #[must_use]
    pub fn track(title: &str, length: Duration) -> Track {
        read(track_json(&format!("{}:{title}", length.as_millis())))
    }

    /// Lets [`Lavalink::load`] find `tracks` for `identifier`: nothing
    /// ([`LoadResult::Empty`](crate::model::LoadResult::Empty)) for no
    /// track, the [`Track`](crate::model::LoadResult::Track) for one, and a
    /// [`Search`](crate::model::LoadResult::Search) for several. An
    /// identifier with a search prefix, such as `ytsearch:`, always gives a
    /// search or nothing.
    pub fn serve(&self, identifier: &str, tracks: impl IntoIterator<Item = Track>) {
        let tracks: Vec<Value> = tracks.into_iter().map(|track| json!(track)).collect();
        let found = match tracks.as_slice() {
            [] => json!({"loadType": "empty", "data": {}}),
            [track] if search(identifier).is_none() => {
                json!({"loadType": "track", "data": track})
            }
            tracks => json!({"loadType": "search", "data": tracks}),
        };
        self.server.serve(identifier, found);
    }

    /// Lets [`Lavalink::load`] find the playlist `name` with `tracks` for
    /// `identifier`.
    pub fn serve_playlist(
        &self,
        identifier: &str,
        name: &str,
        tracks: impl IntoIterator<Item = Track>,
    ) {
        let tracks: Vec<Track> = tracks.into_iter().collect();
        let playlist = json!({
            "info": {"name": name, "selectedTrack": -1}, "pluginInfo": {}, "tracks": tracks,
        });
        self.server.serve(
            identifier,
            json!({"loadType": "playlist", "data": playlist}),
        );
    }

    /// Lets [`Lavalink::load`] answer `identifier` with
    /// [`LoadResult::Error`](crate::model::LoadResult::Error), as for a
    /// video that is not available.
    pub fn fail_load(&self, identifier: &str, message: &str) {
        self.server.serve(
            identifier,
            json!({"loadType": "error", "data": exception(message)}),
        );
    }

    /// Lets Discord not answer joins and moves from now on, as when the bot
    /// may not connect to the channel: [`Lavalink::join`] fails with
    /// [`Error::VoiceTimeout`](crate::Error::VoiceTimeout) after 10 seconds,
    /// which a test on a paused clock does not notice. `false` makes them
    /// work again.
    pub fn refuse_joins(&self, refuse: bool) {
        self.server.silent.store(refuse, Ordering::SeqCst);
    }

    /// The next track that starts in `guild`, or has started since the last
    /// time this was asked.
    ///
    /// # Panics
    ///
    /// When none starts within 10 seconds.
    pub async fn next_track(&self, guild: impl ToId<GuildMarker>) -> Track {
        let guild = guild.to_id();
        let find = async {
            loop {
                let started = self.server.started.notified();
                let next =
                    (self.server.lock().started.get_mut(&guild)).and_then(VecDeque::pop_front);
                if let Some(track) = next {
                    return track;
                }
                started.await;
            }
        };
        tokio::select! {
            track = find => track,
            () = RealClock::new().sleep(PATIENCE) => {
                panic!("no track started in guild {guild} within {PATIENCE:?}")
            }
        }
    }

    /// The player of `guild` as the server has it, with its volume, its
    /// filters, its position and whether it is paused. `None` without one.
    pub fn player(&self, guild: impl ToId<GuildMarker>) -> Option<PlayerInfo> {
        self.server
            .lock()
            .players
            .get(&guild.to_id())
            .cloned()
            .map(read)
    }

    /// Lets the track that plays in `guild` come to its end
    /// ([`TrackEndReason::Finished`](crate::model::TrackEndReason::Finished)),
    /// unless it is paused.
    pub async fn finish(&self, guild: impl ToId<GuildMarker>) {
        let guild = guild.to_id();
        if let Some(track) = self.server.end(guild) {
            self.report([track_end(guild, &track, "finished")]).await;
        }
    }

    /// Lets the track that plays in `guild` fail with `message`
    /// ([`Event::TrackException`](crate::model::Event::TrackException), then
    /// [`TrackEndReason::LoadFailed`](crate::model::TrackEndReason::LoadFailed)),
    /// unless it is paused.
    pub async fn fail(&self, guild: impl ToId<GuildMarker>, message: &str) {
        let guild = guild.to_id();
        if let Some(track) = self.server.end(guild) {
            let failed = json!({
                "op": "event", "type": "TrackExceptionEvent", "guildId": guild,
                "track": track, "exception": exception(message),
            });
            self.report([failed, track_end(guild, &track, "loadFailed")])
                .await;
        }
    }

    /// Lets the track in `guild` play for `time`, to see positions. It
    /// finishes when that reaches its end, and the next one of the queue
    /// starts at its beginning. Does nothing while the player is paused.
    pub async fn play_for(&self, guild: impl ToId<GuildMarker>, time: Duration) {
        let guild = guild.to_id();
        match self.server.advance(guild, time) {
            Some(Advance::To(state)) => {
                self.report([json!({"op": "playerUpdate", "guildId": guild, "state": state})])
                    .await;
            }
            Some(Advance::End) => self.finish(guild).await,
            None => {}
        }
    }

    /// Takes the bot out of its channel in `guild`, as a moderator does: its
    /// player is gone
    /// ([`LavalinkEvent::PlayerDisconnected`](crate::LavalinkEvent::PlayerDisconnected)).
    pub fn kick(&self, guild: impl ToId<GuildMarker>) {
        self.server.voice_state(guild.to_id(), None);
    }

    /// Moves the bot to `channel` in `guild`, as a moderator does.
    pub fn move_to(&self, guild: impl ToId<GuildMarker>, channel: impl ToId<ChannelMarker>) {
        let guild = guild.to_id();
        self.server.voice_state(guild, Some(channel.to_id()));
        self.server.voice_server(guild);
    }

    /// Stops the server: requests and joins fail until
    /// [`come_back`](Self::come_back), and it forgets its players.
    pub async fn go_down(&self) {
        {
            let mut state = self.server.lock();
            state.down = true;
            state.players.clear();
        }
        self.lavalink.pretend_session(None).await;
    }

    /// Starts the server again after [`go_down`](Self::go_down). The client
    /// sends it the players it had, so what played starts again
    /// ([`next_track`](Self::next_track)) where it was.
    pub async fn come_back(&self) {
        self.server.lock().down = false;
        let session = self.server.new_session();
        self.lavalink.pretend_session(Some(session)).await;
    }

    async fn report(&self, messages: impl IntoIterator<Item = Value>) {
        self.lavalink.report(messages.into_iter().map(signal)).await;
    }
}

/// The server and Discord behind it.
#[derive(Default)]
struct Server {
    client: OnceLock<Weak<Inner>>,
    state: Mutex<State>,
    /// Wakes those who wait for a track.
    started: Notify,
    /// Joins get no answer.
    silent: AtomicBool,
    /// Numbers the voice tokens and the sessions.
    numbers: AtomicU64,
}

#[derive(Default)]
struct State {
    down: bool,
    /// The load results by identifier.
    served: HashMap<String, Value>,
    /// The players as the REST API gives them, with `endTime` where they
    /// have one.
    players: HashMap<GuildId, Value>,
    /// What started and was not asked for yet.
    started: HashMap<GuildId, VecDeque<Track>>,
}

/// What time does to a player.
enum Advance {
    /// It plays on, with this state.
    To(Value),
    /// The track is over.
    End,
}

impl Server {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn client(&self) -> Option<Lavalink> {
        let inner = self.client.get()?.upgrade()?;
        Some(Lavalink { inner })
    }

    fn new_session(&self) -> String {
        format!("session-{}", self.numbers.fetch_add(1, Ordering::Relaxed))
    }

    fn serve(&self, identifier: &str, found: Value) {
        self.lock().served.insert(identifier.to_owned(), found);
    }

    /// Takes the track away that plays in `guild`.
    fn end(&self, guild: GuildId) -> Option<Value> {
        let mut state = self.lock();
        let player = state.players.get_mut(&guild)?;
        if player["paused"] == true || player["track"].is_null() {
            return None;
        }
        player["state"]["position"] = json!(0);
        Some(player["track"].take())
    }

    fn advance(&self, guild: GuildId, time: Duration) -> Option<Advance> {
        let mut state = self.lock();
        let player = state.players.get_mut(&guild)?;
        if player["paused"] == true || player["track"].is_null() {
            return None;
        }
        let millis = |value: &Value| value.as_u64().unwrap_or(0);
        let time = u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        let position = millis(&player["state"]["position"]).saturating_add(time);
        let end = match player.get("endTime").and_then(Value::as_u64) {
            Some(end) => end,
            None => millis(&player["track"]["info"]["length"]),
        };
        if position >= end {
            return Some(Advance::End);
        }
        player["state"]["position"] = json!(position);
        Some(Advance::To(player["state"].clone()))
    }

    /// Tells the client where the bot is.
    // discord: resources/voice.mdx, "Voice State Object".
    fn voice_state(&self, guild: GuildId, channel: Option<ChannelId>) {
        let state: VoiceState = read(json!({
            "guild_id": guild, "channel_id": channel, "user_id": BOT.to_string(),
            "session_id": "test", "deaf": false, "mute": false, "self_deaf": true,
            "self_mute": false, "self_video": false, "suppress": false,
            "request_to_speak_timestamp": null,
        }));
        if let Some(client) = self.client() {
            client.on_voice_state(&state);
        }
    }

    // discord: developers/events/gateway-events.mdx, "Voice Server Update".
    fn voice_server(&self, guild: GuildId) {
        let token = self.numbers.fetch_add(1, Ordering::Relaxed);
        let update: VoiceServerUpdate = read(json!({
            "guild_id": guild, "token": format!("token-{token}"), "endpoint": "voice.invalid",
        }));
        if let Some(client) = self.client() {
            client.on_voice_server(&update);
        }
    }

    /// Answers a request. The messages are what the websocket reports about
    /// it.
    fn answer(&self, request: &Request<Bytes>) -> (StatusCode, Value, Vec<Value>) {
        let query = |name: &str| {
            let query = request.uri().query().unwrap_or_default();
            let mut pairs = query.split('&').filter_map(|pair| pair.split_once('='));
            pairs
                .find(|(key, _)| *key == name)
                .map(|(_, value)| decode(value))
                .unwrap_or_default()
        };
        let body: Value = serde_json::from_slice(request.body()).unwrap_or(Value::Null);
        let not_a_track = || (StatusCode::BAD_REQUEST, error(400, "Not a track"));
        let path: Vec<&str> = request.uri().path().split('/').collect();
        // lavalink: lavalink.dev/api/rest.
        let (status, answer) = match (request.method(), path.as_slice()) {
            (&Method::GET, ["", "v4", "loadtracks"]) => {
                let identifier = query("identifier");
                let served = self.lock().served.get(&identifier).cloned();
                (StatusCode::OK, served.unwrap_or_else(|| load(&identifier)))
            }
            (&Method::GET, ["", "v4", "decodetrack"]) => match decoded(&query("encodedTrack")) {
                Some(track) => (StatusCode::OK, track),
                None => not_a_track(),
            },
            (&Method::POST, ["", "v4", "decodetracks"]) => {
                let tracks = body.as_array().into_iter().flatten();
                let tracks: Option<Vec<Value>> = tracks
                    .map(|track| track.as_str().and_then(decoded))
                    .collect();
                match tracks {
                    Some(tracks) => (StatusCode::OK, Value::Array(tracks)),
                    None => not_a_track(),
                }
            }
            (&Method::PATCH, ["", "v4", "sessions", _, "players", guild]) => {
                return self.update(guild, &body);
            }
            (&Method::DELETE, ["", "v4", "sessions", _, "players", guild]) => {
                if let Ok(guild) = guild.parse() {
                    self.lock().players.remove(&guild);
                }
                (StatusCode::NO_CONTENT, Value::Null)
            }
            _ => (StatusCode::NOT_FOUND, error(404, "Not Found")),
        };
        (status, answer, Vec::new())
    }

    /// Changes the player of `guild`.
    fn update(&self, name: &str, update: &Value) -> (StatusCode, Value, Vec<Value>) {
        let refused = |message| (StatusCode::BAD_REQUEST, error(400, message), Vec::new());
        let Ok(guild) = name.parse::<GuildId>() else {
            return refused("Not a guild");
        };
        if let Some(encoded) = update["track"]["encoded"].as_str()
            && decoded(encoded).is_none()
        {
            return refused("Not a track");
        }
        let mut state = self.lock();
        let player = state
            .players
            .entry(guild)
            .or_insert_with(|| new_player(name));
        let before = player["track"].clone();
        apply(player, update, |track| {
            decoded(track).unwrap_or_else(|| loaded(track))
        });
        if !player["voice"]["token"].as_str().unwrap_or("").is_empty() {
            player["state"]["connected"] = json!(true);
            player["state"]["ping"] = json!(1);
        }
        let mut messages = Vec::new();
        if update.get("track").is_some() {
            if update.get("position").is_none() {
                player["state"]["position"] = json!(0);
            }
            player["endTime"] = Value::Null;
            let track = player["track"].clone();
            // lavalink: lavalink.dev/api/websocket, "Track End Reason".
            if !before.is_null() {
                let reason = if track.is_null() {
                    "stopped"
                } else {
                    "replaced"
                };
                messages.push(track_end(guild, &before, reason));
            }
            if !track.is_null() {
                messages.push(json!({
                    "op": "event", "type": "TrackStartEvent", "guildId": guild, "track": track,
                }));
            }
        }
        if let Some(end) = update.get("endTime") {
            player["endTime"] = end.clone();
        }
        let player = player.clone();
        if update["track"].is_object() && !player["track"].is_null() {
            let started = state.started.entry(guild).or_default();
            started.push_back(read(player["track"].clone()));
            self.started.notify_waiters();
        }
        (StatusCode::OK, player, messages)
    }
}

impl VoiceShardSender for Server {
    fn update_voice_state(&self, state: VoiceStateRequest) -> Result<(), VoiceSendError> {
        let (guild, channel) = (state.guild_id, state.channel_id);
        if channel.is_none() || !self.silent.load(Ordering::SeqCst) {
            self.voice_state(guild, channel);
            if channel.is_some() {
                self.voice_server(guild);
            }
        }
        Ok(())
    }

    fn shard_of(&self, _: GuildId) -> Option<u32> {
        Some(0)
    }
}

impl Transport for Server {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> BoxFuture<'static, Result<Response<Bytes>, TransportError>> {
        if self.lock().down {
            let error = TransportError::new(TransportErrorKind::Connect, None);
            return Box::pin(async { Err(error) });
        }
        let (status, body, messages) = self.answer(&request);
        let client = self.client();
        Box::pin(async move {
            // Before the answer, so that the bot has seen them when its
            // request is done and a test need not wait for them.
            if let Some(client) = client
                && !messages.is_empty()
            {
                client.report(messages.into_iter().map(signal)).await;
            }
            let body = match body {
                Value::Null => Bytes::new(),
                body => Bytes::from(body.to_string()),
            };
            let mut response = Response::new(body);
            *response.status_mut() = status;
            Ok(response)
        })
    }
}

/// A message of the websocket.
fn signal(message: Value) -> Signal {
    let message = Incoming::parse(&message.to_string()).expect("a valid Lavalink message");
    Signal::Message { node: 0, message }
}

/// Reads what this module wrote.
fn read<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("valid test data")
}

fn track_end(guild: GuildId, track: &Value, reason: &str) -> Value {
    json!({
        "op": "event", "type": "TrackEndEvent", "guildId": guild, "track": track,
        "reason": reason,
    })
}

fn exception(message: &str) -> Value {
    json!({"message": message, "severity": "common", "cause": message, "causeStackTrace": ""})
}

/// What is found without [`FakeLavalink::serve`].
fn load(identifier: &str) -> Value {
    match search(identifier) {
        Some(title) => json!({"loadType": "search", "data": [loaded(title)]}),
        None => json!({"loadType": "track", "data": loaded(identifier)}),
    }
}

/// What `identifier` searches for, if it is a search: a prefix such as
/// `ytsearch:`.
fn search(identifier: &str) -> Option<&str> {
    let (prefix, query) = identifier.split_once(':')?;
    prefix.ends_with("search").then_some(query)
}

fn loaded(title: &str) -> Value {
    track_json(&format!("{}:{title}", LENGTH.as_millis()))
}

/// The track of an encoded form, which is its length and its title here.
fn decoded(encoded: &str) -> Option<Value> {
    let (length, _) = encoded.split_once(':')?;
    length.parse::<u64>().ok()?;
    Some(track_json(encoded))
}

// lavalink: lavalink.dev/api/rest, "Track".
fn track_json(encoded: &str) -> Value {
    let (length, title) = encoded.split_once(':').unwrap_or_default();
    json!({
        "encoded": encoded,
        "info": {
            "identifier": title, "isSeekable": true, "author": "Test Artist",
            "length": length.parse::<u64>().unwrap_or(0), "isStream": false, "position": 0,
            "title": title, "uri": null, "artworkUrl": null, "isrc": null, "sourceName": "test",
        },
        "pluginInfo": {}, "userData": {},
    })
}

#[cfg(test)]
mod tests;
