//! The REST API of one Lavalink node: loading tracks and changing players.
//!
//! [`Rest`] sends its requests through an RDA HTTP
//! [`Transport`], so tests can swap the
//! network for a fake node. Player paths need the node's session ID, which
//! the websocket's `ready` message gives; the node connection keeps
//! it and passes it in.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::{Method, Request, header};
use rda_http::transport::Transport;
use rda_model::id::GuildId;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::error::Error;
use crate::model::message::Stats;
use crate::model::player::{ErrorResponse, Info, PlayerInfo, PlayerUpdate};
use crate::model::track::{LoadResult, Track};

/// The REST client of one node. Cheap to clone.
#[derive(Clone)]
pub struct Rest {
    /// `http://host:port` or `https://host:port`, without a trailing slash.
    base: Arc<str>,
    password: Arc<str>,
    transport: Arc<dyn Transport>,
}

impl fmt::Debug for Rest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Rest")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl Rest {
    /// A client for the node at `base` (such as `http://localhost:2333`),
    /// authenticating with `password`, sending through `transport`.
    pub fn new(
        base: impl Into<String>,
        password: impl Into<String>,
        transport: Arc<dyn Transport>,
    ) -> Self {
        let base = base.into();
        Self {
            base: base.trim_end_matches('/').into(),
            password: password.into().into(),
            transport,
        }
    }

    /// Loads the tracks of `identifier`: a URL, or a search with a source
    /// prefix such as `ytsearch:` or `scsearch:` (which prefixes work
    /// depends on the node's sources and plugins).
    ///
    /// The node opens the URL. When members choose it, leave the `http` source
    /// of the node off: it opens any address the node can reach, also those
    /// inside your network.
    ///
    /// Nothing found is [`LoadResult::Empty`], and a source failure is
    /// [`LoadResult::Error`]: neither is an `Err`.
    ///
    /// # Errors
    ///
    /// [`Error`] when the request fails or the node answers with an error
    /// status.
    pub async fn load_tracks(&self, identifier: &str) -> Result<LoadResult, Error> {
        // lavalink: lavalink.dev/api/rest, "Track Loading":
        // GET /v4/loadtracks?identifier=...
        let path = format!("/v4/loadtracks?identifier={}", encode(identifier));
        self.json(Method::GET, &path, None).await
    }

    /// Reads the track in its [`encoded`](Track::encoded) form, such as one
    /// kept in a database.
    ///
    /// # Errors
    ///
    /// [`Error`] when the request fails, or the node cannot read the track,
    /// for example because the plugin of its source is missing.
    pub async fn decode_track(&self, encoded: &str) -> Result<Track, Error> {
        // lavalink: lavalink.dev/api/rest, "Track Decoding":
        // GET /v4/decodetrack?encodedTrack=...
        let path = format!("/v4/decodetrack?encodedTrack={}", encode(encoded));
        self.json(Method::GET, &path, None).await
    }

    /// Reads several tracks at once, like [`decode_track`](Self::decode_track).
    ///
    /// # Errors
    ///
    /// As [`decode_track`](Self::decode_track); one track the node cannot
    /// read fails the request.
    pub async fn decode_tracks<T: AsRef<str>>(&self, encoded: &[T]) -> Result<Vec<Track>, Error> {
        // lavalink: lavalink.dev/api/rest, "Track Decoding":
        // POST /v4/decodetracks with an array of encoded tracks.
        let encoded: Vec<&str> = encoded.iter().map(AsRef::as_ref).collect();
        let body = serde_json::to_vec(&encoded)?;
        self.json(Method::POST, "/v4/decodetracks", Some(body))
            .await
    }

    /// Changes the player of `guild` in `session`, creating it when it does
    /// not exist, and returns its new state. A track in the update replaces
    /// the one that is playing;
    /// [`update_player_unless_playing`](Self::update_player_unless_playing)
    /// leaves that alone.
    ///
    /// # Errors
    ///
    /// [`Error`] when the request fails or the node refuses the update
    /// (such as a session that no longer exists).
    pub async fn update_player(
        &self,
        session: &str,
        guild: GuildId,
        update: &PlayerUpdate,
    ) -> Result<PlayerInfo, Error> {
        self.patch_player(session, guild, update, false).await
    }

    /// Changes the player of `guild` in `session` as
    /// [`update_player`](Self::update_player) does, but a track in the update
    /// is ignored while another one plays.
    ///
    /// # Errors
    ///
    /// As [`update_player`](Self::update_player).
    pub async fn update_player_unless_playing(
        &self,
        session: &str,
        guild: GuildId,
        update: &PlayerUpdate,
    ) -> Result<PlayerInfo, Error> {
        self.patch_player(session, guild, update, true).await
    }

    async fn patch_player(
        &self,
        session: &str,
        guild: GuildId,
        update: &PlayerUpdate,
        no_replace: bool,
    ) -> Result<PlayerInfo, Error> {
        // lavalink: lavalink.dev/api/rest, "Update Player":
        // PATCH /v4/sessions/{sessionId}/players/{guildId}?noReplace=bool
        let path = format!(
            "/v4/sessions/{}/players/{guild}?noReplace={no_replace}",
            encode(session)
        );
        let body = serde_json::to_vec(update)?;
        self.json(Method::PATCH, &path, Some(body)).await
    }

    /// Destroys the player of `guild` in `session`: it stops and leaves the
    /// voice server. Destroying a player that does not exist succeeds.
    ///
    /// # Errors
    ///
    /// [`Error`] when the request fails.
    pub async fn destroy_player(&self, session: &str, guild: GuildId) -> Result<(), Error> {
        // lavalink: lavalink.dev/api/rest, "Destroy Player":
        // DELETE /v4/sessions/{sessionId}/players/{guildId}, 204 No Content.
        let path = format!("/v4/sessions/{}/players/{guild}", encode(session));
        match self.send(Method::DELETE, &path, None).await {
            Err(Error::Status { status: 404, .. }) => Ok(()),
            other => other.map(drop),
        }
    }

    /// Lets `session` be resumed for `resume_within` after its websocket
    /// closes: the node keeps it, with its players, for that long. With
    /// `None` the node drops both as soon as the websocket closes, as it does
    /// for a session that was never changed.
    ///
    /// # Errors
    ///
    /// [`Error`] when the request fails or the session does not exist.
    pub async fn update_session(
        &self,
        session: &str,
        resume_within: Option<Duration>,
    ) -> Result<(), Error> {
        // lavalink: lavalink.dev/api/rest, "Update Session":
        // PATCH /v4/sessions/{sessionId} with resuming and timeout (seconds).
        let path = format!("/v4/sessions/{}", encode(session));
        let body = serde_json::to_vec(&serde_json::json!({
            "resuming": resume_within.is_some(),
            "timeout": resume_within.unwrap_or_default().as_secs(),
        }))?;
        self.send(Method::PATCH, &path, Some(body)).await.map(drop)
    }

    /// What the node runs: version, sources, filters and plugins.
    ///
    /// # Errors
    ///
    /// [`Error`] when the request fails.
    pub async fn info(&self) -> Result<Info, Error> {
        // lavalink: lavalink.dev/api/rest, "Get Lavalink info": GET /v4/info.
        self.json(Method::GET, "/v4/info", None).await
    }

    /// The node's load now (without frame statistics, which only the
    /// websocket sends).
    ///
    /// # Errors
    ///
    /// [`Error`] when the request fails.
    pub async fn stats(&self) -> Result<Stats, Error> {
        // lavalink: lavalink.dev/api/rest, "Get Lavalink stats": GET /v4/stats.
        self.json(Method::GET, "/v4/stats", None).await
    }

    /// Sends a request this client has no method for, such as to a route of a
    /// plugin, and returns the JSON of the answer; `null` when the answer is
    /// empty.
    ///
    /// `path` starts with a slash and is sent as it is, so percent-encode
    /// what does not belong in a URL. Routes about a player contain the
    /// node's session ID ([`NodeStatus::session_id`]).
    ///
    /// # Examples
    ///
    /// The lyrics of what a player plays, from a plugin:
    ///
    /// ```no_run
    /// # async fn run(lavalink: rda_lavalink::Lavalink, player: rda_lavalink::Player) -> Option<()> {
    /// use rda_http::route::Method;
    ///
    /// let name = player.snapshot()?.node;
    /// let node = lavalink.nodes().into_iter().find(|node| node.name == name)?;
    /// let path = format!(
    ///     "/v4/sessions/{}/players/{}/track/lyrics",
    ///     node.session_id?,
    ///     player.guild_id(),
    /// );
    /// let lyrics = lavalink.rest(&name)?.request(Method::Get, &path, None).await.ok()?;
    /// println!("{}", lyrics["text"]);
    /// # Some(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error`] when the request fails, the node answers with an error
    /// status, or the answer is not JSON.
    ///
    /// [`NodeStatus::session_id`]: crate::node::NodeStatus::session_id
    pub async fn request(
        &self,
        method: rda_http::route::Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, Error> {
        let method = Method::from_bytes(method.as_str().as_bytes()).map_err(|_| Error::Status {
            status: 0,
            message: "the method is not valid in an HTTP request".into(),
        })?;
        let body = body.map(serde_json::to_vec).transpose()?;
        let answer = self.send(method, path, body).await?;
        if answer.is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_slice(&answer)?)
    }

    async fn json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> Result<T, Error> {
        let body = self.send(method, path, body).await?;
        Ok(serde_json::from_slice(&body)?)
    }

    /// Sends a request and returns the body of a successful answer.
    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> Result<Bytes, Error> {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.base))
            // lavalink: lavalink.dev/api/rest: every request carries the
            // password in the Authorization header.
            .header(header::AUTHORIZATION, &*self.password);
        if body.is_some() {
            request = request.header(header::CONTENT_TYPE, "application/json");
        }
        let request = request
            .body(Bytes::from(body.unwrap_or_default()))
            .map_err(|_| Error::Status {
                status: 0,
                message: "the node address or password is not valid in an HTTP request".into(),
            })?;
        let response = self.transport.send(request).await?;
        let status = response.status();
        if status.is_success() {
            return Ok(response.into_body());
        }
        let message = serde_json::from_slice::<ErrorResponse>(response.body())
            .map(|error| error.message)
            .unwrap_or_default();
        Err(Error::Status {
            status: status.as_u16(),
            message,
        })
    }
}

/// Percent-encodes `value` for a URL query or path segment: everything but
/// RFC 3986's unreserved characters.
fn encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use rda_model::id::GuildId;

    use super::*;
    use crate::fake::{FakeNet, PASSWORD};
    use crate::model::player::TrackUpdate;

    fn rest(net: &Arc<FakeNet>, password: &str) -> Rest {
        Rest::new(
            "http://node-a:2333/",
            password,
            Arc::clone(net) as Arc<dyn Transport>,
        )
    }

    #[tokio::test]
    async fn loads_tracks_and_reports_failures() {
        let net = Arc::new(FakeNet::default());
        let rest = rest(&net, PASSWORD);
        let found = rest.load_tracks("ytsearch:Über uns").await.unwrap();
        assert_eq!(found.tracks().len(), 2);
        assert_eq!(found.first().unwrap().info.title, "Über uns");
        assert_eq!(rest.load_tracks("empty").await.unwrap(), LoadResult::Empty);
        assert!(matches!(
            rest.load_tracks("broken").await.unwrap(),
            LoadResult::Error(_)
        ));
        assert_eq!(rest.info().await.unwrap().version.major, 4);
        assert_eq!(rest.stats().await.unwrap().players, 0);
        let info = rest.request(rda_http::route::Method::Get, "/v4/info", None);
        assert_eq!(info.await.unwrap()["version"]["major"], 4);

        let wrong = Rest::new(
            "http://node-a:2333",
            "nope",
            Arc::clone(&net) as Arc<dyn Transport>,
        );
        assert!(matches!(
            wrong.load_tracks("x").await,
            Err(Error::Status { status: 401, .. })
        ));
        net.node("node-a:2333").state().down = true;
        assert!(matches!(rest.info().await, Err(Error::Transport(_))));
    }

    #[tokio::test]
    async fn updates_and_destroys_players_of_a_session() {
        let net = Arc::new(FakeNet::default());
        let rest = rest(&net, PASSWORD);
        let guild = GuildId::new(7).unwrap();
        let update = PlayerUpdate {
            track: Some(TrackUpdate::Play {
                encoded: "enc-song".into(),
                user_data: serde_json::Value::Null,
            }),
            volume: Some(30),
            ..PlayerUpdate::default()
        };
        assert!(matches!(
            rest.update_player("s1", guild, &update).await,
            Err(Error::Status { status: 404, .. })
        ));
        net.node("node-a:2333").state().session = Some("s1".into());
        let player = rest
            .update_player_unless_playing("s1", guild, &update)
            .await
            .unwrap();
        assert_eq!(player.volume, 30);
        assert_eq!(player.track.unwrap().info.title, "song");
        let sent = net
            .node("node-a:2333")
            .requests(&Method::PATCH, "/v4/sessions/s1/players/7");
        assert!(sent[1].path.ends_with("noReplace=true"));
        assert_eq!(sent[1].body["volume"], 30);

        rest.update_session("s1", Some(Duration::from_secs(60)))
            .await
            .unwrap();
        assert!(net.node("node-a:2333").state().resuming);
        rest.destroy_player("s1", guild).await.unwrap();
        rest.destroy_player("s1", guild).await.unwrap();
        assert!(net.node("node-a:2333").state().players.is_empty());
    }

    #[test]
    fn identifiers_are_percent_encoded() {
        assert_eq!(encode("ytsearch:a b&c"), "ytsearch%3Aa%20b%26c");
        assert_eq!(encode("Über"), "%C3%9Cber");
        assert_eq!(encode("plain-text_1.0~"), "plain-text_1.0~");
    }
}
