//! Redis backends for RDA: the store traits of `rda-store` on a Redis (or
//! Valkey) server, so several processes of a bot share key-value state,
//! leases and job queues.
//!
//! [`RedisStore`] implements [`Kv`](rda_store::Kv),
//! [`LeaseStore`](rda_store::LeaseStore) and
//! [`QueueStore`](rda_store::queue::QueueStore): give it to the bot as its
//! store, and every process that connects to the same server (with the
//! same [prefix](RedisStoreBuilder::prefix)) shares guild settings,
//! singleton leases, durable jobs and cluster task occurrences.
//! [`RedisIdentifyQueue`] paces IDENTIFY for shards spread over several
//! processes, and `RedisSharedCounters` (feature `ratelimit`) adds up the
//! invalid requests of processes that send from one IP address.
//! `RedisRateLimits` (feature `ratelimit`) keeps a bot's per-route buckets
//! and global limit for several processes sending with its token, such as
//! a cluster of REST proxies. `RedisCacheProjection` (feature
//! `projection`) keeps a read-only copy of guilds, channels, threads,
//! roles, emojis, stickers and members for processes that do not receive the gateway events, and
//! serves it to their resolver chain as an `ExternalStore`.
//! [`broker`] (feature `unstable-broker`) carries gateway events from gateway
//! processes to workers over Redis Streams; it builds on the unstable event
//! source API of `rda-gateway` and may change in a minor release.
//!
//! ```no_run
//! # async fn demo() -> Result<(), rda_store::StoreError> {
//! use rda_redis::RedisStore;
//!
//! let store = RedisStore::connect("redis://127.0.0.1:6379").await?;
//! # let _ = store;
//! # Ok(()) }
//! ```
//!
//! # How it works
//!
//! - Every operation that reads and writes runs as one Lua script on the
//!   server, so it is atomic: compare-and-set, lease takeover, claiming
//!   jobs. No lock is held between calls and no Redlock is used.
//! - Time is the server's (`TIME`), so processes with skewed clocks agree
//!   on expiry, run times and lease ownership. Expiry is checked by the
//!   scripts against that time; Redis' own key expiry only frees memory a
//!   minute later.
//! - Keys start with the prefix (`rda:` by default). The keys of one
//!   queue, of one lease, and all key-value entries share a hash tag each,
//!   so the scripts work on Redis Cluster.
//! - Leases are server-side records with a fence counter that never goes
//!   back, also across releases and expiry.
//! - Adding a job `PUBLISH`es the queue's name on the channel
//!   `<prefix>queues`, and each store that has workers subscribes to it on
//!   a connection of its own
//!   ([`listen`](rda_store::queue::QueueStore::listen)), so workers in
//!   every process run new jobs at once. While that connection is down,
//!   it reconnects with backoff and the workers poll.
//!
//! # Format version
//!
//! The hash `<prefix>format` records the format version of the keys and
//! records under the prefix, and the rda-redis release that wrote it.
//! [`connect`](RedisStoreBuilder::connect) checks it before anything
//! else: on a new prefix, or one written before the record existed, it
//! writes the current version (version 1); data in a newer format, from a
//! later release, makes it fail with a `Corrupt` error that names that
//! release, instead of misreading the data. Upgrade the bot to that
//! release or later, or use another prefix. Data in an older format is
//! brought up to date at connect once a later release changes the format.
//!
//! # Requirements and limits
//!
//! The scripts need Redis 6.2 or later, or Valkey.
//!
//! A lease is as safe as the server: after a failover to a replica that
//! missed the last writes, two processes may briefly both believe they
//! hold a lease. The fence protects the writes RDA makes; make your own
//! effects safe to repeat.
//!
//! `rediss://` URLs need the feature `tls-aws-lc` or `tls-ring` (which
//! include `tls`): rustls with that backend, checking the server's
//! certificate against the operating system's root certificates. Without
//! them such a URL fails to connect with an error that says so. redis
//! takes rustls's process-wide crypto provider, which rustls picks by
//! itself only when one backend is compiled in; with both, install one at
//! the start of `main` or the connection fails with an error that says so.
//!
//! The account needs the commands the scripts use (`EVALSHA`, `EVAL`,
//! `TIME`, `TYPE`, `PUBLISH`, `SUBSCRIBE` and the hash, sorted set, list and
//! string commands on the prefix), so an ACL user can be limited to them,
//! to the keys `~rda:*` and to the channel `&rda:queues`.
#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(feature = "unstable-broker")]
pub mod broker;
#[cfg(feature = "ratelimit")]
mod buckets;
mod format;
mod identify;
mod kv;
mod lease;
mod listen;
#[cfg(feature = "projection")]
mod projection;
mod queue;
#[cfg(feature = "ratelimit")]
mod ratelimit;

#[cfg(feature = "ratelimit")]
pub use buckets::{RedisRateLimits, SharedGrant};
pub use identify::RedisIdentifyQueue;
#[cfg(feature = "projection")]
pub use projection::{DEFAULT_PROJECTION_TTL, RedisCacheProjection};
#[cfg(feature = "ratelimit")]
pub use ratelimit::RedisSharedCounters;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Wall};
use rda_store::StoreError;
use redis::Value;
use redis::aio::{ConnectionManager, ConnectionManagerConfig};

#[cfg(not(feature = "unstable-broker"))]
use rda_rt as _;

/// Checks that redis' TLS will find a crypto provider. redis builds its
/// rustls configuration from rustls's process-wide provider, which rustls
/// picks by itself only when exactly one is compiled in; with both
/// backends and none installed it would panic at the first connection.
#[cfg(feature = "tls")]
fn tls_provider_ready() -> Result<(), StoreError> {
    use rda_rt::tls::TlsBackend;

    if rustls::crypto::CryptoProvider::get_default().is_some() {
        return Ok(());
    }
    match TlsBackend::selected() {
        None => Err(StoreError::unavailable(
            "redis: `rediss://` needs a TLS backend: enable the feature `tls-aws-lc` or \
             `tls-ring` of rda-redis",
        )),
        Some(_) if TlsBackend::ambiguous() => Err(StoreError::unavailable(
            "redis: `rediss://` uses rustls's process-wide crypto provider, which rustls \
             cannot choose with both `tls-aws-lc` and `tls-ring` enabled: install one at the \
             start of `main` (`rustls::crypto::aws_lc_rs::default_provider().install_default()`) \
             or enable only one of the features",
        )),
        Some(_) => Ok(()),
    }
}

/// How long after their logical expiry Redis drops expired records.
const SLACK: Duration = Duration::from_secs(60);

/// A connection to a Redis server that serves as the bot's store; see the
/// [crate docs](crate). Cheap to clone: clones share the connection.
#[derive(Clone)]
pub struct RedisStore {
    inner: Arc<Inner>,
}

struct Inner {
    /// Opens further connections: the pub/sub connection of the wake-up
    /// signals, and the broker's connections for blocking commands that
    /// must not hold up the shared one.
    client: redis::Client,
    connection: ConnectionManager,
    prefix: Box<str>,
    clock: Option<Arc<dyn Clock>>,
    /// The wake-up signals of the queues and the task that subscribes.
    signals: listen::Signals,
}

impl RedisStore {
    /// Connects to the server at `url` (`redis://host:port/db`, with
    /// `user:password@` when the server needs it, or `rediss://` for TLS
    /// with the feature `tls`) with the default settings.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when the URL is invalid or the server
    /// cannot be reached; (`Corrupt`) when the data under the prefix was
    /// written in a newer format (see
    /// [`RedisStoreBuilder::connect`]).
    pub async fn connect(url: &str) -> Result<Self, StoreError> {
        Self::builder(url).connect().await
    }

    /// A builder for a connection to `url`, to change the key prefix.
    pub fn builder(url: &str) -> RedisStoreBuilder {
        RedisStoreBuilder {
            url: url.into(),
            prefix: "rda:".into(),
            clock: None,
        }
    }

    /// The key prefix.
    pub fn prefix(&self) -> &str {
        &self.inner.prefix
    }

    /// The pub/sub channel of the queues' wake-up signals.
    fn signal_channel(&self) -> String {
        format!("{}queues", self.inner.prefix)
    }

    /// A wake-up listener for `queue`; see [`listen`](crate::listen).
    fn queue_listener(&self, queue: &str) -> Option<rda_store::queue::QueueListener> {
        let clock = self.inner.clock.clone().unwrap_or_else(|| {
            let clock: Arc<dyn Clock> = Arc::new(rda_rt::tokio::RealClock::new());
            clock
        });
        self.inner
            .signals
            .listen(queue, &self.inner.client, self.signal_channel(), clock)
    }

    fn connection(&self) -> ConnectionManager {
        self.inner.connection.clone()
    }

    /// A connection of its own (not shared with the store's other calls),
    /// for blocking reads, whose replies may take up to
    /// `response_timeout`. It reconnects by itself like the shared one.
    #[cfg(feature = "unstable-broker")]
    async fn dedicated(&self, response_timeout: Duration) -> Result<ConnectionManager, StoreError> {
        let config = ConnectionManagerConfig::new()
            .set_connection_timeout(Some(Duration::from_secs(5)))
            .set_response_timeout(Some(response_timeout))
            .set_number_of_retries(3)
            .set_max_delay(Duration::from_secs(2));
        self.inner
            .client
            .get_connection_manager_with_config(config)
            .await
            .map_err(unavailable)
    }

    /// The `now` argument of a script: empty to use the server's time, or
    /// the clock's time in milliseconds.
    fn now_arg(&self) -> String {
        self.inner
            .clock
            .as_ref()
            .map(|clock| clock.wall().as_unix_millis().to_string())
            .unwrap_or_default()
    }

    /// The store's current time.
    async fn now(&self) -> Result<Wall, StoreError> {
        if let Some(clock) = &self.inner.clock {
            return Ok(clock.wall());
        }
        let (seconds, micros): (i64, i64) = redis::cmd("TIME")
            .query_async(&mut self.connection())
            .await
            .map_err(unavailable)?;
        Ok(Wall::from_unix_millis(seconds * 1000 + micros / 1000))
    }
}

impl fmt::Debug for RedisStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisStore")
            .field("prefix", &self.inner.prefix)
            .field("server_time", &self.inner.clock.is_none())
            .finish_non_exhaustive()
    }
}

/// Settings of a [`RedisStore`], from [`RedisStore::builder`].
#[must_use = "a builder does nothing until `connect` is awaited"]
pub struct RedisStoreBuilder {
    url: String,
    prefix: Box<str>,
    clock: Option<Arc<dyn Clock>>,
}

impl RedisStoreBuilder {
    /// The prefix of every key the store writes (default `rda:`). Bots or
    /// environments that share a server use different prefixes; the
    /// processes of one bot use the same.
    ///
    /// # Panics
    ///
    /// Panics when `prefix` contains `{` or `}`: the store puts hash tags
    /// after the prefix, and a brace in it would change which part of a key
    /// Redis Cluster hashes.
    pub fn prefix(mut self, prefix: &str) -> Self {
        assert!(
            !prefix.contains(['{', '}']),
            "a Redis key prefix must not contain `{{` or `}}`; got `{prefix}`"
        );
        self.prefix = prefix.into();
        self
    }

    /// Takes the store's time from `clock` instead of the server's `TIME`.
    ///
    /// For tests, which move a test clock to make entries expire and jobs
    /// come due. Never use it in processes that share the store: their
    /// clocks disagree, and expiry and lease ownership would too.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Connects and checks the format of the data under the prefix (see
    /// [Format version](crate#format-version)). The connection reconnects
    /// by itself after a failure; calls made while the server is
    /// unreachable fail with `Unavailable`. A connection attempt gives up
    /// after 5 seconds (and is tried up to 4 times), a call after 2 seconds
    /// without a reply.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when the URL is invalid or the server
    /// cannot be reached; (`Corrupt`) when the data under the prefix was
    /// written in a newer format by a later release of rda-redis (the
    /// message names it), or its format record is damaged.
    pub async fn connect(self) -> Result<RedisStore, StoreError> {
        #[cfg(feature = "tls")]
        if self
            .url
            .get(..9)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("rediss://"))
        {
            tls_provider_ready()?;
        }
        let client = redis::Client::open(self.url.as_str()).map_err(unavailable)?;
        let config = ConnectionManagerConfig::new()
            .set_connection_timeout(Some(Duration::from_secs(5)))
            .set_response_timeout(Some(Duration::from_secs(2)))
            .set_number_of_retries(3)
            .set_max_delay(Duration::from_secs(2));
        let connection = client
            .get_connection_manager_with_config(config)
            .await
            .map_err(unavailable)?;
        let store = RedisStore {
            inner: Arc::new(Inner {
                client,
                connection,
                prefix: self.prefix,
                clock: self.clock,
                signals: listen::Signals::new(),
            }),
        };
        store.check_format().await?;
        Ok(store)
    }
}

impl fmt::Debug for RedisStoreBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The URL may hold a password.
        f.debug_struct("RedisStoreBuilder")
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

/// A Redis error as a store error.
fn unavailable(error: redis::RedisError) -> StoreError {
    StoreError::unavailable(format!("redis: {error}")).with_source(error)
}

/// A reply that does not have the expected form.
fn corrupt(what: &str) -> StoreError {
    StoreError::corrupt(format!("redis: unexpected reply to {what}"))
}

/// The milliseconds of a duration, for script arguments.
fn millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
}

/// Reads script replies.
mod reply {
    use super::{StoreError, Value, corrupt};

    pub(crate) fn int(value: &Value, what: &str) -> Result<i64, StoreError> {
        match value {
            Value::Int(n) => Ok(*n),
            Value::BulkString(bytes) => std::str::from_utf8(bytes)
                .ok()
                .and_then(|text| text.parse().ok())
                .ok_or_else(|| corrupt(what)),
            Value::SimpleString(text) => text.parse().map_err(|_| corrupt(what)),
            _ => Err(corrupt(what)),
        }
    }

    pub(crate) fn bytes(value: Value, what: &str) -> Result<Vec<u8>, StoreError> {
        match value {
            Value::BulkString(bytes) => Ok(bytes),
            Value::SimpleString(text) => Ok(text.into_bytes()),
            _ => Err(corrupt(what)),
        }
    }

    pub(crate) fn optional_bytes(value: Value, what: &str) -> Result<Option<Vec<u8>>, StoreError> {
        match value {
            Value::Nil => Ok(None),
            value => bytes(value, what).map(Some),
        }
    }

    pub(crate) fn text(value: Value, what: &str) -> Result<String, StoreError> {
        String::from_utf8(bytes(value, what)?).map_err(|_| corrupt(what))
    }

    pub(crate) fn array(value: Value, what: &str) -> Result<Vec<Value>, StoreError> {
        match value {
            Value::Array(items) => Ok(items),
            _ => Err(corrupt(what)),
        }
    }
}

/// The Lua function every script starts with: `now()` is the store time
/// in milliseconds, from `ARGV[1]` when it is set, else the server's
/// `TIME`.
const NOW: &str = r"
local function now()
  if ARGV[1] ~= '' then return tonumber(ARGV[1]) end
  local t = redis.call('TIME')
  return tonumber(t[1]) * 1000 + math.floor(tonumber(t[2]) / 1000)
end
";

/// A script with the [`NOW`] function.
fn script(body: &str) -> redis::Script {
    redis::Script::new(&format!("{NOW}{body}"))
}
