//! The Lavalink client: nodes, players and the voice events between them.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use rda_base::metrics::{self, MetricsSink};
use rda_base::time::{Clock, Mono};
use rda_http::transport::{ReqwestTransport, Transport, TransportConfig};
use rda_model::gateway::VoiceServerUpdate;
use rda_model::gateway::voice::{
    ShardSessionChange, VoiceConnector, VoiceShardSender, VoiceStateRequest,
};
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::patch::Patch;
use rda_model::voice::VoiceState;
use rda_rt::tokio::{Cancellation, RealClock};
use tokio::sync::{Semaphore, broadcast, mpsc, watch};

use crate::error::Error;
use crate::metrics::Metrics;
use crate::model::filters::Filters;
use crate::model::message::{Event, Incoming, PlayerState, TrackEndReason};
use crate::model::player::{PlayerInfo, PlayerUpdate, TrackUpdate, VoiceServer};
use crate::model::track::{LoadResult, Track};
use crate::node::{self, Identity, Node, NodeConfig, NodeStatus, Signal};
use crate::player::Player;
use crate::queue::Queue;
use crate::rest::Rest;

/// How many events wait for a slow [`Events`] receiver before the oldest
/// are dropped.
const EVENT_BUFFER: usize = 256;

/// Something that happened on the Lavalink side, from
/// [`Lavalink::events`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum LavalinkEvent {
    /// A player event: a track started, ended, failed or got stuck, or
    /// Discord closed the node's voice connection.
    Player(Event),
    /// A node's session is ready. `resumed` says whether it kept its
    /// players across a disconnect; when it did not, the client has sent
    /// them to it again.
    #[non_exhaustive]
    NodeReady {
        /// The node's name.
        node: String,
        /// Whether the old session was resumed.
        resumed: bool,
    },
    /// A node's connection dropped; it reconnects on its own. Its players
    /// stay on it for a short grace period (see
    /// [`NodeConfig::resume_timeout`]) and move to other nodes, when one
    /// is connected, only if the node has not resumed its session by
    /// then.
    #[non_exhaustive]
    NodeDown {
        /// The node's name.
        node: String,
    },
    /// A player moved to another node, continuing its track.
    #[non_exhaustive]
    PlayerMoved {
        /// The player's guild.
        guild_id: GuildId,
        /// The node it left.
        from: String,
        /// The node it plays on now.
        to: String,
    },
    /// The bot left voice in a guild (it was disconnected, the channel was
    /// deleted, or Discord did not let it back in after a new gateway
    /// session); its player was destroyed.
    #[non_exhaustive]
    PlayerDisconnected {
        /// The guild.
        guild_id: GuildId,
    },
}

/// A stream of [`LavalinkEvent`]s, from [`Lavalink::events`].
#[derive(Debug)]
pub struct Events {
    receiver: broadcast::Receiver<LavalinkEvent>,
}

impl Events {
    /// The next event, or `None` once the client is gone. When the
    /// receiver falls more than 256 events behind, the oldest are skipped
    /// (and a warning logged).
    pub async fn next(&mut self) -> Option<LavalinkEvent> {
        loop {
            match self.receiver.recv().await {
                Ok(event) => return Some(event),
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        skipped,
                        "Lavalink events were skipped: the receiver is too slow"
                    );
                }
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    }
}

/// Sets up a [`Lavalink`] client.
#[must_use]
pub struct LavalinkBuilder {
    nodes: Vec<NodeConfig>,
    user_id: Option<UserId>,
    transport: Option<Arc<dyn Transport>>,
    clock: Option<Arc<dyn Clock>>,
    join_timeout: Duration,
    reconnect_timeout: Duration,
    self_deaf: bool,
    client_name: String,
    metrics: Option<Arc<dyn MetricsSink>>,
    fake: bool,
}

impl fmt::Debug for LavalinkBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LavalinkBuilder")
            .field("nodes", &self.nodes)
            .field("user_id", &self.user_id)
            .finish_non_exhaustive()
    }
}

impl LavalinkBuilder {
    /// Adds a node. Add at least one; with several, new players go to the
    /// least loaded one and players move when their node goes down.
    pub fn node(mut self, node: NodeConfig) -> Self {
        self.nodes.push(node);
        self
    }

    /// The bot's user ID, which nodes require. Not needed with the `rda`
    /// client, which passes it on when its first shard is ready; nodes
    /// connect once it is known.
    pub fn user_id(mut self, user_id: UserId) -> Self {
        self.user_id = Some(user_id);
        self
    }

    /// The HTTP transport for the REST APIs of all nodes. Default: a new
    /// [`ReqwestTransport`], and one of its own for each node with
    /// [certificates of its own](NodeConfig::tls_roots).
    pub fn transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// The clock for reconnect backoff and timeouts. Default: the real
    /// clock.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// How long [`join`](Lavalink::join) waits for Discord's voice
    /// connection details. Default 10 seconds.
    pub fn join_timeout(mut self, timeout: Duration) -> Self {
        self.join_timeout = timeout;
        self
    }

    /// How long a player whose guild got a new gateway session waits for
    /// Discord to let it back into its channel, before it is removed and
    /// [`LavalinkEvent::PlayerDisconnected`] is sent. Default 90 seconds.
    ///
    /// Time in which the guild's shard has no connection to Discord does not
    /// count, since Discord cannot answer then.
    pub fn reconnect_timeout(mut self, timeout: Duration) -> Self {
        self.reconnect_timeout = timeout;
        self
    }

    /// Whether the bot shows as deafened in voice channels. Default `true`:
    /// members see that it does not listen, and Discord need not send it
    /// their audio.
    pub fn self_deaf(mut self, deaf: bool) -> Self {
        self.self_deaf = deaf;
        self
    }

    /// Reports the client's metrics (`rda_lavalink_*`, see
    /// [`rda_base::metrics`]) to `sink`. Default: none, unless the `rda`
    /// client the Lavalink client is given to attaches its own registry (see
    /// [`Lavalink::attach_metrics`]).
    pub fn metrics(mut self, sink: Arc<dyn MetricsSink>) -> Self {
        self.metrics = Some(sink);
        self
    }

    /// For the only node to be the one of `testing`.
    #[cfg(feature = "test-util")]
    pub(crate) fn fake(mut self) -> Self {
        self.fake = true;
        self
    }

    /// Builds the client. Nodes connect once the bot's user ID is known
    /// and a Tokio runtime runs.
    ///
    /// # Errors
    ///
    /// [`Error::NoNodes`] without nodes, and [`Error::Transport`] when the
    /// default transport cannot be made, for example because the key of a
    /// node's [client certificate](NodeConfig::tls_identity) does not belong
    /// to it.
    pub fn build(self) -> Result<Lavalink, Error> {
        if self.nodes.is_empty() {
            return Err(Error::NoNodes);
        }
        let settings = TransportConfig::default();
        let shared = match self.transport.clone() {
            Some(transport) => transport,
            None => Arc::new(ReqwestTransport::new(&settings)?),
        };
        let metrics = Arc::new(Metrics::default());
        let mut nodes = Vec::with_capacity(self.nodes.len());
        for (index, config) in self.nodes.into_iter().enumerate() {
            let transport: Arc<dyn Transport> = match config.rest_tls() {
                Some(tls) if self.transport.is_none() => {
                    Arc::new(ReqwestTransport::with_proxy_tls(&settings, &tls)?)
                }
                _ => Arc::clone(&shared),
            };
            let rest = Rest::new(config.rest_base(), config.password().to_owned(), transport);
            nodes.push(Arc::new(Node::new(
                index,
                config,
                rest,
                Arc::clone(&metrics),
            )));
        }
        let (events, _) = broadcast::channel(EVENT_BUFFER);
        let (signal_sender, signals) = mpsc::unbounded_channel();
        let count = nodes.len();
        let lavalink = Lavalink {
            inner: Arc::new(Inner {
                nodes,
                metrics,
                clock: self
                    .clock
                    .unwrap_or_else(|| Arc::new(RealClock::new()) as Arc<dyn Clock>),
                join_timeout: self.join_timeout,
                reconnect_timeout: self.reconnect_timeout,
                self_deaf: self.self_deaf,
                client_name: self.client_name,
                fake: self.fake,
                events,
                signal_sender,
                cancel: Cancellation::new(),
                state: Mutex::new(State {
                    user_id: self.user_id,
                    signals: Some(signals),
                    node_drops: vec![0; count],
                    grace_over: vec![false; count],
                    ..State::default()
                }),
            }),
        };
        if let Some(sink) = self.metrics {
            lavalink.attach_metrics(sink);
        }
        Ok(lavalink)
    }
}

/// What the client knows about one guild's player.
#[derive(Debug)]
pub(crate) struct Slot {
    pub(crate) node: usize,
    pub(crate) channel: Option<ChannelId>,
    /// Whether no voice state with a channel came since the last join to
    /// another channel. Until one does, a state without a channel is the
    /// late answer to an earlier leave, not a disconnect of this player.
    awaiting_channel: bool,
    /// The joins that wait for a voice connection in `channel`.
    joins: Vec<u64>,
    /// Where the player was connected before the join under way, until
    /// Discord says that the bot has left there.
    before: Option<Before>,
    /// Whether the node got a voice connection for `channel`.
    established: bool,
    /// Whether a new main gateway session joins again and no voice state
    /// with a channel came since. One without a channel is then about the
    /// old session.
    rejoining: bool,
    /// When that voice state was sent.
    rejoin_asked: Option<Mono>,
    /// Whether the guild's shard has no session, so that Discord cannot
    /// answer.
    offline: bool,
    /// Counts what the shard said about its session: a timer that waits for
    /// Discord starts again.
    shard_changes: u64,
    /// Whether a voice state came whose voice server update did not.
    needs_server: bool,
    /// When a voice server update came that belongs to no voice state yet:
    /// the first half of a move, or a new server for the same channel.
    spare_server: Option<Mono>,
    /// Whether the known server is the one of the channel before a move by
    /// someone else, and the new one is still to come.
    outdated_server: bool,
    /// Counts the voice states with a channel: a timer that waits for the
    /// next one stops when it came.
    voice_states: u64,
    /// The voice connections asked for in a row because Discord had closed
    /// the last one, and when that was.
    reconnects: (u32, Option<Mono>),
    /// The bot's voice session ID, from `VOICE_STATE_UPDATE`.
    voice_session: Option<String>,
    /// Token and endpoint, from `VOICE_SERVER_UPDATE`.
    server: Option<(String, String)>,
    /// Counts voice updates the node accepted; a join waits for a change.
    pub(crate) voice_sent: watch::Sender<u64>,
    /// The node and voice connection last sent there (or being sent):
    /// the same again is not sent twice.
    voice_latest: Option<(usize, VoiceServer)>,
    /// Whether the send of `voice_latest` has not finished yet.
    voice_pending: bool,
    /// Numbers the voice sends; a send that is no longer the latest when
    /// its turn comes is dropped.
    voice_generation: u64,
    /// Voice sends take turns: an older one never lands after a newer one.
    voice_turn: Arc<tokio::sync::Mutex<()>>,
    pub(crate) self_deaf: bool,
    /// What plays, to restore the player on another node.
    pub(crate) track: Option<Track>,
    /// Where `track` stops before its end, to restore it as well.
    pub(crate) end_time: Option<Duration>,
    /// Counts the changes of `track`: the node's answer to an older update
    /// does not bring back a track that has ended since.
    pub(crate) track_changes: u64,
    /// The track that another one is replacing, until the node took that
    /// one; it plays on when the node does not.
    pub(crate) skipped: Option<Skipped>,
    pub(crate) paused: bool,
    pub(crate) volume: u16,
    pub(crate) filters: Option<Filters>,
    pub(crate) state: PlayerState,
    /// When `state` arrived, to estimate the position since.
    pub(crate) state_at: Option<Mono>,
    /// When the connection to the player's node was lost, until the node
    /// reports on the player again.
    lost_at: Option<Mono>,
    /// Counts the restores and the tracks played since: a restore that is
    /// tried again stops once something newer happened.
    restores: u64,
    /// The last assignment to a node: an older one restores nothing.
    assignment: u64,
    /// The built-in queue ([`Player::enqueue`]); played on when a track
    /// finishes.
    pub(crate) queue: Queue,
}

/// See [`Slot::skipped`].
#[derive(Debug)]
pub(crate) struct Skipped {
    pub(crate) track: Track,
    /// Its [`end_time`](Slot::end_time).
    pub(crate) end_time: Option<Duration>,
    /// The [`track_changes`](Slot::track_changes) after the replacement, to
    /// tell it from a later one.
    pub(crate) change: u64,
    /// Whether it ended by itself before the node answered.
    pub(crate) ended: bool,
}

/// What a player goes back to when a move gets no answer.
#[derive(Debug)]
struct Before {
    channel: Option<ChannelId>,
    voice_session: Option<String>,
    server: Option<(String, String)>,
    voice_latest: Option<(usize, VoiceServer)>,
}

/// How close together the two halves of a move come: a voice server update
/// older than this belongs to the channel before.
const HALVES_WITHIN: Duration = Duration::from_secs(5);

/// How long a moved player waits for its new voice server before the node
/// gets the one that is known.
// discord: voice-connections.mdx, "Retrieving Voice Server Information":
// the token changes with the channel, so the known one should not work.
const REUSE_AFTER: Duration = Duration::from_secs(3);

/// The voice connections asked for in a row when Discord closes each one.
const MAX_RECONNECTS: u32 = 3;

/// A voice connection that lasted this long was a good one.
const STABLE_AFTER: Duration = Duration::from_secs(30);

/// The players restored on, or removed from, one node at the same time.
const NODE_REQUESTS: usize = 16;

/// How often the next queued track, or a voice connection, is tried when its
/// node does not answer, waiting 1, 2, 4, ... seconds in between.
const PLAY_ATTEMPTS: u32 = 5;

/// Whether `error` is the node's answer about the track itself. A node (or
/// a proxy in front of it) that is overloaded or restarting would refuse
/// every other track as well.
fn is_refused(error: &Error) -> bool {
    matches!(
        error,
        Error::Status { status, .. }
            if (400..500).contains(status) && !matches!(status, 401 | 403 | 404 | 408 | 429)
    )
}

impl Slot {
    fn new(node: usize, self_deaf: bool) -> Self {
        Self {
            node,
            channel: None,
            awaiting_channel: false,
            joins: Vec::new(),
            before: None,
            established: false,
            rejoining: false,
            rejoin_asked: None,
            offline: false,
            shard_changes: 0,
            needs_server: false,
            spare_server: None,
            outdated_server: false,
            voice_states: 0,
            reconnects: (0, None),
            voice_session: None,
            server: None,
            voice_sent: watch::Sender::new(0),
            voice_latest: None,
            voice_pending: false,
            voice_generation: 0,
            voice_turn: Arc::default(),
            self_deaf,
            track: None,
            end_time: None,
            track_changes: 0,
            skipped: None,
            paused: false,
            volume: 100,
            filters: None,
            state: PlayerState::default(),
            state_at: None,
            lost_at: None,
            restores: 0,
            assignment: 0,
            queue: Queue::new(),
        }
    }

    /// The voice connection for the node, once both halves are known and
    /// belong together.
    fn voice(&self) -> Option<VoiceServer> {
        if self.outdated_server {
            return None;
        }
        let (token, endpoint) = self.server.clone()?;
        Some(VoiceServer::new(
            token,
            endpoint,
            self.voice_session.clone()?,
            self.channel,
        ))
    }

    /// Forgets the voice session and server, so the voice connection is
    /// sent again only once both new halves arrived: after a join to
    /// another channel or a new main gateway session, the known ones are
    /// stale.
    fn forget_voice(&mut self) {
        self.voice_session = None;
        self.server = None;
        self.needs_server = false;
        self.spare_server = None;
        self.outdated_server = false;
        self.voice_latest = None;
        // The answer to a send of the old one says nothing any more.
        self.voice_generation += 1;
        self.voice_pending = false;
    }

    /// The node has the newest voice connection: what the joins waited for.
    fn voice_accepted(&mut self) {
        self.established = true;
        self.joins.clear();
        self.voice_sent.send_modify(|count| *count += 1);
    }

    /// Whether the node has the newest voice connection, one for `channel`.
    fn is_connected_in(&self, channel: ChannelId) -> bool {
        self.channel == Some(channel)
            && self.established
            && !self.rejoining
            && !self.voice_pending
            && self.voice().is_some_and(|voice| {
                self.voice_latest
                    .as_ref()
                    .is_some_and(|(node, latest)| *node == self.node && *latest == voice)
            })
    }

    /// Prepares for a join of `channel` with this number, which waits until
    /// `now + within`. Returns whether to send the voice state: not when one
    /// for the channel is on its way.
    fn join(&mut self, channel: ChannelId, number: u64, now: Mono, within: Duration) -> bool {
        let same = self.channel == Some(channel);
        // An answer that did not come for this long is not coming, for
        // example because the channel was full: ask again.
        let rejoining = self.rejoining && self.rejoin_asked.is_some_and(|at| now < at + within);
        let underway = same && (rejoining || self.awaiting_channel && !self.joins.is_empty());
        if same && self.rejoining && !rejoining {
            self.rejoin_asked = Some(now);
        }
        if !same {
            if self.established && !self.awaiting_channel {
                self.before = Some(Before {
                    channel: self.channel,
                    voice_session: self.voice_session.clone(),
                    server: self.server.clone(),
                    voice_latest: self.voice_latest.take().filter(|_| !self.voice_pending),
                });
            }
            self.forget_voice();
            self.channel = Some(channel);
            self.awaiting_channel = true;
            self.established = false;
            // They wanted another channel.
            self.joins.clear();
        }
        self.joins.push(number);
        !underway
    }

    /// Makes `track` the current one.
    pub(crate) fn set_track(&mut self, track: Option<Track>) {
        self.track = track;
        self.end_time = None;
        self.track_changes += 1;
    }

    /// Makes `next` the current track before the node hears of it, and keeps
    /// the one before for [`put_back`](Self::put_back). Returns the number
    /// of the replacement.
    pub(crate) fn replace(&mut self, next: Track) -> u64 {
        let replaced = self.track.take();
        let end_time = self.end_time;
        self.set_track(Some(next));
        let change = self.track_changes;
        self.skipped = replaced.map(|track| Skipped {
            track,
            end_time,
            change,
            ended: false,
        });
        change
    }

    /// The node took the track of the replacement `change`.
    pub(crate) fn replaced(&mut self, change: u64) {
        self.skipped.take_if(|skipped| skipped.change == change);
    }

    /// Whether `track` is the current one.
    pub(crate) fn plays(&self, track: &Track) -> bool {
        self.track
            .as_ref()
            .is_some_and(|current| current.encoded == track.encoded)
    }

    /// Takes the node's answer to `update`: only what the update changed.
    /// The rest may be older than what the client knows, such as the track
    /// while the queue is starting the next one.
    ///
    /// `track_changes` is what it was when the update was sent: the event
    /// that the track has ended can overtake the answer.
    fn apply(&mut self, update: &PlayerUpdate, info: &PlayerInfo, track_changes: u64, now: Mono) {
        if update.track.is_some() {
            if self.track_changes == track_changes {
                self.track.clone_from(&info.track);
            }
            self.restores += 1;
        }
        if update.paused.is_some() {
            // The estimate counts from here: a pause stops it where it is,
            // and its time is not played time when the track goes on.
            self.state.position = self.position(now);
            self.state_at = Some(now);
            self.paused = info.paused;
        }
        if let Patch::Set(end_time) = update.end_time
            && self.track_changes == track_changes
        {
            self.end_time = Some(end_time);
        }
        if update.volume.is_some() {
            self.volume = info.volume;
        }
        if update.filters.is_some() {
            self.filters = Some(info.filters.clone());
        }
    }

    /// The position now, estimated from the last update while playing.
    pub(crate) fn position(&self, now: Mono) -> Duration {
        let elapsed = match self.state_at {
            Some(at) if !self.paused && self.track.is_some() => now.saturating_duration_since(at),
            _ => Duration::ZERO,
        };
        let position = self.state.position.saturating_add(elapsed);
        match &self.track {
            // A node that reports late must not take it past the end. Some
            // sources do not know the length.
            Some(Track { info, .. }) if !info.is_stream && !info.length.is_zero() => {
                position.min(info.length.max(self.state.position))
            }
            _ => position,
        }
    }

    /// Where to go on when the player is restored: where it was when its
    /// node was lost, as nothing played since.
    fn restore_position(&self, now: Mono) -> Duration {
        self.position(self.lost_at.map_or(now, |lost| lost.min(now)))
    }
}

#[derive(Default)]
struct State {
    user_id: Option<UserId>,
    sender: Option<Arc<dyn VoiceShardSender>>,
    /// Taken by the event task when the client starts.
    signals: Option<mpsc::UnboundedReceiver<Signal>>,
    players: HashMap<GuildId, Slot>,
    /// Players moved away from a node while it was down: if it resumes
    /// its session they would play twice, so they are destroyed there.
    left_behind: Vec<(usize, GuildId)>,
    /// Per node, counts its drops and returns: a grace period that ends
    /// after the node came back (or dropped again) is stale.
    node_drops: Vec<u64>,
    /// Per node, whether it is down past its grace period: its players
    /// may move.
    grace_over: Vec<bool>,
    /// The number of the last join. Not counted per player: a join must not
    /// be taken for one of a later player of the guild.
    joins: u64,
}

pub(crate) struct Inner {
    pub(crate) nodes: Vec<Arc<Node>>,
    metrics: Arc<Metrics>,
    pub(crate) clock: Arc<dyn Clock>,
    join_timeout: Duration,
    reconnect_timeout: Duration,
    self_deaf: bool,
    client_name: String,
    /// Whether the node is the one of `testing`, which has no connection and
    /// answers the voice states itself.
    fake: bool,
    events: broadcast::Sender<LavalinkEvent>,
    signal_sender: mpsc::UnboundedSender<Signal>,
    cancel: Cancellation,
    state: Mutex<State>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// A Lavalink v4 client: a pool of nodes and one player per guild.
///
/// Make one with [`Lavalink::builder`], add it to the `rda` client (feature
/// `lavalink` of `rda`), then [`join`](Self::join) a voice channel to get a
/// [`Player`], and [`load`](Self::load) tracks to play on it. Cheap to
/// clone. Used without `rda`, feed it the bot's voice events through its
/// [`VoiceConnector`] implementation and give it a [`VoiceShardSender`].
///
/// # Examples
///
/// ```no_run
/// # async fn example(guild: rda_model::id::GuildId, channel: rda_model::id::ChannelId)
/// # -> Result<(), rda_lavalink::Error> {
/// use rda_lavalink::{Lavalink, node::NodeConfig};
///
/// let lavalink = Lavalink::builder()
///     .node(NodeConfig::new("main", "localhost:2333", "youshallnotpass"))
///     .build()?;
/// // ... give it to the rda client builder, start the client, then:
/// let player = lavalink.join(guild, channel).await?;
/// if let Some(track) = lavalink.load("ytsearch:public domain music").await?.first() {
///     player.play(track).await?;
/// }
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct Lavalink {
    pub(crate) inner: Arc<Inner>,
}

impl fmt::Debug for Lavalink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Lavalink")
            .field("nodes", &self.nodes())
            .finish_non_exhaustive()
    }
}

impl Lavalink {
    /// Starts a builder.
    pub fn builder() -> LavalinkBuilder {
        LavalinkBuilder {
            nodes: Vec::new(),
            user_id: None,
            transport: None,
            metrics: None,
            clock: None,
            join_timeout: Duration::from_secs(10),
            reconnect_timeout: Duration::from_secs(90),
            client_name: format!("rda-lavalink/{}", env!("CARGO_PKG_VERSION")),
            self_deaf: true,
            fake: false,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The nodes and their state, in the order they were added.
    pub fn nodes(&self) -> Vec<NodeStatus> {
        self.inner.nodes.iter().map(|node| node.status()).collect()
    }

    /// The REST client of the node called `node`, for requests the client has
    /// no method for ([`Rest::request`]); `None` without a node of that name.
    ///
    /// Change players through [`Player`], not here: what the node is told
    /// directly is lost when the player moves to another node.
    pub fn rest(&self, node: &str) -> Option<Rest> {
        let mut nodes = self.inner.nodes.iter();
        let node = nodes.find(|known| known.config.name() == node)?;
        Some(node.rest.clone())
    }

    /// Reports the client's metrics (`rda_lavalink_*`, see
    /// [`rda_base::metrics`]) to `sink` if it has no sink yet; returns
    /// whether `sink` is now the client's. A sink, once set, stays for the
    /// life of the client. The state of each node is reported at once, so a
    /// node that never connects shows as down.
    ///
    /// The `rda` client calls this with its own registry when it runs, so a
    /// Lavalink client given to it reports to the bot's `/metrics` endpoint
    /// unless [`LavalinkBuilder::metrics`] set a sink of its own.
    pub fn attach_metrics(&self, sink: Arc<dyn MetricsSink>) -> bool {
        let attached = self.inner.metrics.attach(sink);
        if attached {
            for node in &self.inner.nodes {
                self.inner.metrics.node(&node.status());
            }
        }
        attached
    }

    /// A stream of the events from now on. Each call makes its own stream.
    pub fn events(&self) -> Events {
        Events {
            receiver: self.inner.events.subscribe(),
        }
    }

    /// Loads the tracks of `identifier` (a URL or a prefixed search such as
    /// `ytsearch:...`) on the least loaded connected node.
    ///
    /// The node opens the URL, not the bot. When members choose it, leave the
    /// `http` source of the node off: with it a member can make the node open
    /// addresses inside your network, such as `http://localhost:8080`.
    ///
    /// Nothing found and a source that fails are no `Err`, but
    /// [`LoadResult::Empty`] and [`LoadResult::Error`].
    ///
    /// # Errors
    ///
    /// [`Error::NoNodes`] when no node is connected, or the request's error.
    pub async fn load(&self, identifier: &str) -> Result<LoadResult, Error> {
        let node = self.best_node().ok_or(Error::NoNodes)?;
        self.inner.nodes[node].rest.load_tracks(identifier).await
    }

    /// Reads a track kept in its [`encoded`](Track::encoded) form: for a
    /// queue or a playlist saved in a database, where the encoded text is
    /// all that needs saving. To only play it again no reading is needed;
    /// this gives its title and length to show.
    ///
    /// # Errors
    ///
    /// [`Error::NoNodes`] when no node is connected, or the request's error,
    /// as when the node lacks the plugin the track came from.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(lavalink: rda_lavalink::Lavalink, saved: Vec<String>)
    /// # -> Result<(), rda_lavalink::Error> {
    /// for track in lavalink.decode_tracks(&saved).await? {
    ///     println!("{} by {}", track.info.title, track.info.author);
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn decode_track(&self, encoded: &str) -> Result<Track, Error> {
        self.start();
        let node = self.best_node().ok_or(Error::NoNodes)?;
        self.inner.nodes[node].rest.decode_track(encoded).await
    }

    /// Reads several saved tracks with one request, in order; see
    /// [`decode_track`](Self::decode_track).
    ///
    /// # Errors
    ///
    /// As [`decode_track`](Self::decode_track). One track the node cannot
    /// read fails the whole request.
    pub async fn decode_tracks<T: AsRef<str>>(&self, encoded: &[T]) -> Result<Vec<Track>, Error> {
        self.start();
        let node = self.best_node().ok_or(Error::NoNodes)?;
        self.inner.nodes[node].rest.decode_tracks(encoded).await
    }

    /// The player of `guild`, if the bot joined voice there through this
    /// client.
    pub fn player(&self, guild: GuildId) -> Option<Player> {
        self.state()
            .players
            .contains_key(&guild)
            .then(|| Player::new(self.clone(), guild))
    }

    /// The players of every guild, by guild ID: for example to save their
    /// queues before the bot stops.
    ///
    /// The list is of this moment; it does not change when players come or go
    /// later.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(lavalink: rda_lavalink::Lavalink) {
    /// for player in lavalink.players() {
    ///     println!("{}: {} tracks wait", player.guild_id(), player.queue().len());
    /// }
    /// # }
    /// ```
    pub fn players(&self) -> Vec<Player> {
        let mut guilds: Vec<GuildId> = self.state().players.keys().copied().collect();
        guilds.sort_unstable();
        let player = |guild| Player::new(self.clone(), guild);
        guilds.into_iter().map(player).collect()
    }

    /// Joins `channel` of `guild` (or moves there) and returns the guild's
    /// player once its node has the voice connection. The bot joins
    /// deafened, as music bots do, unless the builder's
    /// [`self_deaf`](LavalinkBuilder::self_deaf) says otherwise.
    ///
    /// When the player is connected in `channel` already, this returns at
    /// once and changes nothing, so a play command can call it every time.
    ///
    /// # When a join fails
    ///
    /// Discord does not answer when the channel is full or the bot may not
    /// connect to it. A player that was connected in another channel then
    /// goes on there, with its track and its queue. Without such a player
    /// the bot leaves. The same happens when the returned future is dropped
    /// before it is done.
    ///
    /// # Errors
    ///
    /// [`Error::NotAttached`] without a voice state sender (the `rda`
    /// client is not running), [`Error::NoNodes`] when no node is
    /// connected, [`Error::Voice`] when the voice state cannot be sent, and
    /// [`Error::VoiceTimeout`] when Discord's answer does not arrive in time.
    pub async fn join(&self, guild: GuildId, channel: ChannelId) -> Result<Player, Error> {
        self.start();
        // Picked before the lock: `best_node` reads the players too.
        let best = self.best_node();
        let (sender, mut sent, pending, send) = {
            let mut state = self.state();
            let sender = state.sender.clone().ok_or(Error::NotAttached)?;
            state.joins += 1;
            let number = state.joins;
            if let std::collections::hash_map::Entry::Vacant(entry) = state.players.entry(guild) {
                let node = best.ok_or(Error::NoNodes)?;
                entry.insert(Slot::new(node, self.inner.self_deaf));
            }
            let slot = state
                .players
                .get_mut(&guild)
                .ok_or(Error::NoPlayer { guild })?;
            if slot.is_connected_in(channel) {
                return Ok(Player::new(self.clone(), guild));
            }
            let now = self.inner.clock.mono();
            let send = slot.join(channel, number, now, self.inner.join_timeout);
            let sent = slot.voice_sent.subscribe();
            let pending = Pending {
                client: self,
                guild,
                number: Some(number),
            };
            (sender, sent, pending, send)
        };
        sent.mark_unchanged();
        if send
            && let Err(error) = sender.update_voice_state(
                VoiceStateRequest::join(guild, channel).self_deaf(self.inner.self_deaf),
            )
        {
            pending.undo().await;
            return Err(error.into());
        }
        let joined = tokio::select! {
            changed = sent.changed() => changed.is_ok(),
            () = self.inner.clock.sleep(self.inner.join_timeout) => false,
        };
        if joined {
            pending.done();
            return Ok(Player::new(self.clone(), guild));
        }
        pending.undo().await;
        // It may have gone back to the very channel.
        if self.with_slot(guild, |slot| slot.is_connected_in(channel)) == Some(true) {
            return Ok(Player::new(self.clone(), guild));
        }
        Err(Error::VoiceTimeout { guild })
    }

    /// Undoes the join `number`, unless another one replaced it or waits for
    /// the same channel: the player goes back to the channel it was in, or
    /// is removed. Returns the node to destroy it on.
    fn undo_join(&self, guild: GuildId, number: u64) -> Option<usize> {
        let mut state = self.state();
        let slot = state.players.get_mut(&guild)?;
        let index = slot.joins.iter().position(|join| *join == number)?;
        slot.joins.swap_remove(index);
        if !slot.joins.is_empty() || slot.established {
            return None;
        }
        if let Some(before) = slot.before.take() {
            // discord: voice-connections.mdx: a join of a full channel is
            // not answered. The bot is where it was.
            tracing::debug!(%guild, "a move got no answer; the player stays in its channel");
            slot.channel = before.channel;
            slot.voice_session = before.voice_session;
            if slot.server.is_none() {
                // Else one came meanwhile, without a voice state for the
                // move.
                slot.server = before.server;
                slot.voice_latest = before.voice_latest;
            }
            slot.awaiting_channel = false;
            slot.established = true;
            drop(state);
            self.send_voice(guild);
            return None;
        }
        let node = slot.node;
        state.players.remove(&guild);
        let sender = state.sender.clone();
        drop(state);
        // The leave goes out before anything is awaited: sent later, it
        // could undo another join that began in the meantime.
        if let Some(sender) = sender {
            let _ = sender.update_voice_state(VoiceStateRequest::leave(guild));
        }
        Some(node)
    }

    /// Leaves voice in `guild` and destroys its player. Does nothing when
    /// there is no player.
    ///
    /// # Errors
    ///
    /// [`Error::Voice`] when the leave cannot be sent to Discord; the
    /// player is destroyed anyway.
    pub async fn leave(&self, guild: GuildId) -> Result<(), Error> {
        let (slot, sender) = {
            let mut state = self.state();
            (state.players.remove(&guild), state.sender.clone())
        };
        let Some(slot) = slot else {
            return Ok(());
        };
        // Before the await, so it cannot undo a join that begins meanwhile.
        let left = match sender {
            Some(sender) => sender.update_voice_state(VoiceStateRequest::leave(guild)),
            None => Ok(()),
        };
        self.destroy_on(slot.node, guild).await;
        Ok(left?)
    }

    async fn destroy_on(&self, node: usize, guild: GuildId) {
        let node = &self.inner.nodes[node];
        if let Some(session) = node.session()
            && let Err(error) = node.rest.destroy_player(&session, guild).await
        {
            tracing::warn!(node = node.config.name(), %guild, %error, "could not destroy a Lavalink player");
        }
    }

    /// Sends `update` to the node of `guild`'s player and records the
    /// result.
    pub(crate) async fn update(
        &self,
        guild: GuildId,
        update: PlayerUpdate,
    ) -> Result<PlayerInfo, Error> {
        let (node, track_changes) = self
            .with_slot(guild, |slot| (slot.node, slot.track_changes))
            .ok_or(Error::NoPlayer { guild })?;
        let node = &self.inner.nodes[node];
        let session = node.session().ok_or(Error::NoSession)?;
        let info = node.rest.update_player(&session, guild, &update).await?;
        if let Some(slot) = self.state().players.get_mut(&guild) {
            slot.apply(&update, &info, track_changes, self.inner.clock.mono());
            if update.position.is_some() || matches!(update.track, Some(TrackUpdate::Play { .. })) {
                slot.state.position = update.position.unwrap_or_default();
                slot.state_at = Some(self.inner.clock.mono());
                slot.lost_at = None;
            }
        }
        Ok(info)
    }

    /// Reads a slot.
    pub(crate) fn with_slot<T>(&self, guild: GuildId, read: impl FnOnce(&Slot) -> T) -> Option<T> {
        self.state().players.get(&guild).map(read)
    }

    /// Changes a slot.
    pub(crate) fn with_slot_mut<T>(
        &self,
        guild: GuildId,
        change: impl FnOnce(&mut Slot) -> T,
    ) -> Option<T> {
        self.state().players.get_mut(&guild).map(change)
    }

    /// Plays `next` from `guild`'s queue after a track ended, unless the
    /// player has moved on in the meantime. A track the node refuses is
    /// passed over; a node that does not answer is asked again for a while.
    pub(crate) fn play_next(&self, guild: GuildId, mut next: Track) {
        let client = self.clone();
        tokio::spawn(async move {
            let player = Player::new(client.clone(), guild);
            let mut attempts = 0;
            loop {
                let Err(error) = player.start(&next).await else {
                    return;
                };
                tracing::warn!(%guild, %error, "could not play the next queued track");
                let refused = is_refused(&error);
                if !refused && attempts + 1 < PLAY_ATTEMPTS {
                    let wait = Duration::from_secs(1 << attempts);
                    attempts += 1;
                    client.inner.clock.sleep(wait).await;
                    if client.with_slot(guild, |slot| slot.plays(&next)) == Some(true) {
                        continue;
                    }
                    return;
                }
                let following = client.with_slot_mut(guild, |slot| {
                    if !slot.plays(&next) {
                        return None;
                    }
                    if refused {
                        let following = slot.queue.pop();
                        slot.set_track(following);
                    } else if let Some(track) = slot.track.take() {
                        // Not lost: `skip` starts it.
                        tracing::error!(%guild, "the node plays nothing; the queue waits until it is started again with `skip`");
                        slot.queue.push_next(track);
                        slot.set_track(None);
                    }
                    slot.track.clone()
                });
                match following.flatten() {
                    Some(track) => {
                        next = track;
                        attempts = 0;
                    }
                    None => return,
                }
            }
        });
    }

    pub(crate) fn node_name(&self, node: usize) -> &str {
        self.inner.nodes[node].config.name()
    }

    /// The connected node with the lowest score: its penalty plus the
    /// players this client put on it (stats come only once a minute, so
    /// the local count spreads players that join in between).
    fn best_node(&self) -> Option<usize> {
        let players = {
            let state = self.state();
            let mut counts = vec![0usize; self.inner.nodes.len()];
            for slot in state.players.values() {
                counts[slot.node] += 1;
            }
            counts
        };
        self.inner
            .nodes
            .iter()
            .filter_map(|node| {
                let status = node.status();
                status
                    .connected
                    .then(|| (node.index, status.penalty + players[node.index] as f64))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(index, _)| index)
    }

    /// Starts the node connections and the event task, once: needs the
    /// user ID and a Tokio runtime.
    fn start(&self) {
        let (user_id, signals) = {
            let mut state = self.state();
            let Some(user_id) = state.user_id else {
                return;
            };
            if tokio::runtime::Handle::try_current().is_err() {
                return;
            }
            let Some(signals) = state.signals.take() else {
                return;
            };
            (user_id, signals)
        };
        tokio::spawn(handle_signals(Arc::downgrade(&self.inner), signals));
        if self.inner.fake {
            return;
        }
        let identity = Identity {
            user_id: user_id.to_string(),
            client_name: self.inner.client_name.clone(),
        };
        for node in &self.inner.nodes {
            tokio::spawn(node::run(
                Arc::clone(node),
                identity.clone(),
                Arc::clone(&self.inner.clock),
                self.inner.signal_sender.clone(),
                self.inner.cancel.clone(),
            ));
        }
    }

    /// Stops the node connections. Players keep playing on the nodes until
    /// their sessions time out; a new client starts sessions of its own.
    pub fn shutdown(&self) {
        self.inner.cancel.cancel();
    }

    /// Sends the voice connection to the player's node once both halves
    /// are known, unless the node has it already (a voice state that only
    /// changed mute or deafen, or an event heard twice).
    ///
    /// Sends take turns per guild, and one that is no longer the latest
    /// when its turn comes is dropped, so the node never ends up with an
    /// older voice connection than the newest one.
    fn send_voice(&self, guild: GuildId) {
        let (node, voice, generation, turn) = {
            let mut state = self.state();
            let Some(slot) = state.players.get_mut(&guild) else {
                return;
            };
            let Some(voice) = slot.voice() else {
                return;
            };
            if slot
                .voice_latest
                .as_ref()
                .is_some_and(|(node, latest)| *node == slot.node && *latest == voice)
            {
                // Accepted already: a join waiting for it is done. Still
                // on its way: its answer counts.
                if !slot.voice_pending {
                    slot.voice_accepted();
                }
                return;
            }
            slot.voice_generation += 1;
            slot.voice_pending = true;
            slot.voice_latest = Some((slot.node, voice.clone()));
            (
                slot.node,
                voice,
                slot.voice_generation,
                Arc::clone(&slot.voice_turn),
            )
        };
        let client = self.clone();
        tokio::spawn(async move {
            let node = &client.inner.nodes[node];
            let update = PlayerUpdate {
                voice: Some(voice),
                ..PlayerUpdate::default()
            };
            for attempt in 0.. {
                let result = {
                    let _turn = turn.lock().await;
                    let latest = client.with_slot(guild, |slot| slot.voice_generation);
                    if latest != Some(generation) {
                        return;
                    }
                    match node.session() {
                        Some(session) => (node.rest)
                            .update_player(&session, guild, &update)
                            .await
                            .map(drop),
                        None => Err(Error::NoSession),
                    }
                };
                {
                    let mut state = client.state();
                    let Some(slot) = state
                        .players
                        .get_mut(&guild)
                        .filter(|slot| slot.voice_generation == generation)
                    else {
                        return;
                    };
                    let Err(error) = result else {
                        slot.voice_pending = false;
                        slot.voice_accepted();
                        return;
                    };
                    tracing::warn!(node = node.config.name(), %guild, %error, "could not send the voice connection to Lavalink");
                    // A node without a session gets it when it is back, or
                    // the player moves to another one.
                    let down = matches!(error, Error::NoSession);
                    if down || is_refused(&error) || attempt + 1 >= PLAY_ATTEMPTS {
                        slot.voice_pending = false;
                        slot.voice_latest = None;
                        return;
                    }
                }
                // Not while the turn is held: a newer one goes first.
                client
                    .inner
                    .clock
                    .sleep(Duration::from_secs(1 << attempt))
                    .await;
            }
        });
    }

    /// Puts `guild`'s player on `to` at once, and restores what it played
    /// there in the background, when `limit` has room. A node that does not
    /// take it is asked again for a while.
    fn restore(&self, guild: GuildId, to: usize, limit: &Arc<Semaphore>) {
        let (from, assignment) = {
            let mut state = self.state();
            let Some(slot) = state.players.get_mut(&guild) else {
                return;
            };
            let from = std::mem::replace(&mut slot.node, to);
            slot.assignment += 1;
            let assignment = slot.assignment;
            if from != to {
                state.left_behind.push((from, guild));
            }
            (from, assignment)
        };
        let client = self.clone();
        let limit = Arc::clone(limit);
        tokio::spawn(async move {
            let moved = || {
                if from != to {
                    client.inner.metrics.increment(
                        metrics::LAVALINK_PLAYERS_MOVED_TOTAL,
                        &[client.node_name(from)],
                    );
                    let _ = client.inner.events.send(LavalinkEvent::PlayerMoved {
                        guild_id: guild,
                        from: client.node_name(from).to_owned(),
                        to: client.node_name(to).to_owned(),
                    });
                }
            };
            let first = {
                let _permit = limit.acquire().await;
                client.try_restore(guild, assignment).await
            };
            let (mut error, mut restore) = match first {
                Some(Err(failed)) => failed,
                Some(Ok(())) => return moved(),
                None => return,
            };
            for attempt in 0..PLAY_ATTEMPTS {
                let track = client.with_slot(guild, |slot| slot.track.clone()).flatten();
                if let (true, Some(track)) = (is_refused(&error), track) {
                    // The voice connection was refused along with the track.
                    client.send_voice(guild);
                    client.play_next(guild, track);
                    return moved();
                }
                client
                    .inner
                    .clock
                    .sleep(Duration::from_secs(1 << attempt))
                    .await;
                let current = client.with_slot(guild, |slot| slot.restores == restore);
                // Without a session the node is down again: its return, or
                // the end of its grace period, restores the player.
                if current != Some(true) || client.inner.nodes[to].session().is_none() {
                    return;
                }
                let tried = {
                    let _permit = limit.acquire().await;
                    client.try_restore(guild, assignment).await
                };
                match tried {
                    Some(Err(next)) => (error, restore) = next,
                    Some(Ok(())) => return moved(),
                    None => return,
                }
            }
            tracing::error!(node = client.node_name(to), %guild, "gave up restoring a Lavalink player");
        });
    }

    /// One attempt of [`restore`](Self::restore): `None` without a player or
    /// after a newer assignment, and the error with the number of this
    /// restore when it failed.
    async fn try_restore(
        &self,
        guild: GuildId,
        assignment: u64,
    ) -> Option<Result<(), (Error, u64)>> {
        let (node, restore, update) = {
            let mut state = self.state();
            let now = self.inner.clock.mono();
            let slot = state
                .players
                .get_mut(&guild)
                .filter(|slot| slot.assignment == assignment)?;
            slot.restores += 1;
            // The restore carries the voice connection: it is the latest
            // one sent.
            slot.voice_generation += 1;
            slot.voice_pending = false;
            slot.voice_latest = slot.voice().map(|voice| (slot.node, voice));
            if let Some(before) = &mut slot.before {
                // Not what this node has.
                before.voice_latest = None;
            }
            let update = PlayerUpdate {
                track: slot.track.as_ref().map(|track| TrackUpdate::Play {
                    encoded: track.encoded.clone(),
                    user_data: track.user_data.clone(),
                }),
                position: slot.track.as_ref().map(|_| slot.restore_position(now)),
                end_time: slot.end_time.map_or(Patch::Absent, Patch::Set),
                volume: Some(slot.volume),
                paused: Some(slot.paused),
                filters: slot.filters.clone(),
                voice: slot.voice(),
                ..PlayerUpdate::default()
            };
            (slot.node, slot.restores, update)
        };
        if let Err(error) = self.update(guild, update).await {
            if let Some(slot) = self.state().players.get_mut(&guild) {
                slot.voice_latest = None;
            }
            tracing::warn!(node = self.node_name(node), %guild, %error, "could not restore a Lavalink player");
            return Some(Err((error, restore)));
        }
        Some(Ok(()))
    }

    /// Asks Discord for a new voice connection after it closed the node's
    /// with `code`, if a new one is what it takes.
    fn reconnect_voice(&self, guild: GuildId, node: usize, code: u16) {
        // discord: opcodes-and-status-codes, "Voice Close Event Codes": 4006
        // session no longer valid, 4009 session timeout. The voice state
        // events tell about 4014 and 4022.
        if !matches!(code, 4006 | 4009) {
            return;
        }
        let (sender, channel, deaf) = {
            let mut state = self.state();
            let sender = state.sender.clone();
            let Some(slot) = state.players.get_mut(&guild) else {
                return;
            };
            // Of a copy left on another node, or a new one is on its way.
            if slot.node != node || !slot.channel.is_some_and(|at| slot.is_connected_in(at)) {
                return;
            }
            let (Some(sender), Some(channel)) = (sender, slot.channel) else {
                return;
            };
            let now = self.inner.clock.mono();
            let (tries, last) = slot.reconnects;
            let stable = last.is_none_or(|last| now >= last + STABLE_AFTER);
            let tries = if stable { 1 } else { tries + 1 };
            if tries > MAX_RECONNECTS {
                tracing::error!(%guild, code, "Discord closes every voice connection of the Lavalink player; it plays on without being heard");
                return;
            }
            slot.reconnects = (tries, Some(now));
            slot.server = None;
            slot.spare_server = None;
            slot.voice_latest = None;
            (sender, channel, slot.self_deaf)
        };
        tracing::debug!(%guild, code, "asking for a new voice connection for the Lavalink player");
        if let Err(error) =
            sender.update_voice_state(VoiceStateRequest::join(guild, channel).self_deaf(deaf))
        {
            tracing::warn!(%guild, %error, "could not ask for a new voice connection");
        }
    }

    /// Moves the players of nodes that are down past their grace period
    /// to `best_node`.
    fn rehome(&self, only: Option<usize>, limits: &[Arc<Semaphore>]) {
        let orphans: Vec<GuildId> = {
            let state = self.state();
            state
                .players
                .iter()
                .filter(|(_, slot)| {
                    only.is_none_or(|node| slot.node == node)
                        && state.grace_over[slot.node]
                        && !self.inner.nodes[slot.node].status().connected
                })
                .map(|(guild, _)| *guild)
                .collect()
        };
        for guild in orphans {
            if let Some(to) = self.best_node() {
                self.restore(guild, to, &limits[to]);
            }
        }
    }
}

/// A join until it has succeeded. Dropped before, for example because the
/// caller stopped waiting, it is undone.
struct Pending<'a> {
    client: &'a Lavalink,
    guild: GuildId,
    number: Option<u64>,
}

impl Pending<'_> {
    fn done(mut self) {
        self.number = None;
    }

    async fn undo(mut self) {
        if let Some(number) = self.number.take()
            && let Some(node) = self.client.undo_join(self.guild, number)
        {
            self.client.destroy_on(node, self.guild).await;
        }
    }
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Some(number) = self.number.take()
            && let Some(node) = self.client.undo_join(self.guild, number)
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            let (client, guild) = (self.client.clone(), self.guild);
            runtime.spawn(async move { client.destroy_on(node, guild).await });
        }
    }
}

/// Handles what the node tasks report, until the client is gone.
///
/// It never waits for a node: one that answers slowly must not hold up the
/// queues of all guilds. Requests run in tasks of their own, a limited number
/// per node.
async fn handle_signals(inner: Weak<Inner>, mut signals: mpsc::UnboundedReceiver<Signal>) {
    let limits: Vec<Arc<Semaphore>> = match inner.upgrade() {
        Some(inner) => (inner.nodes.iter())
            .map(|_| Arc::new(Semaphore::new(NODE_REQUESTS)))
            .collect(),
        None => return,
    };
    while let Some(signal) = signals.recv().await {
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let client = Lavalink { inner };
        match signal {
            #[cfg(feature = "test-util")]
            Signal::Handled(done) => {
                let _ = done.send(());
            }
            Signal::Ready { node, resumed } => {
                let left_behind: Vec<GuildId> = {
                    let mut state = client.state();
                    // Back: a grace period still running is over.
                    state.node_drops[node] += 1;
                    state.grace_over[node] = false;
                    if resumed {
                        // It played on meanwhile.
                        for slot in state.players.values_mut() {
                            if slot.node == node {
                                slot.lost_at = None;
                            }
                        }
                    }
                    let (here, elsewhere) = std::mem::take(&mut state.left_behind)
                        .into_iter()
                        .partition(|(from, _)| *from == node);
                    state.left_behind = elsewhere;
                    here.into_iter().map(|(_, guild)| guild).collect()
                };
                if resumed {
                    // What came for its players in the meantime.
                    let missing: Vec<GuildId> = (client.state().players.iter())
                        .filter(|(_, slot)| slot.node == node && slot.voice_latest.is_none())
                        .map(|(guild, _)| *guild)
                        .collect();
                    for guild in missing {
                        client.send_voice(guild);
                    }
                    for guild in left_behind {
                        let (client, limit) = (client.clone(), Arc::clone(&limits[node]));
                        tokio::spawn(async move {
                            let _permit = limit.acquire().await;
                            // Unless it has come back here meanwhile.
                            if client.with_slot(guild, |slot| slot.node == node) != Some(true) {
                                client.destroy_on(node, guild).await;
                            }
                        });
                    }
                }
                let _ = client.inner.events.send(LavalinkEvent::NodeReady {
                    node: client.node_name(node).to_owned(),
                    resumed,
                });
                if !resumed {
                    // The node lost its players: send back the ones that
                    // stayed assigned to it.
                    let guilds: Vec<GuildId> = client
                        .state()
                        .players
                        .iter()
                        .filter(|(_, slot)| slot.node == node)
                        .map(|(guild, _)| *guild)
                        .collect();
                    for guild in guilds {
                        client.restore(guild, node, &limits[node]);
                    }
                }
                // Players stranded on nodes that are down can come here.
                client.rehome(None, &limits);
            }
            Signal::Down { node } => {
                let _ = client.inner.events.send(LavalinkEvent::NodeDown {
                    node: client.node_name(node).to_owned(),
                });
                // A short drop is resumed and the node's players keep
                // playing there: they move only if it stays down.
                let grace = client.inner.nodes[node].config.rehome_grace();
                let down = {
                    let now = client.inner.clock.mono();
                    let mut state = client.state();
                    state.node_drops[node] += 1;
                    state.grace_over[node] = grace.is_zero();
                    for slot in state.players.values_mut() {
                        if slot.node == node && slot.lost_at.is_none() {
                            slot.lost_at = Some(now);
                        }
                    }
                    state.node_drops[node]
                };
                if grace.is_zero() {
                    client.rehome(Some(node), &limits);
                } else {
                    let clock = Arc::clone(&client.inner.clock);
                    let cancel = client.inner.cancel.clone();
                    let signals = client.inner.signal_sender.clone();
                    tokio::spawn(async move {
                        tokio::select! {
                            () = cancel.cancelled() => {}
                            () = clock.sleep(grace) => {
                                let _ = signals.send(Signal::GraceOver { node, down });
                            }
                        }
                    });
                }
            }
            Signal::GraceOver { node, down } => {
                let current = {
                    let mut state = client.state();
                    let current = state.node_drops[node] == down;
                    if current {
                        state.grace_over[node] = true;
                    }
                    current
                };
                if current {
                    client.rehome(Some(node), &limits);
                }
            }
            Signal::Message { node, message } => match message {
                Incoming::PlayerStateUpdate(update) => {
                    let now = client.inner.clock.mono();
                    // Only the player's own node reports on it: a node it
                    // moved away from may still run a copy until that copy
                    // is destroyed.
                    if let Some(slot) = client.state().players.get_mut(&update.guild_id)
                        && slot.node == node
                    {
                        slot.state = update.state;
                        slot.state_at = Some(now);
                        slot.lost_at = None;
                    }
                }
                Incoming::Event(event) => {
                    let next = {
                        let mut state = client.state();
                        let slot = event
                            .guild_id()
                            .and_then(|guild| state.players.get_mut(&guild));
                        match slot {
                            // An event of a copy left on another node.
                            Some(slot) if slot.node != node => continue,
                            Some(slot) => {
                                // The one that replaced a track is stored
                                // already, and may be the same song again.
                                if let Event::TrackEnd { track, reason, .. } = &event
                                    && *reason != TrackEndReason::Replaced
                                    && let Some(skipped) = &mut slot.skipped
                                    && skipped.track.encoded == track.encoded
                                {
                                    skipped.ended = true;
                                    None
                                } else if let Event::TrackEnd { track, reason, .. } = &event
                                    && *reason != TrackEndReason::Replaced
                                    && slot.plays(track)
                                {
                                    // The built-in queue plays on; held as
                                    // the current track at once, so a track
                                    // enqueued meanwhile waits behind it.
                                    let next = slot.queue.advance(Some(track), reason);
                                    slot.set_track(next.clone());
                                    next
                                } else {
                                    None
                                }
                            }
                            None => None,
                        }
                    };
                    if let (Some(next), Some(guild)) = (next, event.guild_id()) {
                        client.play_next(guild, next);
                    }
                    let failure = match &event {
                        Event::TrackException { .. } => Some("exception"),
                        Event::TrackStuck { .. } => Some("stuck"),
                        _ => None,
                    };
                    if let Some(kind) = failure {
                        client.inner.metrics.increment(
                            metrics::LAVALINK_TRACK_FAILURES_TOTAL,
                            &[client.node_name(node), kind],
                        );
                    }
                    if let Event::WebSocketClosed { guild_id, code, .. } = &event {
                        client.reconnect_voice(*guild_id, node, *code);
                    }
                    let _ = client.inner.events.send(LavalinkEvent::Player(event));
                }
                _ => {}
            },
        }
    }
}

impl Lavalink {
    /// The shard `shard` resumed: sends the voice states again that Discord
    /// has not answered. An answer from before the outage was replayed by
    /// now, so they never reached Discord.
    fn ask_again(&self, shard: u32) {
        let now = self.inner.clock.mono();
        let (sender, joins) = {
            let mut state = self.state();
            let Some(sender) = state.sender.clone() else {
                return;
            };
            let joins: Vec<(GuildId, ChannelId, bool)> = state
                .players
                .iter_mut()
                .filter(|(guild, _)| sender.shard_of(**guild).is_none_or(|of| of == shard))
                .filter(|(_, slot)| slot.awaiting_channel || slot.rejoining)
                .filter_map(|(guild, slot)| {
                    slot.rejoin_asked = Some(now);
                    Some((*guild, slot.channel?, slot.self_deaf))
                })
                .collect();
            (sender, joins)
        };
        for (guild, channel, deaf) in joins {
            if let Err(error) =
                sender.update_voice_state(VoiceStateRequest::join(guild, channel).self_deaf(deaf))
            {
                tracing::warn!(%guild, %error, "could not ask to join voice again after an outage");
            }
        }
    }

    /// The shard `shard` lost its session for now, or has it back.
    fn shard_offline(&self, shard: u32, offline: bool) {
        let mut state = self.state();
        let sender = state.sender.clone();
        for (guild, slot) in &mut state.players {
            let of = sender.as_ref().and_then(|sender| sender.shard_of(*guild));
            if of.is_none_or(|of| of == shard) {
                slot.offline = offline;
                slot.shard_changes += 1;
            }
        }
    }

    /// The shard `shard` stopped for good, and the voice connections of its
    /// guilds with it: ends their players.
    fn shard_closed(&self, shard: u32) {
        let gone: Vec<(GuildId, usize)> = {
            let mut state = self.state();
            let sender = state.sender.clone();
            state
                .players
                .extract_if(|guild, _| {
                    let of = sender.as_ref().and_then(|sender| sender.shard_of(*guild));
                    of.is_none_or(|of| of == shard)
                })
                .map(|(guild, slot)| (guild, slot.node))
                .collect()
        };
        for (guild, node) in gone {
            let client = self.clone();
            tokio::spawn(async move { client.disconnected(node, guild).await });
        }
    }

    /// Destroys the player that `guild` had on `node`, and reports it.
    async fn disconnected(&self, node: usize, guild: GuildId) {
        self.destroy_on(node, guild).await;
        let _ = self
            .inner
            .events
            .send(LavalinkEvent::PlayerDisconnected { guild_id: guild });
    }

    /// Ends the player of `guild` unless a voice state with a channel, after
    /// the first `states` ones, says in time that the bot joined again. The
    /// time starts again whenever the shard was away or got a new session.
    fn expect_rejoin(&self, guild: GuildId, states: u64) {
        let client = self.clone();
        tokio::spawn(async move {
            let shard = |slot: &Slot| (slot.shard_changes, slot.offline);
            let mut before = client.with_slot(guild, shard);
            loop {
                tokio::select! {
                    () = client.inner.clock.sleep(client.inner.reconnect_timeout) => {}
                    () = client.inner.cancel.cancelled() => return,
                }
                let now = client.with_slot(guild, shard);
                if now.is_none_or(|(_, offline)| !offline) && now == before {
                    break;
                }
                before = now;
            }
            let (node, sender) = {
                let mut state = client.state();
                let gone = state
                    .players
                    .get(&guild)
                    .is_some_and(|slot| slot.rejoining && slot.voice_states == states);
                if !gone {
                    return;
                }
                let node = state.players.remove(&guild).map(|slot| slot.node);
                (node, state.sender.clone())
            };
            // Should the join be answered after all.
            if let Some(sender) = sender {
                let _ = sender.update_voice_state(VoiceStateRequest::leave(guild));
            }
            if let Some(node) = node {
                client.disconnected(node, guild).await;
            }
        });
    }

    /// Sends the known voice server after all when a move brought no new one.
    async fn reuse_server(&self, guild: GuildId, states: u64) {
        self.inner.clock.sleep(REUSE_AFTER).await;
        let reuse = self.with_slot_mut(guild, |slot| {
            slot.voice_states == states && std::mem::take(&mut slot.outdated_server)
        });
        if reuse == Some(true) {
            self.send_voice(guild);
        }
    }
}

/// For `testing`, which stands in for the only node and for Discord.
#[cfg(feature = "test-util")]
impl Lavalink {
    /// Sends the voice states to `sender`, whatever is attached later.
    pub(crate) fn pretend(&self, sender: Arc<dyn VoiceShardSender>) {
        self.state().sender = Some(sender);
    }

    /// Reports what the node's connection would, and waits until it is
    /// handled.
    pub(crate) async fn report(&self, signals: impl IntoIterator<Item = Signal>) {
        self.start();
        for signal in signals {
            let _ = self.inner.signal_sender.send(signal);
        }
        let (done, handled) = tokio::sync::oneshot::channel();
        let _ = self.inner.signal_sender.send(Signal::Handled(done));
        let _ = handled.await;
    }

    /// The node starts a session, or its connection is gone.
    pub(crate) async fn pretend_session(&self, session: Option<String>) {
        let signal = match session {
            Some(_) => Signal::Ready {
                node: 0,
                resumed: false,
            },
            None => Signal::Down { node: 0 },
        };
        self.inner.nodes[0].pretend(session);
        self.report([signal]).await;
    }

    /// As [`pretend_session`](Self::pretend_session) with a session, before
    /// the client has started.
    pub(crate) fn pretend_connected(&self, session: String) {
        self.inner.nodes[0].pretend(Some(session));
    }
}

impl VoiceConnector for Lavalink {
    fn attach(&self, sender: Arc<dyn VoiceShardSender>) {
        if self.inner.fake {
            // Joins are answered without Discord.
            return;
        }
        self.state().sender = Some(sender);
        self.start();
    }

    fn on_voice_state(&self, state: &VoiceState) {
        let Some(guild) = state.guild_id else {
            return;
        };
        {
            let mut players = self.state();
            if players.user_id.is_some_and(|user| user != state.user_id) {
                return;
            }
            match state.channel_id {
                None => {
                    if let Some(slot) = players.players.get_mut(&guild)
                        && (slot.awaiting_channel || slot.rejoining)
                    {
                        tracing::debug!(%guild, "ignored a voice state without a channel while joining");
                        // Should the bot really be out: there is nothing to
                        // go back to, and the join's timeout or this one
                        // ends the player.
                        slot.before = None;
                        if !slot.awaiting_channel {
                            let states = slot.voice_states;
                            drop(players);
                            self.expect_rejoin(guild, states);
                        }
                        return;
                    }
                    // Left or disconnected: the voice connection is gone.
                    let Some(slot) = players.players.remove(&guild) else {
                        return;
                    };
                    drop(players);
                    let client = self.clone();
                    tokio::spawn(async move { client.disconnected(slot.node, guild).await });
                    return;
                }
                Some(channel) => {
                    let Some(slot) = players.players.get_mut(&guild) else {
                        return;
                    };
                    if slot.awaiting_channel
                        && slot.channel != Some(channel)
                        && (slot.before.as_ref()).is_some_and(|at| at.channel == Some(channel))
                    {
                        // Still about the channel the player moves away from
                        // (the bot was muted there, for example).
                        return;
                    }
                    let session = Some(state.session_id.to_string());
                    let changed = slot.channel != Some(channel) || slot.voice_session != session;
                    slot.channel = Some(channel);
                    slot.awaiting_channel = false;
                    slot.rejoining = false;
                    slot.before = None;
                    slot.voice_session = session;
                    slot.voice_states += 1;
                    if changed {
                        let now = self.inner.clock.mono();
                        let spare = slot
                            .spare_server
                            .take()
                            .is_some_and(|at| now <= at + HALVES_WITHIN);
                        slot.needs_server = !spare;
                        slot.outdated_server = !spare && slot.server.is_some();
                        if slot.outdated_server {
                            // The new one is on its way.
                            let states = slot.voice_states;
                            let client = self.clone();
                            tokio::spawn(async move { client.reuse_server(guild, states).await });
                        }
                    }
                }
            }
        }
        self.send_voice(guild);
    }

    fn on_voice_server(&self, server: &VoiceServerUpdate) {
        // discord: discord-api-docs developers/topics/voice-connections.mdx,
        // "Retrieving Voice Server Information": a null endpoint means the
        // voice server is being reallocated; wait for the next update.
        let Some(endpoint) = &server.endpoint else {
            return;
        };
        {
            let mut state = self.state();
            let Some(slot) = state.players.get_mut(&server.guild_id) else {
                return;
            };
            slot.server = Some((server.token.to_string(), endpoint.to_string()));
            slot.outdated_server = false;
            if !std::mem::take(&mut slot.needs_server) {
                slot.spare_server = Some(self.inner.clock.mono());
            }
        }
        self.send_voice(server.guild_id);
    }

    fn on_shard_session(&self, shard: u32, change: ShardSessionChange) {
        if self.inner.fake {
            return;
        }
        let user_id = match change {
            ShardSessionChange::Reidentified { user_id, .. } => user_id,
            ShardSessionChange::Resumed => {
                self.shard_offline(shard, false);
                return self.ask_again(shard);
            }
            ShardSessionChange::Offline => return self.shard_offline(shard, true),
            ShardSessionChange::Closed => return self.shard_closed(shard),
            _ => return,
        };
        let now = self.inner.clock.mono();
        let (sender, rejoin) = {
            let mut state = self.state();
            state.user_id = Some(user_id);
            let Some(sender) = state.sender.clone() else {
                drop(state);
                self.start();
                return;
            };
            // A new main gateway session ends the voice connections of the
            // old one: join the channels again to get new ones.
            // The rejoin brings a new voice session and server.
            let rejoin: Vec<(GuildId, ChannelId, bool, u64)> = state
                .players
                .iter_mut()
                .filter(|(guild, _)| sender.shard_of(**guild).is_none_or(|of| of == shard))
                .filter_map(|(guild, slot)| {
                    slot.forget_voice();
                    slot.before = None;
                    slot.rejoining = slot.channel.is_some();
                    slot.rejoin_asked = Some(now);
                    slot.offline = false;
                    slot.shard_changes += 1;
                    Some((*guild, slot.channel?, slot.self_deaf, slot.voice_states))
                })
                .collect();
            (sender, rejoin)
        };
        self.start();
        for (guild, channel, deaf, states) in rejoin {
            if let Err(error) =
                sender.update_voice_state(VoiceStateRequest::join(guild, channel).self_deaf(deaf))
            {
                tracing::warn!(%guild, %error, "could not rejoin voice after a new gateway session");
            }
            // discord: voice-connections.mdx: a join of a full channel is
            // not answered.
            self.expect_rejoin(guild, states);
        }
    }
}
