//! Workers fed by an event broker (features `redis-broker` for Redis, `nats` for
//! NATS JetStream and `kafka` for Kafka).
//!
//! The module follows the semver promise, except `Broker::custom`,
//! `Broker::log` and `PartitionLog` (feature `unstable-event-source`):
//! they are the gateway's event source API itself, for brokers of your
//! own, and may change in a minor release.
//!
//! In a split deployment, `rda-proxy gateway` runs the shards and publishes
//! every event to a broker; any number of worker processes run the bot's
//! handlers on them. A worker is an ordinary client with an event
//! [`source`](crate::client::ClientBuilder::source):
//!
//! ```no_run
//! use rda::broker::Broker;
//! use rda::prelude::*;
//!
//! # #[cfg(feature = "redis-broker")]
//! # async fn run(token: rda::model::secret::Token) -> rda::Result {
//! Client::builder(token)
//!     .source(Broker::redis("redis://127.0.0.1:6379").group("bot"))
//!     .run()
//!     .await
//! # }
//! ```
//!
//! The brokers:
//!
//! - `Broker::redis` (feature `redis-broker`): Redis Streams, one stream per
//!   partition, consumer groups. The simplest choice when Redis is already
//!   the bot's store.
//! - `Broker::nats` (feature `nats`): NATS JetStream, coordinated
//!   through the bot's [`Store`](crate::store::Store) (Redis, Postgres).
//! - `Broker::kafka` (feature `kafka`): Apache Kafka or Redpanda, through
//!   a pure-Rust client, coordinated through the bot's store.
//! - `Broker::custom` and `Broker::log` (feature `unstable-event-source`):
//!   an event source or log of your own.
//!
//! Workers of one bot share a consumer group and split the partitions
//! between them; each guild's events go to one worker at a time, in order.
//! Gateway commands (presence updates, member requests, voice joins) go the
//! other way, through each shard's command channel to the gateway proxy.
//! Every worker and the gateway proxy must use the same broker, prefix,
//! partition count and envelope keys ([`EnvelopeKeys`]).
//!
//! What workers and the gateway proxy write to the broker and the store
//! (the event envelope, stream, subject and topic names, progress and
//! lease keys) is covered like other stored data: a 1.x release reads what
//! earlier 1.x releases wrote, so workers and proxies of different 1.x
//! releases work together during a rolling upgrade.
//!
//! # Warming the cache
//!
//! A worker that takes over a partition (at start, or when another worker
//! joins, leaves or crashes) did not see the `GUILD_CREATE`s of its guilds.
//! With the cache on, it first loads the partition's guilds from each
//! gateway proxy's snapshot endpoint (`snapshots(url)` on the sources) and
//! only then reads the partition. Every cached guild carries the broker
//! position of the last event applied to it, so the events the worker
//! reads next are applied only if the snapshot does not reflect them
//! already; handlers receive every event once either way. The snapshot
//! holds the guild structure (metadata, roles, channels, threads, emojis,
//! stickers) and the bot's own member; other members refill from events
//! and member requests. A partition the worker gives up is dropped from its
//! cache.
//!
//! # Interactions deferred by the gateway proxy
//!
//! A worker that falls behind may read an interaction too late to answer
//! it within Discord's 3 seconds. `rda-proxy gateway --auto-defer-after 2s`
//! (Redis broker only) then defers interactions that no worker has read
//! that long after they were published. A worker on `Broker::redis`
//! takes part on its own, nothing to configure:
//!
//! - Before its initial response, each interaction's responder takes the
//!   interaction's claim in Redis. Whoever claims first answers first; a
//!   worker that finds the proxy's claim continues as if it had deferred
//!   itself: a `reply` fills in the "thinking..." placeholder, a component
//!   `update` edits the message, and a modal fails with
//!   [`ResponseError::ModalTooLate`](crate::interaction::ResponseError::ModalTooLate).
//!   Such a lost claim is counted as `rda_interaction_claims_lost_total`.
//!   When Redis does not answer the claim within half a second, the worker
//!   answers anyway (the proxy cannot claim without Redis either).
//! - The worker publishes which commands, components and modals the proxy
//!   may defer, and how: the automatic defer each would get on the worker
//!   (`defer` and `ephemeral` of `#[command]` and `#[component]`, falling
//!   back to the client's defaults). Commands and components with
//!   `defer = off`, groups whose subcommands set their own settings,
//!   autocomplete, in-memory Views and handlers that are not a router are
//!   never deferred by the proxy.
//!
//! The deployment guide (<https://rda.rs/guide/deploying.html>) describes
//! how delivery, failover and deduplication work.

#[cfg(any(feature = "nats", feature = "kafka", feature = "unstable-event-source"))]
mod log;

#[cfg(any(feature = "nats", feature = "kafka", feature = "unstable-event-source"))]
pub use log::LogSource;
pub use rda_gateway::source::codec::{EnvelopeKeys, KeyError, MIN_SECRET_BYTES};
#[cfg(feature = "unstable-event-source")]
pub use rda_gateway::source::log::PartitionLog;

#[cfg(feature = "redis-broker")]
use std::fmt;
use std::sync::Arc;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
#[cfg(feature = "redis-broker")]
use rda_base::time::Clock;
use rda_gateway::shard::outbound::GatewayCommandError;
#[cfg(any(feature = "redis-broker", feature = "unstable-event-source"))]
use rda_gateway::source::EventSource;
use rda_gateway::source::command::{CommandSink, ShardCommand};
#[cfg(feature = "redis-broker")]
use rda_gateway::source::{Deliveries, SourceError, is_passing};
#[cfg(feature = "redis-broker")]
use rda_http::proxy::{ProxySecret, ProxyTls};
#[cfg(feature = "redis-broker")]
use rda_redis::broker::claims::{ClaimHolder, ClaimOutcome, DeferRegistry};
#[cfg(feature = "redis-broker")]
use rda_redis::broker::{DEFAULT_PARTITIONS, InteractionClaims, RedisBroker};
#[cfg(feature = "redis-broker")]
use rda_redis::{RedisStore, RedisStoreBuilder};
#[cfg(feature = "redis-broker")]
use rda_rt::tokio::{Cancellation, RealClock};

/// How long to wait before connecting to the broker again.
const RECONNECT: Duration = Duration::from_secs(2);

/// Event sources of brokers.
#[derive(Debug)]
#[non_exhaustive]
pub struct Broker;

/// A worker's event source, as [`ClientBuilder::source`] takes it: the
/// sources [`Broker`] makes (`RedisSource`, `LogSource`).
///
/// The trait is sealed: only RDA implements it. A source of your own goes
/// through `Broker::custom` (feature `unstable-event-source`).
///
/// [`ClientBuilder::source`]: crate::client::ClientBuilder::source
pub trait Source: sealed::Sealed + Clone + Send + Sync + 'static {}

impl<S: sealed::Sealed + Clone + Send + Sync + 'static> Source for S {}

pub(crate) mod sealed {
    use rda_gateway::source::EventSource;

    /// Makes the source of one run; not nameable outside the crate, so
    /// [`Source`](super::Source) cannot be implemented elsewhere.
    #[allow(unreachable_pub)]
    pub trait Sealed {
        /// The event source of one run of the client.
        fn event_source(&self) -> Box<dyn EventSource>;
    }
}

/// A source of your own as a worker's event source; see
/// [`Broker::custom`].
#[cfg(feature = "unstable-event-source")]
#[derive(Clone, Debug)]
#[must_use = "a source does nothing until it is given to `ClientBuilder::source`"]
pub struct CustomSource<S>(S);

#[cfg(feature = "unstable-event-source")]
impl<S: EventSource + Clone + Sync> sealed::Sealed for CustomSource<S> {
    fn event_source(&self) -> Box<dyn EventSource> {
        Box::new(self.0.clone())
    }
}

#[cfg(feature = "unstable-event-source")]
impl Broker {
    /// Any [`EventSource`] as a worker's source (feature
    /// `unstable-event-source`), for example a broker RDA does not ship.
    /// Each run of the client takes a fresh clone of `source`.
    pub fn custom<S: EventSource + Clone + Sync>(source: S) -> CustomSource<S> {
        CustomSource(source)
    }
}

impl Broker {
    /// The Redis broker at `url` (`redis://host:port/db`, with
    /// `user:password@` when the server needs it, or `rediss://` for TLS),
    /// as a worker's event source; consumer group `bot`, 256 partitions and
    /// the key prefix `rda:` unless changed.
    ///
    /// Nothing connects until the client runs; while Redis cannot be
    /// reached, the worker keeps retrying and receives no events. When trying
    /// again cannot help, as with a wrong password, the client's `run` ends
    /// with the error.
    ///
    /// For a server with a certificate of your own, see
    /// [`redis_with`](Self::redis_with).
    #[cfg(feature = "redis-broker")]
    pub fn redis(url: &str) -> RedisSource {
        Self::redis_with(RedisStore::builder(url))
    }

    /// The Redis broker with the connection settings of `store`, such as a
    /// private certificate authority; otherwise like [`redis`](Self::redis).
    ///
    /// The key prefix of `store` counts, unless
    /// [`RedisSource::prefix`] changes it.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::broker::{Broker, RedisSource};
    /// use rda::redis::RedisStore;
    /// use rda::tls::TrustRoots;
    ///
    /// fn events(ca: TrustRoots) -> RedisSource {
    ///     let redis = RedisStore::builder("rediss://redis.internal:6380").tls_roots(ca);
    ///     Broker::redis_with(redis).group("bot")
    /// }
    /// ```
    #[cfg(feature = "redis-broker")]
    pub fn redis_with(store: RedisStoreBuilder) -> RedisSource {
        RedisSource {
            store,
            group: "bot".into(),
            partitions: DEFAULT_PARTITIONS,
            keys: None,
            lease_ttl: None,
            max_attempts: None,
            dedup_window: None,
            clock: None,
            commands: Arc::default(),
            snapshots: Vec::new(),
            snapshot_secret: None,
            snapshot_tls: None,
            link: ClaimLink::default(),
            #[cfg(feature = "cache")]
            cache: None,
        }
    }
}

/// A worker's source on the Redis broker; see [`Broker::redis`].
#[cfg(feature = "redis-broker")]
#[derive(Clone)]
#[must_use = "a source does nothing until it is given to `ClientBuilder::source`"]
pub struct RedisSource {
    store: RedisStoreBuilder,
    group: String,
    partitions: u32,
    keys: Option<EnvelopeKeys>,
    lease_ttl: Option<Duration>,
    max_attempts: Option<u32>,
    dedup_window: Option<Duration>,
    clock: Option<Arc<dyn Clock>>,
    /// The command sink of the running consumer, once connected.
    commands: Shared,
    /// The management URLs of the gateway proxies to load partition
    /// snapshots from.
    snapshots: Vec<String>,
    snapshot_secret: Option<ProxySecret>,
    snapshot_tls: Option<ProxyTls>,
    /// The interaction claims and defer registry shared with the client's
    /// interaction worker.
    link: ClaimLink,
    /// The client's cache, given by the client before the run.
    #[cfg(feature = "cache")]
    cache: Option<Arc<rda_cache::Cache>>,
}

#[cfg(feature = "redis-broker")]
impl RedisSource {
    /// The link the client's interaction worker takes interaction claims
    /// through and hands its defer registry over.
    pub(crate) fn claim_link(&self) -> ClaimLink {
        self.link.clone()
    }

    /// The consumer group (default `bot`). The workers of one bot use one
    /// group; a second group receives every event again, for a separate
    /// application on the same events.
    ///
    /// # Panics
    ///
    /// Panics when `group` is empty or contains `{` or `}`.
    pub fn group(mut self, group: &str) -> Self {
        assert!(
            !group.is_empty() && !group.contains(['{', '}']),
            "a consumer group name must not be empty or contain `{{` or `}}`; got `{group}`"
        );
        self.group = group.into();
        self
    }

    /// The partition count (default 256); the same as the gateway proxy's
    /// `--partitions`. A worker with another count would miss events, so its
    /// client's `run` ends with an error that names both.
    ///
    /// # Panics
    ///
    /// Panics when `partitions` is 0 or above 65,536.
    pub fn partitions(mut self, partitions: u32) -> Self {
        assert!(
            (1..=65_536).contains(&partitions),
            "a broker needs between 1 and 65,536 partitions; got {partitions}"
        );
        self.partitions = partitions;
        self
    }

    /// The key prefix in Redis (default `rda:`); the same as the gateway
    /// proxy's `--redis-prefix`.
    ///
    /// # Panics
    ///
    /// Panics when `prefix` contains `{` or `}`.
    pub fn prefix(mut self, prefix: &str) -> Self {
        self.store = self.store.prefix(prefix);
        self
    }

    /// Accepts only envelopes signed with `keys` (the gateway proxy's
    /// `--mac-key-file`); others are dropped and counted.
    pub fn keys(mut self, keys: EnvelopeKeys) -> Self {
        self.keys = Some(keys);
        self
    }

    /// How long partition leases last without renewal (default 15 s): a
    /// crashed worker's partitions move to the others after this long.
    pub fn lease_ttl(mut self, ttl: Duration) -> Self {
        self.lease_ttl = Some(ttl);
        self
    }

    /// After how many deliveries that no worker finished an event is put in
    /// quarantine instead of being delivered again (default 3, at least 1),
    /// so that an event which crashes every worker does not stop them all.
    pub fn max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = Some(attempts);
        self
    }

    /// How long a handled event is remembered to drop repeats of it (default
    /// 15 minutes, at least 1 s). Every handled event takes about 150 bytes
    /// of Redis memory for this long: a shorter time saves memory where many
    /// events come, and lets through more late repeats.
    pub fn dedup_window(mut self, window: Duration) -> Self {
        self.dedup_window = Some(window);
        self
    }

    /// Takes the time of the source's waits from `clock`.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Loads the guilds of each partition the worker takes over from the
    /// gateway proxy whose management port is at `url` (its
    /// `--metrics-listen` address, such as `http://gateway-0.gateway:9091`),
    /// before it reads the partition; see [Warming the cache](self#warming-the-cache).
    ///
    /// Call it once per gateway proxy: a partition holds guilds of every
    /// shard, so the worker asks each proxy for its part. A proxy that
    /// cannot be reached is asked three times over about two seconds; then
    /// the worker reads the partition without that proxy's guilds and logs
    /// a warning. Needs the cache (it is ignored without).
    pub fn snapshots(mut self, url: &str) -> Self {
        self.snapshots.push(url.trim_end_matches('/').to_owned());
        self
    }

    /// Sends `secret` with snapshot requests (the gateway proxy's
    /// `--snapshot-secret-file`), as `Proxy-Authorization: Bearer`.
    /// Required when a proxy's management port is not on a loopback
    /// address.
    pub fn snapshot_secret(mut self, secret: ProxySecret) -> Self {
        self.snapshot_secret = Some(secret);
        self
    }

    /// Connects to the gateway proxies' management ports with `tls`: the
    /// private CA their certificates come from and the client certificate
    /// to present. A proxy started with `--tls-client-ca-file` serves
    /// snapshots only to clients with a certificate from that CA. Use
    /// `https://` URLs in [`snapshots`](Self::snapshots).
    pub fn snapshot_tls(mut self, tls: ProxyTls) -> Self {
        self.snapshot_tls = Some(tls);
        self
    }
}

#[cfg(feature = "redis-broker")]
impl fmt::Debug for RedisSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedisSource")
            .field("store", &self.store)
            .field("group", &self.group)
            .field("partitions", &self.partitions)
            .field("signed", &self.keys.is_some())
            .field("snapshots", &self.snapshots.len())
            .field("snapshot_tls", &self.snapshot_tls.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "redis-broker")]
impl sealed::Sealed for RedisSource {
    fn event_source(&self) -> Box<dyn EventSource> {
        Box::new(self.clone())
    }
}

#[cfg(feature = "redis-broker")]
impl EventSource for RedisSource {
    fn run(
        self: Box<Self>,
        deliveries: Deliveries,
        cancel: Cancellation,
    ) -> BoxFuture<'static, Result<(), SourceError>> {
        Box::pin(async move {
            let clock = self
                .clock
                .clone()
                .unwrap_or_else(|| Arc::new(RealClock::new()));
            let store = loop {
                let connecting = self.store.clone().connect();
                let connected = tokio::select! {
                    () = cancel.cancelled() => return Ok(()),
                    connected = connecting => connected,
                };
                match connected {
                    Ok(store) => break store,
                    Err(error) if !is_passing(&error) => return Err(error.into()),
                    // The error never holds the URL, so never its password.
                    Err(error) => tracing::warn!(%error, "cannot reach the broker yet; retrying"),
                }
                tokio::select! {
                    () = cancel.cancelled() => return Ok(()),
                    () = clock.sleep(RECONNECT) => {}
                }
            };
            let mut broker = RedisBroker::new(store).partitions(self.partitions);
            if let Some(keys) = self.keys {
                broker = broker.keys(keys);
            }
            self.link.connected(broker.interaction_claims());
            let partitions = self.partitions;
            let mut consumer = broker.consumer(&self.group).clock(Arc::clone(&clock));
            if let Some(ttl) = self.lease_ttl {
                consumer = consumer.lease_ttl(ttl);
            }
            if let Some(attempts) = self.max_attempts {
                consumer = consumer.max_attempts(attempts);
            }
            if let Some(window) = self.dedup_window {
                consumer = consumer.dedup_window(window);
            }
            #[cfg(feature = "cache")]
            if let Some(cache) = self.cache.clone() {
                match warm::Warmup::new(
                    cache,
                    self.snapshots.clone(),
                    self.snapshot_secret.clone(),
                    self.snapshot_tls.clone(),
                    partitions,
                    Arc::clone(&clock),
                ) {
                    Ok(warmup) => consumer = consumer.hooks(Arc::new(warmup)),
                    Err(error) => {
                        return Err(SourceError::new(
                            "cannot set up the HTTP client for the gateway proxies' snapshots",
                        )
                        .with_source(error));
                    }
                }
            }
            #[cfg(not(feature = "cache"))]
            let _ = partitions;
            *self.commands.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(Arc::new(consumer.commands()));
            // The registry is republished for as long as the consumer runs;
            // that branch never completes on its own.
            let registry = self
                .link
                .publish_registry(Arc::clone(&clock), cancel.clone());
            let result = tokio::select! {
                result = Box::new(consumer).run(deliveries, cancel) => result,
                () = registry => unreachable!("the registry loop never ends"),
            };
            self.commands
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            result
        })
    }

    fn commands(&self) -> Option<Arc<dyn CommandSink>> {
        // The consumer exists only once `run` connected; until then, and
        // after it stopped, commands fail as "shard not running".
        Some(Arc::new(LazyCommands(Arc::clone(&self.commands))))
    }

    #[cfg(feature = "cache")]
    fn cache(&mut self, cache: Arc<rda_cache::Cache>) {
        self.cache = Some(cache);
    }
}

#[cfg(feature = "cache")]
mod warm {
    //! Loading a partition's guilds from the gateway proxies' snapshots.

    use std::sync::Arc;
    use std::time::Duration;

    use rda_base::rt::BoxFuture;
    use rda_base::time::Clock;
    use rda_cache::Cache;
    use rda_gateway::source::PartitionHooks;
    use rda_gateway::source::partition::PartitionKey;
    use rda_http::proxy::{ProxySecret, ProxyTls};
    use rda_http::transport::{ReqwestTransport, Transport, TransportConfig, TransportError};

    /// Requests per proxy and partition before giving up.
    const ATTEMPTS: u32 = 3;
    /// The wait after the first failed request; it doubles.
    const BACKOFF: Duration = Duration::from_millis(500);
    /// The largest snapshot accepted.
    const BODY_LIMIT: usize = 512 * 1024 * 1024;

    /// The partition hooks of a worker with a cache.
    pub(super) struct Warmup {
        cache: Arc<Cache>,
        urls: Arc<[String]>,
        secret: Option<ProxySecret>,
        partitions: u32,
        clock: Arc<dyn Clock>,
        transport: Arc<dyn Transport>,
    }

    impl Warmup {
        pub(super) fn new(
            cache: Arc<Cache>,
            urls: Vec<String>,
            secret: Option<ProxySecret>,
            tls: Option<ProxyTls>,
            partitions: u32,
            clock: Arc<dyn Clock>,
        ) -> Result<Self, TransportError> {
            let mut config = TransportConfig::default();
            config.body_limit = BODY_LIMIT;
            config.timeout = Duration::from_secs(60);
            let transport = match &tls {
                Some(tls) => ReqwestTransport::with_proxy_tls(&config, tls)?,
                None => ReqwestTransport::new(&config)?,
            };
            Ok(Self {
                cache,
                urls: urls.into(),
                secret,
                partitions,
                clock,
                transport: Arc::new(transport),
            })
        }
    }

    impl PartitionHooks for Warmup {
        fn acquired(&self, partition: u32, partitions: u32) -> BoxFuture<'static, ()> {
            // What this worker cached of the partition before is stale.
            let removed = self.cache.remove_guilds(|guild| {
                PartitionKey::Guild(guild).partition(partitions) == partition
            });
            if removed > 0 {
                tracing::debug!(
                    partition,
                    removed,
                    "dropped stale guilds of a partition taken over"
                );
            }
            let (cache, urls, secret, clock, transport) = (
                Arc::clone(&self.cache),
                Arc::clone(&self.urls),
                self.secret.clone(),
                Arc::clone(&self.clock),
                Arc::clone(&self.transport),
            );
            let expected = self.partitions;
            Box::pin(async move {
                for url in urls.iter() {
                    let bytes = fetch(&*transport, &*clock, url, partition, secret.as_ref()).await;
                    let Some(bytes) = bytes else { continue };
                    let cache = Arc::clone(&cache);
                    let restored = tokio::task::spawn_blocking(move || {
                        cache.restore_partition(&bytes, partition, expected)
                    })
                    .await;
                    match restored {
                        Ok(Ok(report)) => tracing::debug!(
                            partition,
                            guilds = report.guilds,
                            "loaded a partition's guilds from a gateway proxy"
                        ),
                        Ok(Err(error)) => tracing::warn!(
                            partition,
                            %error,
                            "a gateway proxy's snapshot was refused; check that the workers and \
                             the proxies use the same partition count and version"
                        ),
                        Err(error) => {
                            tracing::warn!(partition, %error, "loading a snapshot failed")
                        }
                    }
                }
            })
        }

        fn released(&self, partition: u32, partitions: u32) {
            self.cache.remove_guilds(|guild| {
                PartitionKey::Guild(guild).partition(partitions) == partition
            });
        }
    }

    /// Downloads the snapshot of `partition` from the proxy at `url`,
    /// retrying a few times; `None` when it did not work.
    async fn fetch(
        transport: &dyn Transport,
        clock: &dyn Clock,
        url: &str,
        partition: u32,
        secret: Option<&ProxySecret>,
    ) -> Option<Vec<u8>> {
        let mut backoff = BACKOFF;
        for attempt in 1..=ATTEMPTS {
            let mut request = http::Request::get(format!("{url}/snapshot/{partition}"));
            if let Some(secret) = secret {
                request = request.header(
                    http::header::PROXY_AUTHORIZATION,
                    format!("Bearer {}", secret.expose_secret()),
                );
            }
            let Ok(request) = request.body(bytes::Bytes::new()) else {
                tracing::warn!("a gateway proxy's snapshot URL is invalid; check `snapshots(..)`");
                return None;
            };
            match transport.send(request).await {
                Ok(response) if response.status() == http::StatusCode::OK => {
                    return Some(response.into_body().to_vec());
                }
                Ok(response)
                    if response.status() == http::StatusCode::PROXY_AUTHENTICATION_REQUIRED =>
                {
                    tracing::warn!(
                        partition,
                        "a gateway proxy refused the snapshot request; set `snapshot_secret(..)` \
                         to its `--snapshot-secret-file` and, when it has `--tls-client-ca-file`, \
                         `snapshot_tls(..)` with a client certificate from that CA"
                    );
                    return None;
                }
                Ok(response) => tracing::warn!(
                    partition,
                    attempt,
                    status = response.status().as_u16(),
                    "a gateway proxy did not serve a snapshot"
                ),
                // The error never holds the URL.
                Err(error) => {
                    tracing::warn!(partition, attempt, %error, "cannot reach a gateway proxy for a snapshot")
                }
            }
            if attempt < ATTEMPTS {
                clock.sleep(backoff).await;
                backoff *= 2;
            }
        }
        tracing::warn!(
            partition,
            "reading the partition without a gateway proxy's guilds; they fill in as their events arrive"
        );
        None
    }
}

/// How long the published defer registry lasts without being published
/// again.
#[cfg(feature = "redis-broker")]
const REGISTRY_TTL: Duration = Duration::from_secs(5 * 60);
/// How often a running worker publishes its defer registry again.
#[cfg(feature = "redis-broker")]
const REGISTRY_REFRESH: Duration = Duration::from_secs(60);

/// What a worker's Redis source shares with the client's interaction
/// worker: the interaction claims once connected, taken before each
/// initial response so a gateway proxy that defers interactions itself
/// (`rda-proxy gateway --auto-defer-after`) never answers next to the
/// worker, and the defer registry that tells the proxy which interactions
/// it may defer. Cheap to clone: clones share the state.
#[cfg(feature = "redis-broker")]
#[derive(Clone, Default)]
pub(crate) struct ClaimLink(Arc<LinkState>);

#[cfg(feature = "redis-broker")]
#[derive(Default)]
struct LinkState {
    claims: Mutex<Option<InteractionClaims>>,
    registry: Mutex<Option<DeferRegistry>>,
}

#[cfg(feature = "redis-broker")]
impl ClaimLink {
    /// The claim hook for the worker's responders. Until the source is
    /// connected, and when Redis fails, it lets the worker answer: the
    /// proxy cannot claim without Redis either.
    pub(crate) fn hook(&self) -> crate::interaction::responder::ClaimHook {
        use crate::interaction::responder::{Claim, ClaimedBy};
        let by = |holder| match holder {
            ClaimHolder::Deferred { ephemeral, .. } => ClaimedBy::Deferred { ephemeral },
            ClaimHolder::DeferredUpdate => ClaimedBy::DeferredUpdate,
            _ => ClaimedBy::Worker,
        };
        let link = self.clone();
        Arc::new(move |interaction| {
            let claims = link
                .0
                .claims
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            Box::pin(async move {
                let Some(claims) = claims else {
                    return Claim::Won;
                };
                match claims.claim(interaction, ClaimHolder::Worker).await {
                    Ok(ClaimOutcome::Held(holder)) => Claim::Lost(by(holder)),
                    Ok(ClaimOutcome::Sending(holder)) => Claim::Sending(by(holder)),
                    Ok(_) => Claim::Won,
                    Err(error) => {
                        tracing::debug!(%error, "cannot take the interaction's claim; answering anyway");
                        Claim::Won
                    }
                }
            })
        })
    }

    /// Sets the defer registry to publish; `None` publishes none (the
    /// handler is not a router, so nothing is known about it).
    pub(crate) fn set_registry(&self, registry: Option<DeferRegistry>) {
        *self
            .0
            .registry
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = registry;
    }

    fn connected(&self, claims: InteractionClaims) {
        *self.0.claims.lock().unwrap_or_else(PoisonError::into_inner) = Some(claims);
    }

    /// Publishes the registry every [`REGISTRY_REFRESH`]; once `cancel`
    /// fires it stops publishing but never returns.
    async fn publish_registry(&self, clock: Arc<dyn Clock>, cancel: Cancellation) {
        loop {
            let registry = self
                .0
                .registry
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let claims = self
                .0
                .claims
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let (Some(registry), Some(claims)) = (registry, claims)
                && let Err(error) = claims.publish_registry(&registry, REGISTRY_TTL).await
            {
                tracing::warn!(%error, "cannot publish the defer registry for the gateway proxy; retrying");
            }
            tokio::select! {
                () = cancel.cancelled() => std::future::pending::<()>().await,
                () = clock.sleep(REGISTRY_REFRESH) => {}
            }
        }
    }
}

/// The command sink of a running consumer, once it connected.
type Shared = Arc<Mutex<Option<Arc<dyn CommandSink>>>>;

/// The command sink of a source: the running consumer's, once it
/// connected; until then, and after it stopped, commands fail as "shard
/// not running".
struct LazyCommands(Shared);

impl LazyCommands {
    fn current(&self) -> Option<Arc<dyn CommandSink>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl CommandSink for LazyCommands {
    fn shard_count(&self) -> BoxFuture<'_, Option<u32>> {
        Box::pin(async move {
            match self.current() {
                Some(commands) => commands.shard_count().await,
                None => None,
            }
        })
    }

    fn send(&self, command: ShardCommand) -> BoxFuture<'_, Result<(), GatewayCommandError>> {
        Box::pin(async move {
            match self.current() {
                Some(commands) => commands.send(command).await,
                None => Err(GatewayCommandError::ShardStopped),
            }
        })
    }
}

#[cfg(all(test, feature = "redis-broker"))]
mod tests {
    use super::*;

    #[test]
    fn a_redis_source_keeps_the_settings_of_its_store() {
        let store = RedisStore::builder("redis://user:secret@localhost").prefix("shop:");
        let source = Broker::redis_with(store).group("bot");
        let debug = format!("{source:?}");
        assert!(debug.contains("shop:"), "{debug}");
        assert!(!debug.contains("secret"), "{debug}");

        let debug = format!("{:?}", source.prefix("other:"));
        assert!(
            debug.contains("other:") && !debug.contains("shop:"),
            "{debug}"
        );
    }
}
