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
//!   so the scripts work on Redis Cluster (see [Redis Cluster](#redis-cluster)).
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
//! # Redis Cluster
//!
//! With the feature `cluster`, [`RedisStore::cluster`] or a
//! `redis+cluster://host:port,host:port` URL (`rediss+cluster://` for TLS)
//! connects to a Redis Cluster: the store learns every primary from the
//! nodes named, sends each call to the primary that owns its key, and
//! follows the cluster when slots move or a replica takes over. A plain
//! `redis://` URL that names a cluster node fails at
//! [`connect`](RedisStoreBuilder::connect) with an error that says so,
//! rather than with redirections at run time.
//!
//! Everything the store offers works on a cluster, the same keys as on one
//! server:
//!
//! - Each script and each multi-key command touches keys of one hash tag:
//!   `{kv}` for all key-value entries (and so for everything built on
//!   them: session records, the shard generation record, the session start
//!   ledger, fatal markers), `{lease:<key>}` per lease, `{q:<queue>}` per
//!   queue, `{identify:<bucket>}` per identify bucket, `{rl:<bot>}` for the
//!   shared rate limits of a bot, `{invalid:<name>}` per invalid-request
//!   counter, `{g<guild>}` per guild of the cache projection,
//!   `{broker:<partition>}` per broker partition and `{broker}` for the
//!   broker's shared records and shard command streams. One server and a
//!   cluster use the same key names, so data moves between them with a
//!   plain copy of the keys.
//! - Batches of calls on keys of several slots (publishing to several
//!   partitions, acknowledging their events) are split per slot and sent
//!   at once. They were never atomic, on one server either.
//! - The wake-up signals use classic pub/sub, which a cluster passes to
//!   every node: the store subscribes on one of the nodes named, and on
//!   the next when that one fails.
//!
//! Limits:
//!
//! - All key-value entries share the slot of `{kv}`, so one primary serves
//!   them; spreading them would cost the atomic version counter. Queues,
//!   leases, partitions and guilds spread over the cluster.
//! - A broker consumer that holds several partitions reads their streams
//!   with one non-blocking read each and waits up to 250 ms between empty
//!   rounds, as no single blocking read may name streams of several slots:
//!   events that arrive after a quiet spell are read up to that much later
//!   than on one server.
//! - Scripts take the time from the node that runs them, so the nodes'
//!   clocks should agree (NTP), as with the processes of one server.
//! - The cluster client sends a command again when the connection drops
//!   before its reply arrives, so a command may run twice. An enqueue
//!   recognises its own job and reports it created; a claim run twice
//!   leaves the first batch claimed until its visibility timeout runs
//!   out, and a completion or release run twice reports the claim as
//!   lost although the job was settled. Jobs are delivered at least once
//!   in any case: keep handlers idempotent.
//! - Only database 0 exists on a cluster; a `redis+cluster://` URL that
//!   names another database fails to connect.
//! - The account also needs `CLUSTER SLOTS`, from which the store learns
//!   the cluster's layout. The cluster's own access rules apply on every
//!   node, so give the account the same rights everywhere.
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
//! `rediss://` URLs need the feature `tls-aws-lc` (on by default) or
//! `tls-ring`: rustls with that backend, checking the server's
//! certificate against the operating system's root certificates. Without
//! them such a URL fails to connect with an error that says so. redis
//! takes rustls's process-wide crypto provider, which rustls picks by
//! itself only when one backend is compiled in; with both, install one at
//! the start of `main` or the connection fails with an error that says so.
//!
//! The account needs the commands the scripts use (`EVALSHA`, `EVAL`,
//! `TIME`, `TYPE`, `PUBLISH`, `SUBSCRIBE` and the hash, sorted set, list and
//! string commands on the prefix), so an ACL user can be limited to them,
//! to the keys `~rda:*` and to the channel `&rda:queues`. A call that needs
//! a right the account lacks (`NOPERM`) fails with
//! [`Invalid`](rda_store::StoreErrorKind::Invalid): it fails until somebody
//! grants the right, so trying again does not help.
//! `INFO` is optional: with it, [`connect`](RedisStoreBuilder::connect)
//! refuses a plain URL that names a node of a Redis Cluster.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

#[cfg(feature = "unstable-broker")]
pub mod broker;
#[cfg(feature = "ratelimit")]
mod buckets;
mod connection;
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

/// What to connect with TLS with; the same types as in `rda_rt::tls`.
#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
pub use rda_rt::tls::{Identity, TrustRoots};
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Wall};
use rda_store::StoreError;
use redis::aio::ConnectionManagerConfig;
use redis::{ErrorKind, Value};

use crate::connection::Connection;

#[cfg(not(feature = "unstable-broker"))]
use rda_rt as _;

/// Checks that redis' TLS will find a crypto provider. redis builds its
/// rustls configuration from rustls's process-wide provider, which rustls
/// picks by itself only when exactly one is compiled in; with both
/// backends and none installed it would panic at the first connection.
#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
fn tls_provider_ready() -> Result<(), StoreError> {
    use rda_rt::tls::TlsBackend;

    if rustls::crypto::CryptoProvider::get_default().is_some() {
        return Ok(());
    }
    match TlsBackend::selected() {
        None => Err(StoreError::invalid(
            "redis: `rediss://` needs a TLS backend: enable the feature `tls-aws-lc` or \
             `tls-ring` of rda-redis",
        )),
        Some(_) if TlsBackend::ambiguous() => Err(StoreError::invalid(
            "redis: `rediss://` uses rustls's process-wide crypto provider, which rustls \
             cannot choose with both `tls-aws-lc` and `tls-ring` enabled (the TLS of Kafka \
             also enables the second): call `TlsBackend::install_default()` of `rda::tls` or \
             `rda_rt::tls` at the start of `main`, or enable only one of the features",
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
    /// Opens the broker's connections for blocking commands, which must
    /// not hold up the shared one.
    #[cfg_attr(not(feature = "unstable-broker"), allow(dead_code))]
    opener: Opener,
    /// The servers the pub/sub connection of the wake-up signals may use,
    /// tried in turn: the one server, or the cluster's seed nodes (a
    /// cluster passes every message to every node).
    pubsub: Vec<redis::Client>,
    connection: Connection,
    prefix: Box<str>,
    clock: Option<Arc<dyn Clock>>,
    /// The wake-up signals of the queues and the task that subscribes.
    signals: listen::Signals,
}

impl RedisStore {
    /// Connects to the server at `url` with the default settings.
    ///
    /// `url` is `redis://host:port/db`, with `user:password@` when the
    /// server needs it, or `rediss://` for TLS with the feature
    /// `tls-aws-lc` or `tls-ring`. A
    /// Redis Cluster (feature `cluster`) is named by
    /// `redis+cluster://host:port,host:port` (or `rediss+cluster://`): some
    /// of its nodes, separated by commas, from which the store learns the
    /// rest; see [Redis Cluster](crate#redis-cluster).
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Invalid`) when the URL is invalid, needs a feature
    /// that is off, or is a plain one that names a node of a cluster, or when
    /// the server refuses the login; (`Unavailable`) when the server cannot
    /// be reached; (`Corrupt`) when the data under the prefix was written in
    /// a newer format (see [`RedisStoreBuilder::connect`]).
    pub async fn connect(url: &str) -> Result<Self, StoreError> {
        Self::builder(url).connect().await
    }

    /// A builder for a connection to `url` (any form
    /// [`connect`](Self::connect) takes), to change the key prefix.
    pub fn builder(url: &str) -> RedisStoreBuilder {
        RedisStoreBuilder {
            target: Target::parse(url),
            prefix: "rda:".into(),
            clock: None,
            #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
            roots: None,
            #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
            identity: None,
        }
    }

    /// A builder for a connection to the Redis Cluster that `nodes` belong
    /// to: URLs of some of its nodes (`redis://host:port`, with
    /// `user:password@` when the cluster needs it, or `rediss://` for TLS),
    /// from which the store learns the rest. The same as
    /// [`builder`](Self::builder) with a `redis+cluster://` URL.
    ///
    /// ```no_run
    /// # async fn demo() -> Result<(), rda_store::StoreError> {
    /// use rda_redis::RedisStore;
    ///
    /// let store = RedisStore::cluster(["redis://10.0.0.1:6379", "redis://10.0.0.2:6379"])
    ///     .connect()
    ///     .await?;
    /// # let _ = store;
    /// # Ok(()) }
    /// ```
    #[cfg(feature = "cluster")]
    pub fn cluster<I, S>(nodes: I) -> RedisStoreBuilder
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        RedisStoreBuilder {
            target: Target::Cluster(nodes.into_iter().map(Into::into).collect()),
            prefix: "rda:".into(),
            clock: None,
            #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
            roots: None,
            #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
            identity: None,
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

    /// The clock of this process, for waits and caches around the store: the
    /// one given to the builder, or else the system clock. Expiry and lease
    /// ownership go by the server's time unless a clock was given.
    pub fn clock(&self) -> Arc<dyn Clock> {
        self.inner
            .clock
            .clone()
            .unwrap_or_else(|| Arc::new(rda_rt::tokio::RealClock::new()))
    }

    /// A wake-up listener for `queue`; see [`listen`](crate::listen).
    fn queue_listener(&self, queue: &str) -> Option<rda_store::queue::QueueListener> {
        let clock = self.clock();
        self.inner
            .signals
            .listen(queue, &self.inner.pubsub, self.signal_channel(), clock)
    }

    fn connection(&self) -> Connection {
        self.inner.connection.clone()
    }

    /// Whether the store is connected to a Redis Cluster (built with
    /// [`RedisStore::cluster`] or a `redis+cluster://` URL), rather than to
    /// one server. Always `false` without the feature `cluster`.
    pub fn is_cluster(&self) -> bool {
        self.inner.connection.is_cluster()
    }

    /// A connection of its own (not shared with the store's other calls),
    /// for blocking reads, whose replies may take up to
    /// `response_timeout`. It reconnects by itself like the shared one.
    #[cfg(feature = "unstable-broker")]
    async fn dedicated(&self, response_timeout: Duration) -> Result<Connection, StoreError> {
        match &self.inner.opener {
            Opener::Single(client) => client
                .get_connection_manager_with_config(single_config(response_timeout))
                .await
                .map(Connection::Single)
                .map_err(unavailable),
            #[cfg(feature = "cluster")]
            Opener::Cluster(client) => {
                let config = redis::cluster::ClusterConfig::new()
                    .set_connection_timeout(CONNECT_TIMEOUT)
                    .set_response_timeout(response_timeout);
                client
                    .get_async_connection_with_config(config)
                    .await
                    .map(Connection::Cluster)
                    .map_err(unavailable)
            }
        }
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
#[derive(Clone)]
#[must_use = "a builder does nothing until `connect` is awaited"]
pub struct RedisStoreBuilder {
    target: Target,
    prefix: Box<str>,
    clock: Option<Arc<dyn Clock>>,
    #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
    roots: Option<TrustRoots>,
    #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
    identity: Option<Identity>,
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

    /// Accepts only server certificates issued by `roots`, instead of those
    /// the operating system trusts: for a server whose certificate comes from
    /// a private authority, as with many managed databases. Needs
    /// a `rediss://` URL.
    #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
    pub fn tls_roots(mut self, roots: TrustRoots) -> Self {
        self.roots = Some(roots);
        self
    }

    /// Shows a server that asks for one the client certificate `identity`
    /// (mutual TLS). Needs
    /// a `rediss://` URL.
    #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
    pub fn tls_identity(mut self, identity: Identity) -> Self {
        self.identity = Some(identity);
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
    /// [`StoreError`] (`Invalid`) when the URL is invalid or needs a feature
    /// that is off, or the server refuses the login; (`Unavailable`) when the
    /// server cannot be reached; (`Corrupt`) when the data under the prefix was
    /// written in a newer format by a later release of rda-redis (the
    /// message names it), or its format record is damaged.
    pub async fn connect(self) -> Result<RedisStore, StoreError> {
        let nodes = match &self.target {
            Target::Single(url) => std::slice::from_ref(url),
            Target::Cluster(nodes) => nodes.as_slice(),
            Target::Invalid(error) => return Err(StoreError::invalid(error.clone())),
        };
        #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
        let certificates = {
            let encrypted = |url: &String| {
                url.get(..9)
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case("rediss://"))
            };
            if nodes.iter().any(encrypted) {
                tls_provider_ready()?;
            }
            let own = certificates(self.roots.as_ref(), self.identity.as_ref());
            if own.is_some() && !nodes.iter().all(encrypted) {
                return Err(StoreError::invalid(
                    "redis: `tls_roots` and `tls_identity` need a URL that starts with `rediss://`",
                ));
            }
            own
        };
        let open = |url: &String| {
            #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
            if let Some(certificates) = &certificates {
                return redis::Client::build_with_tls(url.as_str(), certificates.clone());
            }
            redis::Client::open(url.as_str())
        };
        let pubsub = nodes
            .iter()
            .map(open)
            .collect::<Result<Vec<_>, _>>()
            .map_err(invalid)?;
        let (opener, connection) = match self.target {
            Target::Single(_) => {
                let client = pubsub
                    .first()
                    .cloned()
                    .ok_or_else(|| StoreError::unavailable("redis: no server to connect to"))?;
                let connection = client
                    .get_connection_manager_with_config(single_config(RESPONSE_TIMEOUT))
                    .await
                    .map_err(connect_error)?;
                let mut connection = Connection::Single(connection);
                refuse_cluster_node(&mut connection).await?;
                (Opener::Single(client), connection)
            }
            #[cfg(feature = "cluster")]
            Target::Cluster(nodes) => {
                let builder = redis::cluster::ClusterClient::builder(nodes)
                    .connection_timeout(CONNECT_TIMEOUT)
                    .response_timeout(RESPONSE_TIMEOUT)
                    .retries(3)
                    .max_retry_wait(2_000);
                #[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
                let builder = match certificates {
                    Some(certificates) => builder.certs(certificates),
                    None => builder,
                };
                let client = builder.build().map_err(invalid)?;
                let connection = client.get_async_connection().await.map_err(connect_error)?;
                (Opener::Cluster(client), Connection::Cluster(connection))
            }
            #[cfg(not(feature = "cluster"))]
            Target::Cluster(_) => {
                return Err(StoreError::invalid(
                    "redis: connecting to a Redis Cluster needs the feature `cluster` of rda-redis",
                ));
            }
            Target::Invalid(error) => return Err(StoreError::invalid(error)),
        };
        let store = RedisStore {
            inner: Arc::new(Inner {
                opener,
                pubsub,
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

/// The authorities and the client certificate as the Redis client takes them;
/// `None` for the operating system's authorities and no certificate.
#[cfg(any(feature = "tls-aws-lc", feature = "tls-ring"))]
fn certificates(
    roots: Option<&TrustRoots>,
    identity: Option<&Identity>,
) -> Option<redis::TlsCertificates> {
    if roots.is_none() && identity.is_none() {
        return None;
    }
    Some(redis::TlsCertificates {
        client_tls: identity.map(|identity| {
            let (chain, key) = identity.pem();
            redis::ClientTlsConfig {
                client_cert: chain.to_vec(),
                client_key: key.to_vec(),
            }
        }),
        root_cert: roots.map(|roots| roots.pem().to_vec()),
    })
}

/// Where a builder connects to.
#[derive(Clone)]
enum Target {
    /// One server.
    Single(String),
    /// Seed nodes of a Redis Cluster.
    Cluster(Vec<String>),
    /// A URL that cannot work, with the reason.
    Invalid(String),
}

impl Target {
    /// Reads `url`: a `redis+cluster://` or `rediss+cluster://` URL names
    /// a cluster by some of its nodes, separated by commas, which share the
    /// URL's user, password and path; any other URL names one server.
    fn parse(url: &str) -> Self {
        let Some((scheme, rest)) = url.split_once("://") else {
            return Self::Single(url.into());
        };
        let scheme = scheme.to_ascii_lowercase();
        let base = match scheme.as_str() {
            "redis+cluster" => "redis",
            "rediss+cluster" => "rediss",
            _ => return Self::Single(url.into()),
        };
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, suffix) = rest.split_at(end);
        let database = suffix.split('?').next().unwrap_or("").trim_matches('/');
        if !database.is_empty() && database != "0" {
            return Self::Invalid(format!(
                "redis: a Redis Cluster has only database 0, but the URL names database \
                 `{database}`; drop the path or use `/0`"
            ));
        }
        let (user, hosts) = match authority.rsplit_once('@') {
            Some((user, hosts)) => (format!("{user}@"), hosts),
            None => (String::new(), authority),
        };
        let nodes: Vec<String> = hosts
            .split(',')
            .map(str::trim)
            .filter(|host| !host.is_empty())
            .map(|host| format!("{base}://{user}{host}{suffix}"))
            .collect();
        if nodes.is_empty() {
            return Self::Invalid(format!(
                "redis: the URL `{scheme}://...` names no cluster node; list them as \
                 `{scheme}://host:port,host:port`"
            ));
        }
        Self::Cluster(nodes)
    }
}

/// The settings of a connection to one server whose replies may take up
/// to `response_timeout`.
fn single_config(response_timeout: Duration) -> ConnectionManagerConfig {
    ConnectionManagerConfig::new()
        .set_connection_timeout(Some(CONNECT_TIMEOUT))
        .set_response_timeout(Some(response_timeout))
        .set_number_of_retries(3)
        .set_max_delay(Duration::from_secs(2))
}

/// How long a connection attempt may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a call on the shared connection may wait for its reply.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Fails when a plain URL names a node of a Redis Cluster: the node would
/// answer most keys with a redirection to another node, so calls would
/// fail one by one at run time. An account that may not run `INFO` is not
/// checked.
async fn refuse_cluster_node(connection: &mut Connection) -> Result<(), StoreError> {
    let info: Result<String, _> = redis::cmd("INFO")
        .arg("cluster")
        .query_async(connection)
        .await;
    if info.is_ok_and(|info| info.contains("cluster_enabled:1")) {
        return Err(StoreError::invalid(
            "redis: the server is a node of a Redis Cluster; connect with \
             `redis+cluster://host:port,host:port` (feature `cluster` of rda-redis) or \
             `RedisStore::cluster`",
        ));
    }
    Ok(())
}

/// Opens further connections of a store.
#[cfg_attr(not(feature = "unstable-broker"), allow(dead_code))]
// One per store: the size difference does not matter.
#[allow(clippy::large_enum_variant)]
enum Opener {
    Single(redis::Client),
    #[cfg(feature = "cluster")]
    Cluster(redis::cluster::ClusterClient),
}

/// Why the first connection failed: a refused login or a wrong setting stays
/// one until somebody changes it.
fn connect_error(error: redis::RedisError) -> StoreError {
    match error.kind() {
        ErrorKind::AuthenticationFailed | ErrorKind::InvalidClientConfig => invalid(error),
        _ => unavailable(error),
    }
}

/// A Redis error as a store error.
fn invalid(error: redis::RedisError) -> StoreError {
    StoreError::invalid(format!("redis: {error}")).with_source(error)
}

/// Why a call failed: `Unavailable`, except when the account lacks a right
/// or a new connection's login is refused, which lasts until somebody
/// changes it.
fn unavailable(error: redis::RedisError) -> StoreError {
    // Every reply of a pipeline: the error itself names the first one only,
    // and that of a transaction none.
    let replies = error.clone().into_server_errors();
    let refused = replies
        .iter()
        .flat_map(|replies| replies.iter())
        .any(|(_, reply)| {
            // Inside a script, Redis 7 and later report the missing right as a
            // plain `ERR` that is told apart by its text only.
            reply.code() == "NOPERM"
                || reply
                    .details()
                    .is_some_and(|detail| detail.starts_with("ACL failure in script"))
        });
    if refused || error.kind() == ErrorKind::AuthenticationFailed {
        return invalid(error);
    }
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

/// The longest TTL given to Redis: about a hundred years. Redis refuses an
/// expiry beyond its range (`Duration::MAX`). The key-value and lease
/// scripts also add the TTL to the server time as a Lua number, which is
/// exact and printed as a whole number only below 10^14; a longer TTL would
/// store an expiry like `9.2233720368548e+18` that no later read can parse.
const MAX_SCRIPT_TTL: i64 = 100 * 365 * 24 * 60 * 60 * 1000;

/// `duration` in whole milliseconds as a TTL: at least 1, at most
/// [`MAX_SCRIPT_TTL`].
fn script_ttl(duration: Duration) -> i64 {
    millis(duration).clamp(1, MAX_SCRIPT_TTL)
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

/// The server the tests that need one run against:
/// `RDA_TEST_REDIS_CLUSTER_URLS` (node URLs separated by commas) for a
/// Redis Cluster, else `RDA_TEST_REDIS_URL`; `None` skips them.
#[cfg(test)]
pub(crate) fn test_url() -> Option<String> {
    if let Ok(nodes) = std::env::var("RDA_TEST_REDIS_CLUSTER_URLS") {
        let hosts: Vec<&str> = nodes
            .split(',')
            .map(str::trim)
            .map(|node| node.split_once("://").map_or(node, |(_, host)| host))
            .collect();
        return Some(format!("redis+cluster://{}", hosts.join(",")));
    }
    std::env::var("RDA_TEST_REDIS_URL").ok()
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

#[cfg(test)]
mod tests {
    use rda_store::StoreErrorKind;
    use redis::{ErrorKind, RedisError, ServerErrorKind};

    use super::{Target, unavailable};

    #[test]
    fn a_missing_right_is_no_outage() {
        let kind = |kind: ErrorKind| unavailable(RedisError::from((kind, "refused"))).kind();
        assert_eq!(
            kind(ErrorKind::AuthenticationFailed),
            StoreErrorKind::Invalid
        );
        // As Redis 8 sends them.
        for (reply, wanted) in [
            (
                "-NOPERM User bot has no permissions to run the 'xadd' command",
                StoreErrorKind::Invalid,
            ),
            (
                "-ERR ACL failure in script: User bot has no permissions to run the 'xadd' command",
                StoreErrorKind::Invalid,
            ),
            ("-ERR value is not an integer", StoreErrorKind::Unavailable),
        ] {
            let reply = redis::parse_redis_value(format!("{reply}\r\n").as_bytes()).unwrap();
            let error = reply.extract_error().unwrap_err();
            assert_eq!(unavailable(error).kind(), wanted);
        }
        for passing in [
            ErrorKind::Io,
            ErrorKind::Server(ServerErrorKind::BusyLoading),
            ErrorKind::Server(ServerErrorKind::ClusterDown),
            ErrorKind::Server(ServerErrorKind::ReadOnly),
        ] {
            assert_eq!(kind(passing), StoreErrorKind::Unavailable, "{passing:?}");
        }
    }

    fn nodes(url: &str) -> Vec<String> {
        match Target::parse(url) {
            Target::Cluster(nodes) => nodes,
            Target::Single(url) => panic!("read as one server: {url}"),
            Target::Invalid(error) => panic!("refused: {error}"),
        }
    }

    #[test]
    fn a_cluster_url_names_each_node_with_the_shared_parts() {
        assert_eq!(
            nodes("redis+cluster://user:secret@10.0.0.1:7000,10.0.0.2:7001/0?protocol=resp2"),
            [
                "redis://user:secret@10.0.0.1:7000/0?protocol=resp2",
                "redis://user:secret@10.0.0.2:7001/0?protocol=resp2",
            ]
        );
        assert_eq!(
            nodes("REDISS+CLUSTER://[::1]:7000, [::1]:7001"),
            ["rediss://[::1]:7000", "rediss://[::1]:7001"]
        );
    }

    #[test]
    fn other_urls_name_one_server() {
        assert!(matches!(
            Target::parse("redis://127.0.0.1:6379/15"),
            Target::Single(url) if url == "redis://127.0.0.1:6379/15"
        ));
        assert!(matches!(
            Target::parse("unix:/tmp/redis.sock"),
            Target::Single(_)
        ));
    }

    #[test]
    fn a_cluster_url_without_nodes_or_with_a_database_is_refused() {
        assert!(matches!(
            Target::parse("redis+cluster://"),
            Target::Invalid(_)
        ));
        assert!(matches!(
            Target::parse("redis+cluster://127.0.0.1:7000/15"),
            Target::Invalid(error) if error.contains("only database 0")
        ));
    }
}

#[cfg(all(test, any(feature = "tls-aws-lc", feature = "tls-ring")))]
mod tls_tests {
    use rda_base::rt::BoxFuture;
    use tokio::io::AsyncReadExt as _;

    use super::*;

    /// Connects to `localhost` with what `settings` adds.
    fn connect(
        settings: impl FnOnce(RedisStoreBuilder) -> RedisStoreBuilder,
    ) -> impl FnOnce(u16) -> BoxFuture<'static, Result<RedisStore, StoreError>> {
        move |port| {
            let url = format!("rediss://localhost:{port}");
            Box::pin(settings(RedisStore::builder(&url)).connect())
        }
    }

    fn pem(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/../rda-rt/tests/fixtures/tls/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// A server that asks for a client certificate and gets one byte after
    /// the handshake from `client`; `None` when the handshake fails.
    async fn first_byte<T>(client: impl FnOnce(u16) -> BoxFuture<'static, T>) -> Option<u8> {
        let server = Identity::from_pem(&pem("server.pem"), &pem("server-key.pem")).unwrap();
        let clients = TrustRoots::from_pem(&pem("ca.pem")).unwrap();
        let clients = rda_rt::tls::ClientCertificates::Required(&clients);
        let acceptor = rda_rt::tls::acceptor(&server, clients, &[]).unwrap();
        let listener = tokio::net::TcpListener::bind("localhost:0").await.unwrap();
        let client = client(listener.local_addr().unwrap().port());
        let server = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(stream).await.ok()?;
            stream.read_u8().await.ok()
        };
        let (mut client, mut server) = (std::pin::pin!(client), std::pin::pin!(server));
        tokio::select! {
            first = &mut server => first,
            _ = &mut client => server.await,
        }
    }

    #[tokio::test]
    async fn own_certificates_are_shown_and_checked() {
        // Both backends are compiled in with every feature on.
        let _ = rda_rt::tls::TlsBackend::install_default();
        let ca = || TrustRoots::from_pem(&pem("ca.pem")).unwrap();
        let identity = || Identity::from_pem(&pem("client.pem"), &pem("client-key.pem")).unwrap();
        let other = TrustRoots::from_pem(&pem("other-ca.pem")).unwrap();

        let both = connect(move |store| store.tls_roots(ca()).tls_identity(identity()));
        assert_eq!(first_byte(both).await, Some(b'*'));
        let another = connect(move |store| store.tls_roots(other).tls_identity(identity()));
        assert_eq!(first_byte(another).await, None, "another authority");
        let anonymous = connect(move |store| store.tls_roots(ca()));
        assert_eq!(first_byte(anonymous).await, None, "no client certificate");
    }

    #[tokio::test]
    async fn own_certificates_need_a_tls_url() {
        let roots = TrustRoots::from_pem(&pem("ca.pem")).unwrap();
        let store = RedisStore::builder("redis://localhost:1").tls_roots(roots);
        let error = store.connect().await.unwrap_err();
        assert!(error.to_string().contains("rediss://"), "{error}");
    }
}
