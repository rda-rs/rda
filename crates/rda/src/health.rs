//! The health of a running [`Client`](crate::client::Client): whether it is
//! alive, whether it is ready to serve, and why not.
//!
//! [`Client::health`](crate::client::Client::health) returns a [`Health`]
//! snapshot. Its [`state`](Health::state) follows this state machine:
//!
//! ```text
//! Starting ──► Ready ◄──► Degraded{reasons} ──► Draining ──► Stopped
//!     │
//!     └──────► Fatal{reason} (terminal)
//! ```
//!
//! - [`Starting`](HealthState::Starting): the client is reading the
//!   application, syncing commands and connecting; not every shard has
//!   been ready yet.
//! - [`Ready`](HealthState::Ready): every shard is connected and has
//!   received its guilds.
//! - [`Degraded`](HealthState::Degraded): the client was ready, but
//!   something is missing now, listed in [`DegradedReasons`]; for example a
//!   shard is reconnecting, or pausing for half an hour after the same
//!   failure kept repeating
//!   ([`RECONNECT_BUDGET_EXHAUSTED`](DegradedReasons::RECONNECT_BUDGET_EXHAUSTED)).
//!   It returns to `Ready` by itself.
//! - [`Draining`](HealthState::Draining): shutdown began; running handlers
//!   get time to finish.
//! - [`Stopped`](HealthState::Stopped): the client stopped normally.
//! - [`Fatal`](HealthState::Fatal): the client stopped because of a problem
//!   only its owner can fix, such as a revoked token or a disallowed
//!   intent. It stays in this state.
//!   The same state, with the reason of the last run, is shown while a
//!   client with a durable [`Store`](crate::store::Store) waits before it
//!   connects again after a fatal error in an earlier run (crash-loop
//!   protection; see
//!   [`ClientBuilder::store`](crate::client::ClientBuilder::store)); the
//!   process is still live then, and the client goes on to `Starting`.
//!
//! Two yes/no questions are answered from the state, as orchestrators such
//! as Kubernetes ask them:
//!
//! - **Liveness** ([`Health::liveness`]): should the process keep running?
//!   It fails only once the client is `Fatal` (not while it waits after
//!   an earlier run's fatal error) or `Stopped`. A Discord
//!   outage does not fail it: restarting would not help, and every restart
//!   spends a session start.
//! - **Readiness** ([`Health::readiness`]): is the bot serving? It needs
//!   the state `Ready` or `Degraded`, and every shard ready. A shard that
//!   was ready and is reconnecting still counts as ready for 5 minutes
//!   ([`READINESS_GRACE`]), so a short reconnect does not flap the probe.
//!
//! A shard counts as ready once it received `READY` (or `RESUMED`) and a
//! `GUILD_CREATE` (or `GUILD_DELETE`) for every guild `READY` listed. A
//! guild whose `GUILD_CREATE` did not parse or was too large counts once
//! the cache's automatic refresh has restored it over REST. A guild
//! Discord never sends (during an outage) holds the shard back for at
//! most 15 seconds after the last guild arrived ([`GUILD_WAIT`]).
//! Without the `GUILDS` intent no guilds are sent, so the shard is ready
//! with `READY`.
//!
//! The client can serve these answers over HTTP for probes, together
//! with its [metrics](crate::client::Client::metrics_text) for
//! Prometheus: see
//! [`ClientBuilder::health_server`](crate::client::ClientBuilder::health_server).

use std::collections::HashSet;
use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_gateway::dispatch::{Dispatch, Envelope, Lifecycle, Overflow, Payload};
use rda_http::client::WeakHttp;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::id::GuildId;

pub(crate) mod server;

/// How long a shard waits for the guilds `READY` listed, counted from the
/// last guild that arrived. After that the shard counts as ready even if
/// some guilds never came (they are unavailable because of an outage).
pub const GUILD_WAIT: Duration = Duration::from_secs(15);

/// How long a shard that was ready may be reconnecting before readiness
/// fails. Short reconnects are normal; a shard down for longer is an
/// outage worth reporting.
pub const READINESS_GRACE: Duration = Duration::from_secs(5 * 60);

/// Why a client is [`Degraded`](HealthState::Degraded): a set of reasons.
///
/// ```
/// use rda::health::DegradedReasons;
///
/// let reasons = DegradedReasons::SHARDS_NOT_READY | DegradedReasons::MEMORY_PRESSURE;
/// assert!(reasons.contains(DegradedReasons::SHARDS_NOT_READY));
/// assert_eq!(reasons.to_string(), "shards_not_ready, memory_pressure");
/// ```
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DegradedReasons(u16);

impl DegradedReasons {
    /// At least one shard is not ready: it is reconnecting, or loading its
    /// guilds after a new session.
    pub const SHARDS_NOT_READY: Self = Self(1 << 0);
    /// TLS connections fail. Reserved: not reported by this version yet.
    pub const TLS: Self = Self(1 << 1);
    /// The saved session snapshot is too old to resume from. Reserved: not
    /// reported by this version yet.
    pub const SNAPSHOT_STALE: Self = Self(1 << 2);
    /// Discord sends payloads whose shape RDA does not expect. Reserved:
    /// not reported by this version yet.
    pub const SCHEMA_DRIFT: Self = Self(1 << 3);
    /// The bot only reads: it runs a dry run
    /// ([`ClientBuilder::dry_run`](crate::client::ClientBuilder::dry_run)),
    /// so REST calls that change something are not sent. Reported for as
    /// long as the dry run lasts, so a dry run is never mistaken for a
    /// live bot.
    pub const READ_ONLY: Self = Self(1 << 4);
    /// REST calls sent with the bot token cannot go out; gateway events
    /// are still processed. Reported while the REST client's
    /// [circuit breakers](rda_http::circuit) are open for its host or for
    /// every group of routes
    /// ([`Http::rest_unavailable`](rda_http::client::Http::rest_unavailable)),
    /// that is while Discord's API fails with server errors or timeouts.
    /// Interaction responses are still attempted.
    pub const GATEWAY_ONLY: Self = Self(1 << 5);
    /// The process is short of memory and sheds work. Reserved: not
    /// reported by this version yet.
    pub const MEMORY_PRESSURE: Self = Self(1 << 6);
    /// A proxy the bot uses cannot be reached. Reserved: not reported by
    /// this version yet.
    pub const PROXY_UNAVAILABLE: Self = Self(1 << 7);
    /// At least one shard used its reconnect budget up: the same
    /// connection failure kept repeating, so the shard stays offline for
    /// 30 minutes before it starts over with a new session (its readiness
    /// is [`BackingOff`](ShardReadiness::BackingOff)). Reported until the
    /// pause ends. The cause is outside the bot, usually the network
    /// between the bot and Discord or a Discord outage; the error log of
    /// the shard names the last failure.
    pub const RECONNECT_BUDGET_EXHAUSTED: Self = Self(1 << 8);

    /// Every reason with its name, in bit order.
    const NAMES: [(Self, &'static str); 9] = [
        (Self::SHARDS_NOT_READY, "shards_not_ready"),
        (Self::TLS, "tls"),
        (Self::SNAPSHOT_STALE, "snapshot_stale"),
        (Self::SCHEMA_DRIFT, "schema_drift"),
        (Self::READ_ONLY, "read_only"),
        (Self::GATEWAY_ONLY, "gateway_only"),
        (Self::MEMORY_PRESSURE, "memory_pressure"),
        (Self::PROXY_UNAVAILABLE, "proxy_unavailable"),
        (
            Self::RECONNECT_BUDGET_EXHAUSTED,
            "reconnect_budget_exhausted",
        ),
    ];

    /// Every reason, including the reserved ones: the full set of values
    /// of the `mode` label.
    pub const fn all() -> Self {
        Self(0x1ff)
    }

    /// No reasons.
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Whether the set has no reasons.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Whether every reason of `other` is in the set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// The snake_case names of the reasons in the set, such as
    /// `shards_not_ready`, in a fixed order. These are also the values of
    /// the `mode` label of the
    /// [`DEGRADED_MODE`](crate::metrics::DEGRADED_MODE) metric.
    pub fn names(self) -> impl Iterator<Item = &'static str> {
        Self::NAMES
            .into_iter()
            .filter(move |(reason, _)| self.contains(*reason))
            .map(|(_, name)| name)
    }
}

impl std::ops::BitOr for DegradedReasons {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl std::ops::BitOrAssign for DegradedReasons {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

impl fmt::Display for DegradedReasons {
    /// The names, separated by `, `; `none` for an empty set.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_empty() {
            return f.write_str("none");
        }
        for (index, name) in self.names().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            f.write_str(name)?;
        }
        Ok(())
    }
}

impl fmt::Debug for DegradedReasons {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DegradedReasons({self})")
    }
}

/// Where a client is in its life; see the [module docs](self) for the
/// transitions.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HealthState {
    /// Starting up: not every shard has been ready yet.
    Starting,
    /// Every shard is ready.
    Ready,
    /// The client was ready, but something is missing now.
    Degraded(DegradedReasons),
    /// Shutdown began; handlers are finishing.
    Draining,
    /// The client stopped normally (or never ran).
    Stopped,
    /// The client stopped for good because of a problem its owner must
    /// fix; the text says what went wrong.
    Fatal(String),
}

impl HealthState {
    /// The state's snake_case name: `starting`, `ready`, `degraded`,
    /// `draining`, `stopped` or `fatal`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Degraded(_) => "degraded",
            Self::Draining => "draining",
            Self::Stopped => "stopped",
            Self::Fatal(_) => "fatal",
        }
    }
}

impl fmt::Display for HealthState {
    /// The [name](Self::name), followed by the reasons of `Degraded` in
    /// parentheses or the reason of `Fatal` after a colon.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Degraded(reasons) => write!(f, "degraded ({reasons})"),
            Self::Fatal(reason) => write!(f, "fatal: {reason}"),
            other => f.write_str(other.name()),
        }
    }
}

/// How far one shard is from serving events.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ShardReadiness {
    /// Connecting and identifying; no session yet.
    Connecting,
    /// The session started (`READY`), and guilds it listed are still
    /// arriving.
    Loading {
        /// Guilds listed in `READY` that have not arrived yet.
        pending_guilds: usize,
    },
    /// Connected, with every guild received.
    Ready,
    /// The connection dropped and the shard is reconnecting: resuming the
    /// session when Discord allows, otherwise starting a new one.
    Resuming,
    /// The same connection failure kept repeating until the shard used its
    /// reconnect budget up: it stays offline for 30 minutes, then starts
    /// over with a new session (and is [`Resuming`](Self::Resuming) again).
    /// See [`DegradedReasons::RECONNECT_BUDGET_EXHAUSTED`].
    BackingOff,
    /// The shard stopped and will not reconnect.
    Disconnected,
}

impl ShardReadiness {
    /// The snake_case name: `connecting`, `loading`, `ready`, `resuming`,
    /// `backing_off` or `disconnected`. These are also the values of the `state` label
    /// of the [`GATEWAY_SHARD_STATUS`](crate::metrics::GATEWAY_SHARD_STATUS)
    /// metric.
    pub fn name(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Loading { .. } => "loading",
            Self::Ready => "ready",
            Self::Resuming => "resuming",
            Self::BackingOff => "backing_off",
            Self::Disconnected => "disconnected",
        }
    }
}

impl fmt::Display for ShardReadiness {
    /// The [name](Self::name); for `Loading` with the number of pending
    /// guilds, such as `loading (3 guilds pending)`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Loading { pending_guilds } => {
                write!(f, "loading ({pending_guilds} guilds pending)")
            }
            other => f.write_str(other.name()),
        }
    }
}

/// The answer to a liveness or readiness question, in the three words
/// health endpoints use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ProbeStatus {
    /// The check passes and the client is [`Ready`](HealthState::Ready).
    Ok,
    /// The check passes, but the client is not fully ready (starting,
    /// degraded or draining).
    Degraded,
    /// The check fails.
    Unhealthy,
}

impl ProbeStatus {
    /// Whether the check passes: `Ok` or `Degraded`.
    pub fn passes(self) -> bool {
        !matches!(self, Self::Unhealthy)
    }

    /// The status word: `ok`, `degraded` or `unhealthy`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Degraded => "degraded",
            Self::Unhealthy => "unhealthy",
        }
    }
}

impl fmt::Display for ProbeStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A snapshot of a client's health, from
/// [`Client::health`](crate::client::Client::health). See the
/// [module docs](self) for what each part means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Health {
    state: HealthState,
    first_shard: u32,
    shards: Vec<ShardReadiness>,
    live: bool,
    ready: bool,
}

impl Health {
    /// Where the client is in its life.
    pub fn state(&self) -> &HealthState {
        &self.state
    }

    /// The readiness of each shard this process runs, in order from
    /// [`first_shard`](Self::first_shard): `shards()[i]` is shard
    /// `first_shard() + i`. Empty until the client learned which shards to
    /// run.
    pub fn shards(&self) -> &[ShardReadiness] {
        &self.shards
    }

    /// The number of the first shard this process runs: 0 unless the
    /// client runs a [shard range](crate::client::ClientBuilder::shards)
    /// that starts later.
    pub fn first_shard(&self) -> u32 {
        self.first_shard
    }

    /// Whether the process should keep running: fails once the client is
    /// [`Fatal`](HealthState::Fatal) or [`Stopped`](HealthState::Stopped).
    pub fn liveness(&self) -> ProbeStatus {
        self.word(self.live)
    }

    /// Whether the bot is serving: every shard is ready (or was ready less
    /// than [`READINESS_GRACE`] ago) and the client is
    /// [`Ready`](HealthState::Ready) or [`Degraded`](HealthState::Degraded).
    pub fn readiness(&self) -> ProbeStatus {
        self.word(self.ready)
    }

    fn word(&self, passes: bool) -> ProbeStatus {
        match (passes, &self.state) {
            (false, _) => ProbeStatus::Unhealthy,
            (true, HealthState::Ready) => ProbeStatus::Ok,
            (true, _) => ProbeStatus::Degraded,
        }
    }
}

/// Where a run of the client is, apart from its shards.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    Running,
    /// Waiting before connecting, after an earlier run's fatal error.
    Waiting(String),
    Draining,
    Stopped,
    Fatal(String),
}

/// The connection stage of one shard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Connecting,
    Loading,
    Ready,
    Resuming,
    /// Offline after the reconnect budget ran out, until the given time.
    BackingOff(Mono),
    Disconnected,
}

/// What the monitor knows about one shard.
#[derive(Debug)]
struct Slot {
    stage: Stage,
    /// Guilds `READY` listed that have not arrived yet.
    pending: HashSet<GuildId>,
    /// When the session started or the last pending guild arrived.
    last_guild: Mono,
    /// Whether the shard was ready at least once in this run.
    ever_ready: bool,
    /// When the shard stopped being ready; `None` while it is ready or
    /// before it first was.
    down_since: Option<Mono>,
    /// Whether the connection is up as far as the handlers were told: a
    /// session started or resumed, and its loss was not announced yet.
    up: bool,
    /// Whether the handlers were given an event of a session that started
    /// in this run: `AllShardsReady` comes after it.
    announced: bool,
}

impl Slot {
    fn new(now: Mono) -> Self {
        Self {
            stage: Stage::Connecting,
            pending: HashSet::new(),
            last_guild: now,
            ever_ready: false,
            down_since: None,
            up: false,
            announced: false,
        }
    }

    /// Finishes loading when every guild arrived or the wait ran out.
    fn settle(&mut self, now: Mono) {
        if let Stage::BackingOff(until) = self.stage
            && now >= until
        {
            // The pause is over: the shard is connecting again.
            self.stage = Stage::Resuming;
        }
        if self.stage == Stage::Loading
            && (self.pending.is_empty()
                || now.saturating_duration_since(self.last_guild) >= GUILD_WAIT)
        {
            self.stage = Stage::Ready;
            self.pending.clear();
        }
        if self.stage == Stage::Ready {
            self.ever_ready = true;
            self.down_since = None;
        }
    }

    /// Records that the shard stopped being ready.
    fn leave(&mut self, stage: Stage, now: Mono) {
        if self.stage == Stage::Ready {
            self.down_since = Some(now);
        }
        self.stage = stage;
    }

    fn readiness(&self) -> ShardReadiness {
        match self.stage {
            Stage::Connecting => ShardReadiness::Connecting,
            Stage::Loading => ShardReadiness::Loading {
                pending_guilds: self.pending.len(),
            },
            Stage::Ready => ShardReadiness::Ready,
            Stage::Resuming => ShardReadiness::Resuming,
            Stage::BackingOff(_) => ShardReadiness::BackingOff,
            Stage::Disconnected => ShardReadiness::Disconnected,
        }
    }

    /// Whether the shard passes readiness, with the grace period.
    fn serving(&self, now: Mono) -> bool {
        self.stage == Stage::Ready
            || (self.ever_ready
                && self
                    .down_since
                    .is_some_and(|since| now.saturating_duration_since(since) < READINESS_GRACE))
    }
}

#[derive(Debug)]
struct Monitor {
    phase: Phase,
    /// The number of the shard in `shards[0]`.
    first: u32,
    shards: Vec<Slot>,
    /// Whether to wait for the guilds `READY` lists (the `GUILDS` intent).
    wait_for_guilds: bool,
    /// Whether every shard was ready at least once (left `Starting`).
    started: bool,
}

impl Monitor {
    /// What is known about shard `shard`, if this process runs it.
    fn slot(&mut self, shard: u32) -> Option<&mut Slot> {
        let index = usize::try_from(shard.checked_sub(self.first)?).ok()?;
        self.shards.get_mut(index)
    }

    fn settle(&mut self, now: Mono) {
        for slot in &mut self.shards {
            slot.settle(now);
        }
        if !self.shards.is_empty() && self.shards.iter().all(|slot| slot.ever_ready) {
            self.started = true;
        }
    }
}

/// Tracks the health of one client; the shared state behind
/// [`Client::health`](crate::client::Client::health).
pub(crate) struct HealthMonitor {
    clock: Arc<dyn Clock>,
    monitor: Mutex<Monitor>,
    /// The health server's bound address, while it runs.
    address: Mutex<Option<SocketAddr>>,
    /// The share of presence updates in the dispatched events.
    presences: PresenceTraffic,
    /// Whether the client runs a dry run.
    read_only: std::sync::atomic::AtomicBool,
    /// The REST client, whose circuit breakers decide
    /// [`DegradedReasons::GATEWAY_ONLY`]. Weak, so the health server never
    /// keeps a stopped client's REST client alive.
    rest: Mutex<Option<WeakHttp>>,
    /// Told when a shard changed while the client still starts, for
    /// [`all_ready`](HealthMonitor::all_ready).
    starting: tokio::sync::Notify,
}

impl fmt::Debug for HealthMonitor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HealthMonitor")
            .field("monitor", &*self.lock())
            .finish_non_exhaustive()
    }
}

impl HealthMonitor {
    /// A monitor of a client that has not run yet: `Stopped`, no shards.
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            monitor: Mutex::new(Monitor {
                phase: Phase::Stopped,
                first: 0,
                shards: Vec::new(),
                wait_for_guilds: true,
                started: false,
            }),
            address: Mutex::new(None),
            presences: PresenceTraffic::default(),
            read_only: std::sync::atomic::AtomicBool::new(false),
            rest: Mutex::new(None),
            starting: tokio::sync::Notify::new(),
        }
    }

    /// Records the REST client whose circuit breakers are reported as
    /// [`DegradedReasons::GATEWAY_ONLY`].
    pub(crate) fn set_rest(&self, http: WeakHttp) {
        *self.rest.lock().unwrap_or_else(PoisonError::into_inner) = Some(http);
    }

    /// Whether the REST client's bot requests cannot go out now.
    fn rest_unavailable(&self) -> bool {
        let rest = self.rest.lock().unwrap_or_else(PoisonError::into_inner);
        rest.as_ref()
            .and_then(WeakHttp::upgrade)
            .is_some_and(|http| http.rest_unavailable())
    }

    /// Records whether the client runs a dry run (reported as
    /// [`DegradedReasons::READ_ONLY`]).
    pub(crate) fn set_read_only(&self, read_only: bool) {
        self.read_only
            .store(read_only, std::sync::atomic::Ordering::Relaxed);
    }

    fn lock(&self) -> MutexGuard<'_, Monitor> {
        // The lock guards plain data and runs no user code.
        self.monitor.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `change` on shard `shard`, then settles every shard.
    fn shard(&self, shard: u32, change: impl FnOnce(&mut Slot, bool, Mono)) {
        let now = self.clock.mono();
        let mut monitor = self.lock();
        let wait_for_guilds = monitor.wait_for_guilds;
        if let Some(slot) = monitor.slot(shard) {
            slot.settle(now);
            change(slot, wait_for_guilds, now);
        }
        monitor.settle(now);
    }

    /// A new run began: `Starting`, shard count not known yet.
    pub(crate) fn begin(&self) {
        let mut monitor = self.lock();
        monitor.phase = Phase::Running;
        monitor.shards.clear();
        monitor.started = false;
    }

    /// The run uses the shards `shards`; `wait_for_guilds` is whether the
    /// `GUILDS` intent is on, so `READY`'s guilds will arrive.
    pub(crate) fn set_shards(&self, shards: std::ops::Range<u32>, wait_for_guilds: bool) {
        let now = self.clock.mono();
        let mut monitor = self.lock();
        monitor.first = shards.start;
        monitor.shards = shards.map(|_| Slot::new(now)).collect();
        monitor.wait_for_guilds = wait_for_guilds;
    }

    /// A new generation of shards replaced the old one: its shards are
    /// `shards`. Those that are `connected` start ready; their guilds keep
    /// arriving as `GUILD_CREATE`s the old shards had delivered before. One
    /// that lost its connection just before the cut-over, or did not have
    /// one yet, is offline from now on; the handlers still believe that it
    /// is up, so the next attempt that fails tells them.
    pub(crate) fn reshard(&self, shards: std::ops::Range<u32>, connected: impl Fn(u32) -> bool) {
        let now = self.clock.mono();
        let mut monitor = self.lock();
        monitor.first = shards.start;
        monitor.shards = shards
            .map(|shard| {
                let mut slot = Slot::new(now);
                if connected(shard) {
                    slot.stage = Stage::Ready;
                } else {
                    slot.stage = Stage::Resuming;
                    slot.down_since = Some(now);
                }
                slot.ever_ready = true;
                slot.up = true;
                slot.announced = true;
                slot
            })
            .collect();
        monitor.settle(now);
        drop(monitor);
        self.starting.notify_waiters();
    }

    /// Completes once every shard was ready at least once in this run and
    /// its events were handed on; returns the number of shards. The wait
    /// for guilds that never arrive ends on time, without an event.
    ///
    /// Only for a client that runs shards; a worker's never completes.
    pub(crate) async fn all_ready(&self) -> u32 {
        loop {
            let changed = self.starting.notified();
            tokio::pin!(changed);
            // Registered before the look at the shards, so no change
            // between the two is missed.
            changed.as_mut().enable();
            let guild_wait_ends = {
                let now = self.clock.mono();
                let mut monitor = self.lock();
                monitor.settle(now);
                if monitor.started
                    && !monitor.shards.is_empty()
                    && monitor.shards.iter().all(|slot| slot.announced)
                {
                    return u32::try_from(monitor.shards.len()).unwrap_or(u32::MAX);
                }
                monitor
                    .shards
                    .iter()
                    .filter(|slot| slot.stage == Stage::Loading)
                    .map(|slot| slot.last_guild.saturating_add(GUILD_WAIT))
                    .min()
            };
            match guild_wait_ends {
                Some(deadline) => tokio::select! {
                    () = changed => {}
                    () = self.clock.sleep_until(deadline) => {}
                },
                None => changed.await,
            }
        }
    }

    /// Completes once the client serves: at once for a worker and for a
    /// client that is not running, otherwise with
    /// [`all_ready`](Self::all_ready).
    pub(crate) async fn serving(&self) {
        loop {
            let changed = self.starting.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let monitor = self.lock();
                let worker = monitor.started && monitor.shards.is_empty();
                if worker || monitor.phase == Phase::Stopped {
                    return;
                }
            }
            tokio::select! {
                _ = self.all_ready() => return,
                () = changed => {}
            }
        }
    }

    /// Whether the handlers of `shard` believe its connection is up.
    pub(crate) fn is_up(&self, shard: u32) -> bool {
        self.lock().slot(shard).is_some_and(|slot| slot.up)
    }

    /// Records that the handlers were told that `shard` lost its
    /// connection; returns whether they believed it was up.
    pub(crate) fn told_down(&self, shard: u32) -> bool {
        self.lock()
            .slot(shard)
            .is_some_and(|slot| std::mem::take(&mut slot.up))
    }

    /// `envelope`'s shard handed an event on to the handlers.
    fn handed_on(&self, shard: u32) {
        let mut monitor = self.lock();
        if let Some(slot) = monitor.slot(shard)
            && !slot.announced
            && slot.up
        {
            slot.announced = true;
        }
        drop(monitor);
        self.starting.notify_waiters();
    }

    /// The client is a worker: it runs no shards and serves as soon as it
    /// runs.
    pub(crate) fn worker(&self) {
        let mut monitor = self.lock();
        monitor.shards.clear();
        monitor.started = true;
        drop(monitor);
        self.starting.notify_waiters();
    }

    /// `READY` arrived on `shard`, listing `guilds`.
    pub(crate) fn ready(&self, shard: u32, guilds: impl IntoIterator<Item = GuildId>) {
        self.shard(shard, |slot, wait_for_guilds, now| {
            slot.leave(Stage::Loading, now);
            slot.up = true;
            slot.pending = if wait_for_guilds {
                guilds.into_iter().collect()
            } else {
                HashSet::new()
            };
            slot.last_guild = now;
        });
    }

    /// `RESUMED` arrived on `shard`: the session continues where it was.
    pub(crate) fn resumed(&self, shard: u32) {
        self.shard(shard, |slot, _, now| {
            slot.stage = Stage::Loading;
            slot.up = true;
            slot.last_guild = now;
        });
    }

    /// A guild `READY` may have listed arrived (or was removed) on `shard`.
    pub(crate) fn guild_arrived(&self, shard: u32, guild: GuildId) {
        self.shard(shard, |slot, _, now| {
            if slot.pending.remove(&guild) {
                slot.last_guild = now;
            }
        });
    }

    /// The connection of `shard` ended.
    pub(crate) fn disconnected(&self, shard: u32, will_reconnect: bool) {
        self.shard(shard, |slot, _, now| {
            let stage = if will_reconnect {
                Stage::Resuming
            } else {
                Stage::Disconnected
            };
            slot.leave(stage, now);
        });
    }

    /// The reconnect budget of `shard` ran out: it stays offline for
    /// `retry_after`.
    pub(crate) fn budget_exhausted(&self, shard: u32, retry_after: Duration) {
        self.shard(shard, |slot, _, now| {
            slot.leave(Stage::BackingOff(now.saturating_add(retry_after)), now);
        });
    }

    /// The client waits before connecting because an earlier run ended
    /// with the fatal error `reason`: shown as `Fatal`, but live. Ends with
    /// [`begin`](Self::begin).
    pub(crate) fn waiting(&self, reason: String) {
        self.lock().phase = Phase::Waiting(reason);
    }

    /// The client cannot continue: `Fatal`, for good.
    pub(crate) fn fatal(&self, reason: String) {
        self.lock().phase = Phase::Fatal(reason);
    }

    /// Shutdown began.
    pub(crate) fn draining(&self) {
        let mut monitor = self.lock();
        if monitor.phase == Phase::Running {
            monitor.phase = Phase::Draining;
        }
    }

    /// The run ended with `result`. An error before shutdown began (the
    /// application could not be read, commands could not be synced) is
    /// fatal; otherwise the client is `Stopped`.
    pub(crate) fn finish<T, E: fmt::Display>(&self, result: &Result<T, E>) {
        let mut monitor = self.lock();
        match (&monitor.phase, result) {
            (Phase::Fatal(_), _) => {}
            (Phase::Running, Err(error)) => monitor.phase = Phase::Fatal(error.to_string()),
            _ => monitor.phase = Phase::Stopped,
        }
    }

    /// Updates the state from an event on its way to the handlers.
    pub(crate) fn observe(&self, envelope: &Envelope) {
        let shard = envelope.shard;
        if let Payload::Event(event) = &envelope.payload
            && let Some(percent) = self
                .presences
                .count(matches!(event, DispatchEvent::PresenceUpdate(_)))
        {
            tracing::warn!(
                percent,
                "presence updates are {percent}% of the gateway events this bot receives; if it \
                 does not read presences, remove `Intents::GUILD_PRESENCES` (and presence caching) \
                 to save bandwidth and CPU"
            );
        }
        match &envelope.payload {
            Payload::Event(DispatchEvent::Ready(ready)) => {
                self.ready(shard, ready.guilds.iter().map(|guild| guild.id));
            }
            Payload::Event(DispatchEvent::Resumed) => self.resumed(shard),
            Payload::Event(DispatchEvent::GuildCreate(guild)) => {
                self.guild_arrived(shard, guild.id());
            }
            Payload::Event(DispatchEvent::GuildDelete(guild)) => {
                self.guild_arrived(shard, guild.id);
            }
            // A guild whose GUILD_CREATE was lost and that was restored
            // over REST arrived all the same.
            Payload::Lifecycle(Lifecycle::GuildRefilled { guild_id, .. }) => {
                self.guild_arrived(shard, *guild_id);
            }
            // The session started even if its READY could not be read; the
            // guild wait then has nothing to wait for.
            Payload::ParseError(error) if error.kind == EventKind::Ready => {
                self.ready(shard, []);
            }
            Payload::Lifecycle(Lifecycle::Disconnected { will_reconnect, .. }) => {
                self.disconnected(shard, *will_reconnect);
            }
            Payload::Lifecycle(Lifecycle::ReconnectBudgetExhausted { retry_after, .. }) => {
                self.budget_exhausted(shard, *retry_after);
            }
            _ => {}
        }
    }

    /// The current health.
    pub(crate) fn snapshot(&self) -> Health {
        let now = self.clock.mono();
        // Asked before the monitor is locked: the REST client takes its
        // own lock.
        let rest_unavailable = self.rest_unavailable();
        let mut monitor = self.lock();
        monitor.settle(now);
        let state = match &monitor.phase {
            Phase::Fatal(reason) | Phase::Waiting(reason) => HealthState::Fatal(reason.clone()),
            Phase::Stopped => HealthState::Stopped,
            Phase::Draining => HealthState::Draining,
            Phase::Running if !monitor.started => HealthState::Starting,
            Phase::Running => {
                let mut reasons = DegradedReasons::empty();
                if monitor.shards.iter().any(|slot| slot.stage != Stage::Ready) {
                    reasons |= DegradedReasons::SHARDS_NOT_READY;
                }
                if monitor
                    .shards
                    .iter()
                    .any(|slot| matches!(slot.stage, Stage::BackingOff(_)))
                {
                    reasons |= DegradedReasons::RECONNECT_BUDGET_EXHAUSTED;
                }
                if self.read_only.load(std::sync::atomic::Ordering::Relaxed) {
                    reasons |= DegradedReasons::READ_ONLY;
                }
                if rest_unavailable {
                    reasons |= DegradedReasons::GATEWAY_ONLY;
                }
                if reasons.is_empty() {
                    HealthState::Ready
                } else {
                    HealthState::Degraded(reasons)
                }
            }
        };
        let live = matches!(monitor.phase, Phase::Waiting(_))
            || !matches!(state, HealthState::Fatal(_) | HealthState::Stopped);
        let ready = matches!(state, HealthState::Ready | HealthState::Degraded(_))
            && monitor.shards.iter().all(|slot| slot.serving(now));
        Health {
            state,
            first_shard: monitor.first,
            shards: monitor.shards.iter().map(Slot::readiness).collect(),
            live,
            ready,
        }
    }

    /// Records the health server's bound address (`None` once it stopped).
    pub(crate) fn set_address(&self, address: Option<SocketAddr>) {
        *self.address.lock().unwrap_or_else(PoisonError::into_inner) = address;
    }

    /// The health server's bound address, while it runs.
    pub(crate) fn address(&self) -> Option<SocketAddr> {
        *self.address.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Counts presence updates among the dispatched events, to warn once when
/// they are most of the traffic: the `GUILD_PRESENCES` intent is often on
/// by habit, and its updates then dwarf everything the bot uses.
///
/// It lives here rather than in the cache because it is about intents (a
/// client setting), it needs a logger the cache does not have, and it must
/// count presences the cache does not keep. Counting is two relaxed
/// atomic additions per event and stops after the warning.
#[derive(Debug, Default)]
pub(crate) struct PresenceTraffic {
    /// Events counted, over all windows.
    events: AtomicU64,
    /// Presence updates in the current window.
    presences: AtomicU64,
    /// Whether the warning was given.
    warned: AtomicBool,
}

impl PresenceTraffic {
    /// The events in one window: the share is checked when one closes, so
    /// a burst at start-up alone cannot trigger it.
    const WINDOW: u64 = 10_000;
    /// The share of presence updates, in percent, above which the warning
    /// is given.
    const THRESHOLD_PERCENT: u64 = 70;

    /// Counts one event (`presence` if it is a presence update). Returns
    /// the share of presence updates in percent when a window just closed
    /// above the threshold and the warning was not given yet.
    pub(crate) fn count(&self, presence: bool) -> Option<u64> {
        if self.warned.load(Ordering::Relaxed) {
            return None;
        }
        if presence {
            self.presences.fetch_add(1, Ordering::Relaxed);
        }
        let events = self.events.fetch_add(1, Ordering::Relaxed) + 1;
        if !events.is_multiple_of(Self::WINDOW) {
            return None;
        }
        // Racing shards may move a few events between windows; the share
        // stays close enough for an advice.
        let percent = self.presences.swap(0, Ordering::Relaxed) * 100 / Self::WINDOW;
        (percent > Self::THRESHOLD_PERCENT && !self.warned.swap(true, Ordering::Relaxed))
            .then_some(percent)
    }
}

/// A [`Dispatch`] that updates a [`HealthMonitor`] from each event before
/// handing it on.
///
/// It also keeps the news about a shard's connection true for what comes
/// after it: a loss is handed on once per connection that was up, not for
/// each attempt that fails to bring it back, and never for a shard of a
/// generation that does not serve. A shard that stops for good is always
/// handed on, since the voice backend must know.
pub(crate) struct Observed {
    pub(crate) monitor: Arc<HealthMonitor>,
    pub(crate) inner: Arc<dyn Dispatch>,
    /// The generation of shards the events come from and the one the
    /// monitor follows; `None` for events of an external source. While a
    /// new generation prepares, and after an old one was replaced, its
    /// events are not observed.
    pub(crate) generation: Option<(u64, Arc<std::sync::atomic::AtomicU64>)>,
}

impl Dispatch for Observed {
    fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
        // An event offered again after an overflow is observed again; every
        // update is idempotent, and nothing comes between the two offers.
        let followed = self
            .generation
            .as_ref()
            .is_none_or(|(generation, current)| {
                current.load(std::sync::atomic::Ordering::Acquire) == *generation
            });
        let shard = envelope.shard;
        let mut lost = false;
        match &envelope.payload {
            Payload::Lifecycle(Lifecycle::Disconnected {
                will_reconnect: true,
                ..
            }) => {
                let news = followed && self.monitor.is_up(shard);
                if !news {
                    if followed {
                        self.monitor.observe(&envelope);
                    }
                    return Ok(());
                }
                lost = true;
            }
            Payload::Lifecycle(Lifecycle::Disconnected { .. }) => lost = followed,
            Payload::Lifecycle(Lifecycle::SessionInvalidated) if !followed => return Ok(()),
            _ => {}
        }
        if followed {
            self.monitor.observe(&envelope);
        }
        // Whether the event can complete the start of the client.
        let starts = followed
            && matches!(
                &envelope.payload,
                Payload::Event(
                    DispatchEvent::Ready(_)
                        | DispatchEvent::Resumed
                        | DispatchEvent::GuildCreate(_)
                        | DispatchEvent::GuildDelete(_)
                ) | Payload::ParseError(_)
                    | Payload::Lifecycle(_)
            );
        self.inner.try_dispatch(envelope)?;
        if lost {
            self.monitor.told_down(shard);
        }
        if starts {
            self.monitor.handed_on(shard);
        }
        Ok(())
    }

    fn abandon_heaviest_key(&self) -> usize {
        self.inner.abandon_heaviest_key()
    }
}

#[cfg(test)]
mod tests;
