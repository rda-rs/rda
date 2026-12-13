//! The health of a running [`Client`](crate::client::Client): whether it is
//! alive, whether it is ready to serve, and why not.
//!
//! `Client::health` returns a [`Health`]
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
//!   shard is reconnecting. It returns to `Ready` by itself.
//! - [`Draining`](HealthState::Draining): shutdown began; running handlers
//!   get time to finish.
//! - [`Stopped`](HealthState::Stopped): the client stopped normally.
//! - [`Fatal`](HealthState::Fatal): the client stopped because of a problem
//!   only its owner can fix, such as a revoked token or a disallowed
//!   intent. It stays in this state.
//!
//! Two yes/no questions are answered from the state, as orchestrators such
//! as Kubernetes ask them:
//!
//! - **Liveness** ([`Health::liveness`]): should the process keep running?
//!   It fails only once the client is `Fatal` or `Stopped`. A Discord
//!   outage does not fail it: restarting would not help, and every restart
//!   spends a session start.
//! - **Readiness** ([`Health::readiness`]): is the bot serving? It needs
//!   the state `Ready` or `Degraded`, and every shard ready. A shard that
//!   was ready and is reconnecting still counts as ready for 5 minutes
//!   ([`READINESS_GRACE`]), so a short reconnect does not flap the probe.
//!
//! A shard counts as ready once it received `READY` (or `RESUMED`) and a
//! `GUILD_CREATE` (or `GUILD_DELETE`) for every guild `READY` listed. A
//! guild Discord never sends (during an outage) holds the shard back for
//! at most 15 seconds after the last guild arrived ([`GUILD_WAIT`]).
//! Without the `GUILDS` intent no guilds are sent, so the shard is ready
//! with `READY`.

use std::fmt;
use std::time::Duration;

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
    /// The bot only reads; it sends nothing. Reserved: not reported by this
    /// version yet.
    pub const READ_ONLY: Self = Self(1 << 4);
    /// REST calls are unavailable; only gateway events are processed.
    /// Reserved: not reported by this version yet.
    pub const GATEWAY_ONLY: Self = Self(1 << 5);
    /// The process is short of memory and sheds work. Reserved: not
    /// reported by this version yet.
    pub const MEMORY_PRESSURE: Self = Self(1 << 6);
    /// A proxy the bot uses cannot be reached. Reserved: not reported by
    /// this version yet.
    pub const PROXY_UNAVAILABLE: Self = Self(1 << 7);

    /// Every reason with its name, in bit order.
    const NAMES: [(Self, &'static str); 8] = [
        (Self::SHARDS_NOT_READY, "shards_not_ready"),
        (Self::TLS, "tls"),
        (Self::SNAPSHOT_STALE, "snapshot_stale"),
        (Self::SCHEMA_DRIFT, "schema_drift"),
        (Self::READ_ONLY, "read_only"),
        (Self::GATEWAY_ONLY, "gateway_only"),
        (Self::MEMORY_PRESSURE, "memory_pressure"),
        (Self::PROXY_UNAVAILABLE, "proxy_unavailable"),
    ];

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
    /// The shard stopped and will not reconnect.
    Disconnected,
}

impl ShardReadiness {
    /// The snake_case name: `connecting`, `loading`, `ready`, `resuming`
    /// or `disconnected`. These are also the values of the `state` label
    /// of the [`GATEWAY_SHARD_STATUS`](crate::metrics::GATEWAY_SHARD_STATUS)
    /// metric.
    pub fn name(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Loading { .. } => "loading",
            Self::Ready => "ready",
            Self::Resuming => "resuming",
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
/// `Client::health`. See the
/// [module docs](self) for what each part means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Health {
    state: HealthState,
    shards: Vec<ShardReadiness>,
    live: bool,
    ready: bool,
}

impl Health {
    /// Where the client is in its life.
    pub fn state(&self) -> &HealthState {
        &self.state
    }

    /// The readiness of each shard, indexed by shard number. Empty until
    /// the client learned how many shards to run.
    pub fn shards(&self) -> &[ShardReadiness] {
        &self.shards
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

#[cfg(test)]
mod tests;
