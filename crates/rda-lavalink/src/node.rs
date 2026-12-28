//! One Lavalink node: its settings, its websocket connection with resume
//! and reconnect, and its load.
//!
//! A node's task connects to `/v4/websocket`, reads the session ID from
//! `ready` and makes the session resumable, so a short disconnect keeps the
//! node's players playing. When the connection drops it reconnects with
//! backoff (timed by the [`Clock`]) and offers the old session ID; the node
//! answers `ready` with `resumed: true` when the session survived. Messages
//! go to the [`Lavalink`](crate::Lavalink) client, which owns the players.

use std::fmt;
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_core::Stream;
use futures_sink::Sink;
use http::{HeaderName, HeaderValue};
use rda_base::metrics;
use rda_base::time::Clock;
use rda_http::proxy::ProxyTls;
use rda_rt::tls::{self, TrustRoots};
use rda_rt::tokio::Cancellation;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_websockets::{
    ClientBuilder, CloseCode, Connector, Limits, MaybeTlsStream, Message, WebSocketStream,
};

use crate::metrics::Metrics;
use crate::model::message::{Incoming, Stats};
use crate::rest::Rest;

/// The longest a node's players wait for its resume before they move.
// An estimate: a dropped connection is usually back within the first
// reconnect attempts (one second apart by default); a node that does not
// answer by then is likely gone, and its players are silent meanwhile.
const MAX_REHOME_GRACE: Duration = Duration::from_secs(5);

/// How a node is reached.
///
/// # Examples
///
/// ```
/// use rda_lavalink::node::NodeConfig;
///
/// let node = NodeConfig::new("main", "localhost:2333", "youshallnotpass");
/// let remote = NodeConfig::new("eu", "lavalink.example.com:443", "secret").secure();
/// assert_eq!(remote.name(), "eu");
/// ```
///
/// A node whose certificate comes from a private authority:
///
/// ```no_run
/// use rda_lavalink::node::NodeConfig;
/// use rda_rt::tls::TrustRoots;
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let ca = TrustRoots::from_pem(&std::fs::read("/run/secrets/ca.pem")?)?;
/// let node = NodeConfig::new("main", "lavalink.internal:2333", "secret").tls_roots(ca);
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct NodeConfig {
    name: String,
    address: String,
    password: String,
    secure: bool,
    roots: Option<TrustRoots>,
    identity: Option<tls::Identity>,
    resume_timeout: Duration,
    reconnect_min: Duration,
    reconnect_max: Duration,
}

impl fmt::Debug for NodeConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NodeConfig")
            .field("name", &self.name)
            .field("address", &self.address)
            .field("secure", &self.secure)
            .field("resume_timeout", &self.resume_timeout)
            .finish_non_exhaustive()
    }
}

impl NodeConfig {
    /// A node called `name` (used in logs and [`NodeStatus`]) at `address`
    /// (`host:port`, without a scheme), with the password of its
    /// `application.yml`. It uses plain HTTP and websocket; call
    /// [`secure`](Self::secure) for TLS.
    pub fn new(
        name: impl Into<String>,
        address: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            address: address.into(),
            password: password.into(),
            secure: false,
            roots: None,
            identity: None,
            // Lavalink's own default resume timeout is 60 seconds.
            resume_timeout: Duration::from_secs(60),
            reconnect_min: Duration::from_secs(1),
            reconnect_max: Duration::from_secs(60),
        }
    }

    /// Uses HTTPS and WSS (for a node behind a TLS proxy).
    #[must_use]
    pub fn secure(self) -> Self {
        self.secure_if(true)
    }

    /// Uses HTTPS and WSS like [`secure`](Self::secure) if `condition` is
    /// true and plain HTTP and WS if it is false. Use it when the node list
    /// comes from configuration, where each node says whether it is
    /// behind TLS.
    #[must_use]
    pub fn secure_if(mut self, condition: bool) -> Self {
        self.secure = condition;
        self
    }

    /// Accepts the node's certificate only if `roots` issued it, instead of
    /// those the operating system trusts: for a node behind a certificate
    /// from a private authority. The certificate must be for the host in the
    /// node's address. Turns TLS on like [`secure`](Self::secure).
    ///
    /// It applies to the websocket and to the REST API. A transport of your
    /// own ([`LavalinkBuilder::transport`](crate::LavalinkBuilder::transport))
    /// sends the REST requests with its own settings, so it has to trust the
    /// authority itself.
    #[must_use]
    pub fn tls_roots(mut self, roots: TrustRoots) -> Self {
        self.roots = Some(roots);
        self.secure()
    }

    /// Shows a node that asks for one the client certificate `identity`
    /// (mutual TLS). Turns TLS on like [`secure`](Self::secure), and applies
    /// to the same connections as [`tls_roots`](Self::tls_roots).
    #[must_use]
    pub fn tls_identity(mut self, identity: tls::Identity) -> Self {
        self.identity = Some(identity);
        self.secure()
    }

    /// How long the node keeps the session and its players after the
    /// connection drops, waiting for a resume. Default 60 seconds; zero
    /// turns resuming off, so every reconnect starts a new session.
    ///
    /// While the connection is down the client leaves the node's players
    /// where they are for a grace period, the resume timeout but at most
    /// five seconds, since a short drop is resumed and the players keep
    /// playing on the node. Only when the node has not resumed by then do
    /// they move to another node. With a zero timeout they move at once.
    #[must_use]
    pub fn resume_timeout(mut self, timeout: Duration) -> Self {
        self.resume_timeout = timeout;
        self
    }

    /// The first and the longest wait between reconnect attempts; the wait
    /// doubles after each failed attempt. Default 1 and 60 seconds.
    #[must_use]
    pub fn reconnect_delays(mut self, min: Duration, max: Duration) -> Self {
        self.reconnect_min = min;
        self.reconnect_max = max.max(min);
        self
    }

    /// The node's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The node's address, `host:port`.
    pub fn address(&self) -> &str {
        &self.address
    }

    pub(crate) fn password(&self) -> &str {
        &self.password
    }

    pub(crate) fn rest_base(&self) -> String {
        let scheme = if self.secure { "https" } else { "http" };
        format!("{scheme}://{}", self.address)
    }

    /// The certificates for the REST API; `None` when the node uses those of
    /// the operating system.
    pub(crate) fn rest_tls(&self) -> Option<ProxyTls> {
        if !self.secure || (self.roots.is_none() && self.identity.is_none()) {
            return None;
        }
        let mut tls = ProxyTls::new();
        if let Some(roots) = &self.roots {
            tls = tls.trust(roots.clone());
        }
        if let Some(identity) = &self.identity {
            tls = tls.identity(identity.clone());
        }
        Some(tls)
    }

    /// The TLS connector for the websocket: RDA's own rustls configuration
    /// (`rda_rt::tls`, never rustls's process-wide default), or none without
    /// TLS.
    fn connector(&self) -> Result<Option<Connector>, tls::TlsError> {
        if !self.secure {
            return Ok(None);
        }
        let connector = tls::connector_with(self.roots.as_ref(), self.identity.as_ref())?;
        Ok(Some(Connector::Rustls(connector)))
    }

    fn websocket_url(&self) -> String {
        let scheme = if self.secure { "wss" } else { "ws" };
        // lavalink: lavalink.dev/api/websocket: the client connects to
        // /v4/websocket.
        format!("{scheme}://{}/v4/websocket", self.address)
    }

    /// How long the players of a node whose connection dropped stay on it,
    /// waiting for a resume, before they move to another node.
    pub(crate) fn rehome_grace(&self) -> Duration {
        self.resume_timeout.min(MAX_REHOME_GRACE)
    }

    /// The wait before reconnect attempt `attempt` (0 for the first).
    pub(crate) fn backoff(&self, attempt: u32) -> Duration {
        self.reconnect_min
            .saturating_mul(1 << attempt.min(16))
            .min(self.reconnect_max)
    }
}

/// A node's state, as [`Lavalink::nodes`](crate::Lavalink::nodes) reports it.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct NodeStatus {
    /// The node's name.
    pub name: String,
    /// Whether its websocket is connected with a session, so it takes
    /// players.
    pub connected: bool,
    /// The ID of its session while it is connected, which the paths of its
    /// REST API contain; a new one after a reconnect that did not resume the
    /// old session. See [`Rest::request`].
    pub session_id: Option<String>,
    /// Its last load report.
    pub stats: Option<Stats>,
    /// Its load score: lower is better; see [`penalty`].
    pub penalty: f64,
}

/// The load score of a node, as Lavalink clients compute it to pick the
/// least busy node: the number of playing players plus penalties that grow
/// steeply with CPU load and with missing (deficit) and silent (nulled)
/// audio frames. A node without stats scores 0.
// Lavalink's documentation gives no formula; this is the one of the
// reference Java client (lavalink-devs/Lavalink-Client, `Penalties`):
// cpu = 1.05^(100 * systemLoad) * 10 - 10;
// deficit = 1.03^(500 * deficit / 3000) * 600 - 600;
// nulled = (1.03^(500 * nulled / 3000) * 300 - 300) * 2.
pub fn penalty(stats: Option<&Stats>) -> f64 {
    let Some(stats) = stats else {
        return 0.0;
    };
    let cpu = 1.05f64.powf(100.0 * stats.cpu.system_load) * 10.0 - 10.0;
    let frames = stats.frame_stats.map_or(0.0, |frames| {
        let deficit = frames.deficit.max(0) as f64;
        let nulled = frames.nulled.max(0) as f64;
        (1.03f64.powf(500.0 * deficit / 3000.0) * 600.0 - 600.0)
            + (1.03f64.powf(500.0 * nulled / 3000.0) * 300.0 - 300.0) * 2.0
    });
    f64::from(stats.playing_players) + cpu + frames
}

/// What a node's task tells the client.
#[derive(Debug)]
pub(crate) enum Signal {
    /// A session is ready; `resumed` says whether it kept the players.
    Ready { node: usize, resumed: bool },
    /// A message other than `ready` from node `node`.
    Message { node: usize, message: Incoming },
    /// The connection dropped; the task reconnects.
    Down { node: usize },
    /// The grace period after the `down`-th drop of node `node` ended
    /// (sent by the client to itself).
    GraceOver { node: usize, down: u64 },
    /// Everything sent before this one is handled (from `testing`).
    #[cfg(feature = "test-util")]
    Handled(tokio::sync::oneshot::Sender<()>),
}

#[derive(Default)]
struct Shared {
    session: Option<String>,
    connected: bool,
    stats: Option<Stats>,
}

/// One node: its settings, REST client and connection state.
pub(crate) struct Node {
    pub(crate) index: usize,
    pub(crate) config: NodeConfig,
    pub(crate) rest: Rest,
    pub(crate) metrics: Arc<Metrics>,
    shared: Mutex<Shared>,
}

impl Node {
    pub(crate) fn new(index: usize, config: NodeConfig, rest: Rest, metrics: Arc<Metrics>) -> Self {
        Self {
            index,
            config,
            rest,
            metrics,
            shared: Mutex::new(Shared::default()),
        }
    }

    fn shared(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The session ID, when connected.
    pub(crate) fn session(&self) -> Option<String> {
        let shared = self.shared();
        shared.connected.then(|| shared.session.clone()).flatten()
    }

    pub(crate) fn status(&self) -> NodeStatus {
        let shared = self.shared();
        NodeStatus {
            name: self.config.name.clone(),
            connected: shared.connected && shared.session.is_some(),
            session_id: shared.session.clone().filter(|_| shared.connected),
            stats: shared.stats.clone(),
            penalty: penalty(shared.stats.as_ref()),
        }
    }

    /// Connects the node with `session`, or disconnects it, without a
    /// websocket.
    #[cfg(feature = "test-util")]
    pub(crate) fn pretend(&self, session: Option<String>) {
        {
            let mut shared = self.shared();
            shared.connected = session.is_some();
            shared.session = session;
        }
        self.metrics.node(&self.status());
    }

    /// Records a stats report (from the websocket).
    pub(crate) fn set_stats(&self, stats: Stats) {
        self.shared().stats = Some(stats);
        self.metrics.node(&self.status());
    }
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How long opening the websocket (TCP, TLS and the upgrade) may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the connection may stay silent before it counts as dead. A
/// node sends its stats every minute, so silence this long means the node
/// or the network path is gone even though the socket looks open.
// lavalink: lavalink.dev/api/websocket, "Stats OP" (sent every minute).
const SILENCE_TIMEOUT: Duration = Duration::from_secs(150);

/// How long closing the connection may take on shutdown.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// The largest websocket message accepted from a node. Lavalink's
/// websocket carries events and player updates; track lists come over
/// REST.
const MAX_MESSAGE: usize = 4 * 1024 * 1024;

/// The identity a node's connection announces.
#[derive(Clone)]
pub(crate) struct Identity {
    pub(crate) user_id: String,
    pub(crate) client_name: String,
}

/// Runs `node`'s connection until `cancel`: connects, reads, reconnects.
pub(crate) async fn run(
    node: Arc<Node>,
    identity: Identity,
    clock: Arc<dyn Clock>,
    signals: mpsc::UnboundedSender<Signal>,
    cancel: Cancellation,
) {
    let mut failures = 0u32;
    loop {
        let session = node.shared().session.clone();
        let connected = tokio::select! {
            () = cancel.cancelled() => return,
            connected = timeout(
                &*clock,
                CONNECT_TIMEOUT,
                connect(&node.config, &identity, session.as_deref()),
            ) => connected.unwrap_or_else(|| {
                Err(tokio_websockets::Error::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "opening the Lavalink websocket timed out",
                )))
            }),
        };
        match connected {
            Ok(mut socket) => {
                let closed = read(&node, &mut socket, &*clock, &signals, &cancel).await;
                let was_ready = std::mem::replace(&mut node.shared().connected, false);
                node.metrics.node(&node.status());
                if closed {
                    let labels = [node.config.name(), "closed"];
                    node.metrics
                        .increment(metrics::LAVALINK_NODE_FAILURES_TOTAL, &labels);
                }
                // Only a session that got as far as Ready resets the
                // backoff: a node that accepts the upgrade and then drops
                // the connection at once is retried ever more slowly.
                if was_ready {
                    failures = 0;
                }
                let _ = signals.send(Signal::Down { node: node.index });
                if !closed {
                    let _ = timeout(&*clock, CLOSE_TIMEOUT, async {
                        poll_fn(|cx| Pin::new(&mut socket).poll_ready(cx)).await?;
                        if let Ok(code) = CloseCode::try_from(1000) {
                            Pin::new(&mut socket).start_send(Message::close(Some(code), ""))?;
                        }
                        poll_fn(|cx| Pin::new(&mut socket).poll_flush(cx)).await
                    })
                    .await;
                    return;
                }
                tracing::info!(
                    node = node.config.name,
                    "the Lavalink connection closed; reconnecting"
                );
            }
            Err(error) => {
                node.metrics.connect_failed(node.config.name(), &error);
                tracing::warn!(
                    node = node.config.name,
                    %error,
                    attempt = failures,
                    "could not connect to the Lavalink node"
                );
            }
        }
        let delay = node.config.backoff(failures);
        failures = failures.saturating_add(1);
        tokio::select! {
            () = cancel.cancelled() => return,
            () = clock.sleep(delay) => {}
        }
    }
}

/// Opens the websocket, offering `session` to resume.
async fn connect(
    config: &NodeConfig,
    identity: &Identity,
    session: Option<&str>,
) -> Result<Socket, tokio_websockets::Error> {
    let header = |value: &str| {
        HeaderValue::from_str(value).map_err(|_| {
            tokio_websockets::Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "a Lavalink header value is not valid",
            ))
        })
    };
    // lavalink: lavalink.dev/api/websocket, "Opening a connection":
    // Authorization (password), User-Id (bot user ID), Client-Name
    // (NAME/VERSION) and, to resume, Session-Id.
    let url = config.websocket_url();
    let connector = config
        .connector()
        .map_err(|error| tokio_websockets::Error::Io(std::io::Error::other(error)))?;
    let mut builder = ClientBuilder::new()
        .limits(Limits::default().max_payload_len(Some(MAX_MESSAGE)))
        .uri(&url)
        .map_err(|_| {
            tokio_websockets::Error::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the Lavalink node address is not valid",
            ))
        })?
        .add_header(http::header::AUTHORIZATION, header(&config.password)?)?
        .add_header(
            HeaderName::from_static("user-id"),
            header(&identity.user_id)?,
        )?
        .add_header(
            HeaderName::from_static("client-name"),
            header(&identity.client_name)?,
        )?;
    if let Some(session) = session {
        builder = builder.add_header(HeaderName::from_static("session-id"), header(session)?)?;
    }
    if let Some(connector) = &connector {
        builder = builder.connector(connector);
    }
    let (socket, _response) = builder.connect().await?;
    Ok(socket)
}

/// Reads messages until the connection ends (`true`) or `cancel` (`false`).
/// A connection silent for [`SILENCE_TIMEOUT`] counts as ended.
async fn read(
    node: &Node,
    socket: &mut Socket,
    clock: &dyn Clock,
    signals: &mpsc::UnboundedSender<Signal>,
    cancel: &Cancellation,
) -> bool {
    loop {
        let message = tokio::select! {
            () = cancel.cancelled() => return false,
            message = poll_fn(|cx| Pin::new(&mut *socket).poll_next(cx)) => message,
            () = clock.sleep(SILENCE_TIMEOUT) => {
                tracing::warn!(
                    node = node.config.name,
                    "the Lavalink node sent nothing for too long; reconnecting"
                );
                return true;
            }
        };
        let Some(Ok(message)) = message else {
            return true;
        };
        let Some(text) = message.as_text() else {
            continue;
        };
        let incoming = match Incoming::parse(text) {
            Ok(incoming) => incoming,
            Err(error) => {
                tracing::warn!(node = node.config.name, %error, "a Lavalink message could not be read");
                continue;
            }
        };
        match incoming {
            Incoming::Ready(ready) => {
                {
                    let mut shared = node.shared();
                    shared.session = Some(ready.session_id.clone());
                    shared.connected = true;
                }
                node.metrics.node(&node.status());
                tracing::info!(
                    node = node.config.name,
                    resumed = ready.resumed,
                    "the Lavalink session is ready"
                );
                let timeout = node.config.resume_timeout;
                if !timeout.is_zero()
                    && let Err(error) = node
                        .rest
                        .update_session(&ready.session_id, Some(timeout))
                        .await
                {
                    tracing::warn!(node = node.config.name, %error, "could not make the Lavalink session resumable");
                }
                let _ = signals.send(Signal::Ready {
                    node: node.index,
                    resumed: ready.resumed,
                });
            }
            Incoming::Stats(stats) => node.set_stats(stats),
            message => {
                let _ = signals.send(Signal::Message {
                    node: node.index,
                    message,
                });
            }
        }
    }
}

/// Runs `future` until it finishes or `duration` passes on `clock`.
async fn timeout<F: Future>(clock: &dyn Clock, duration: Duration, future: F) -> Option<F::Output> {
    tokio::select! {
        output = future => Some(output),
        () = clock.sleep(duration) => None,
    }
}

#[cfg(test)]
mod tests {
    use rda_http::transport::Transport;
    use rda_rt::tokio::RealClock;
    use serde_json::json;

    use super::*;
    use crate::fake::{FakeNet, PASSWORD, until};
    use crate::model::message::{Cpu, FrameStats};

    fn identity() -> Identity {
        Identity {
            user_id: "42".into(),
            client_name: "rda-lavalink/test".into(),
        }
    }

    #[tokio::test]
    async fn connects_resumes_and_reconnects_with_a_new_session() {
        let net = Arc::new(FakeNet::default());
        let (address, fake) = net.start_node().await;
        let config = NodeConfig::new("a", &address, PASSWORD)
            .reconnect_delays(Duration::from_millis(10), Duration::from_millis(50));
        let rest = Rest::new(
            config.rest_base(),
            PASSWORD,
            Arc::clone(&net) as Arc<dyn Transport>,
        );
        let node = Arc::new(Node::new(0, config, rest, Arc::default()));
        let (signals, mut received) = mpsc::unbounded_channel();
        let cancel = Cancellation::new();
        let task = tokio::spawn(run(
            Arc::clone(&node),
            identity(),
            Arc::new(RealClock::new()),
            signals,
            cancel.clone(),
        ));

        assert!(matches!(
            received.recv().await,
            Some(Signal::Ready { resumed: false, .. })
        ));
        assert_eq!(node.session().as_deref(), Some("session-1"));
        assert!(node.status().connected);
        {
            let state = fake.state();
            assert!(state.resuming, "the session was made resumable");
            let headers = &state.connections[0];
            assert_eq!(headers["user-id"], "42");
            assert_eq!(headers["client-name"], "rda-lavalink/test");
            assert!(!headers.contains_key("session-id"));
        }

        fake.push(
            &json!({"op": "stats", "players": 2, "playingPlayers": 1, "uptime": 5,
            "memory": {}, "cpu": {"cores": 2, "systemLoad": 0.0, "lavalinkLoad": 0.0}}),
        );
        fake.push(&json!({"op": "playerUpdate", "guildId": "7",
            "state": {"time": 1, "position": 10, "connected": true, "ping": 3}}));
        assert!(matches!(
            received.recv().await,
            Some(Signal::Message {
                message: Incoming::PlayerStateUpdate(_),
                ..
            })
        ));
        assert_eq!(node.status().stats.unwrap().players, 2);

        fake.drop_connection();
        assert!(matches!(received.recv().await, Some(Signal::Down { .. })));
        assert!(matches!(
            received.recv().await,
            Some(Signal::Ready { resumed: true, .. })
        ));
        assert_eq!(fake.state().connections[1]["session-id"], "session-1");

        fake.kill();
        assert!(matches!(received.recv().await, Some(Signal::Down { .. })));
        until("reconnect attempts", || fake.state().connections.len() == 2).await;
        fake.state().down = false;
        assert!(matches!(
            received.recv().await,
            Some(Signal::Ready { resumed: false, .. })
        ));
        assert_eq!(node.session().as_deref(), Some("session-2"));

        cancel.cancel();
        task.await.unwrap();
        until("the close", || !fake.is_connected()).await;
    }

    #[test]
    fn backoff_doubles_up_to_the_maximum() {
        let config = NodeConfig::new("a", "h:1", "p")
            .reconnect_delays(Duration::from_millis(100), Duration::from_secs(1));
        let waits: Vec<_> = (0..6)
            .map(|attempt| config.backoff(attempt).as_millis())
            .collect();
        assert_eq!(waits, [100, 200, 400, 800, 1000, 1000]);
        assert_eq!(config.backoff(u32::MAX), Duration::from_secs(1));
    }

    #[test]
    fn urls_follow_the_scheme() {
        let plain = NodeConfig::new("a", "localhost:2333", "p");
        assert_eq!(plain.websocket_url(), "ws://localhost:2333/v4/websocket");
        assert_eq!(plain.clone().secure().rest_base(), "https://localhost:2333");
        assert_eq!(
            plain.clone().secure_if(true).rest_base(),
            "https://localhost:2333"
        );
        assert_eq!(
            plain.clone().secure().secure_if(false).rest_base(),
            plain.rest_base()
        );
        assert!(
            !format!("{plain:?}").contains("\"p\""),
            "the password is not shown"
        );
    }

    #[test]
    fn penalties_grow_with_load() {
        let idle = Stats::default();
        let busy = Stats {
            playing_players: 10,
            cpu: Cpu {
                system_load: 0.8,
                ..Cpu::default()
            },
            frame_stats: Some(FrameStats {
                deficit: 300,
                nulled: 30,
                ..FrameStats::default()
            }),
            ..Stats::default()
        };
        assert_eq!(penalty(None), 0.0);
        assert!(penalty(Some(&idle)) < 1.0);
        assert!(penalty(Some(&busy)) > 100.0);
    }
}

#[cfg(all(test, any(feature = "tls-aws-lc", feature = "tls-ring")))]
mod tls_tests {
    use rda_model::id::UserId;
    use tokio::io::AsyncReadExt as _;
    use tokio::net::TcpListener;

    use super::*;
    use crate::Lavalink;

    fn pem(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/../rda-rt/tests/fixtures/tls/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    fn roots(name: &str) -> TrustRoots {
        TrustRoots::from_pem(&pem(name)).unwrap()
    }

    /// Starts a client with the node that `settings` makes, and returns what
    /// the first two connections (the websocket and a REST request) say after
    /// the handshake: the beginning of the request line, or `None` when the
    /// handshake failed. The server asks for a client certificate.
    async fn first_requests(
        settings: impl FnOnce(NodeConfig) -> NodeConfig,
    ) -> [Option<String>; 2] {
        let server = tls::Identity::from_pem(&pem("server.pem"), &pem("server-key.pem")).unwrap();
        let clients = roots("ca.pem");
        let clients = tls::ClientCertificates::Required(&clients);
        let acceptor = tls::acceptor(&server, clients, &[]).unwrap();
        let listener = TcpListener::bind("localhost:0").await.unwrap();
        let address = format!("localhost:{}", listener.local_addr().unwrap().port());
        let next = async || {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(stream).await.ok()?;
            let mut line = [0; 12];
            stream.read_exact(&mut line).await.ok()?;
            Some(String::from_utf8_lossy(&line).into_owned())
        };

        // One attempt only, so the second connection is the REST request.
        let node = NodeConfig::new("main", address, "secret")
            .reconnect_delays(Duration::from_secs(600), Duration::from_secs(600));
        let lavalink = Lavalink::builder()
            .node(settings(node))
            .user_id(UserId::new(42).unwrap())
            .build()
            .unwrap();
        // Starts the websocket.
        assert!(lavalink.decode_track("x").await.is_err());
        let websocket = next().await;
        let rest = lavalink.inner.nodes[0].rest.clone();
        let request = tokio::spawn(async move { rest.info().await.is_err() });
        let rest = next().await;
        assert!(request.await.unwrap());
        lavalink.shutdown();
        [websocket, rest]
    }

    #[tokio::test]
    async fn own_certificates_are_shown_and_checked() {
        let identity =
            || tls::Identity::from_pem(&pem("client.pem"), &pem("client-key.pem")).unwrap();
        let requests =
            first_requests(|node| node.tls_roots(roots("ca.pem")).tls_identity(identity())).await;
        let expected = ["GET /v4/webs", "GET /v4/info"].map(|line| Some(line.to_owned()));
        assert_eq!(requests, expected);

        let other = roots("other-ca.pem");
        let another = first_requests(|node| node.tls_roots(other).tls_identity(identity())).await;
        assert_eq!(another, [None, None], "another authority");
        let anonymous = first_requests(|node| node.tls_roots(roots("ca.pem"))).await;
        assert_eq!(anonymous, [None, None], "no client certificate");
    }

    #[test]
    fn a_key_of_another_certificate_is_refused() {
        let mixed = tls::Identity::from_pem(&pem("client.pem"), &pem("server-key.pem")).unwrap();
        let node = NodeConfig::new("main", "localhost:2333", "secret").tls_identity(mixed);
        assert!(matches!(
            Lavalink::builder().node(node).build(),
            Err(crate::Error::Transport(_))
        ));
    }
}
