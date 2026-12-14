//! Workers fed by the Redis broker (feature `broker`).
//!
//! In a split deployment, `rda-proxy gateway` runs the shards and publishes
//! every event to Redis Streams; any number of worker processes run the
//! bot's handlers on them. A worker is an ordinary client with an event
//! [`source`](crate::client::ClientBuilder::source):
//!
//! ```no_run
//! use rda::broker::Broker;
//! use rda::prelude::*;
//!
//! # async fn run(token: rda::model::secret::Token) -> rda::Result {
//! Client::builder(token)
//!     .source(Broker::redis("redis://127.0.0.1:6379").group("bot"))
//!     .run()
//!     .await
//! # }
//! ```
//!
//! Workers of one bot share a consumer group and split the partitions
//! between them; each guild's events go to one worker at a time, in order.
//! Gateway commands (presence updates, member requests, voice joins) go the
//! other way, through each shard's command stream to the gateway proxy.
//! Every worker and the gateway proxy must use the same Redis prefix,
//! partition count and envelope keys. See
//! [`rda_redis::broker`](crate::redis::broker) for how delivery, failover
//! and deduplication work, and for the lower-level types this wraps.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use std::sync::{Mutex, PoisonError};

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_gateway::shard::outbound::CommandError;
use rda_gateway::source::command::{CommandSink, ShardCommand};
use rda_gateway::source::{Deliveries, EventSource, SourceError};
use rda_redis::RedisStore;
use rda_redis::broker::{DEFAULT_PARTITIONS, EnvelopeKeys, RedisBroker, RedisCommands};
use rda_rt::tokio::{Cancellation, RealClock};

/// How long to wait before connecting to Redis again.
const RECONNECT: Duration = Duration::from_secs(2);

/// Event sources of brokers.
#[derive(Debug)]
#[non_exhaustive]
pub struct Broker;

impl Broker {
    /// The Redis broker at `url` (`redis://host:port/db`, with
    /// `user:password@` when the server needs it, or `rediss://` for TLS),
    /// as a worker's event source; consumer group `bot`, 256 partitions and
    /// the key prefix `rda:` unless changed.
    ///
    /// Nothing connects until the client runs; while Redis cannot be
    /// reached, the worker keeps retrying and receives no events.
    pub fn redis(url: &str) -> RedisSource {
        RedisSource {
            url: url.into(),
            prefix: "rda:".into(),
            group: "bot".into(),
            partitions: DEFAULT_PARTITIONS,
            keys: None,
            lease_ttl: None,
            clock: None,
            commands: Arc::default(),
        }
    }
}

/// A worker's source on the Redis broker; see [`Broker::redis`].
#[derive(Clone)]
#[must_use = "a source does nothing until it is given to `ClientBuilder::source`"]
pub struct RedisSource {
    url: String,
    prefix: String,
    group: String,
    partitions: u32,
    keys: Option<EnvelopeKeys>,
    lease_ttl: Option<Duration>,
    clock: Option<Arc<dyn Clock>>,
    /// The command sink of the running consumer, once connected.
    commands: Arc<Mutex<Option<RedisCommands>>>,
}

impl RedisSource {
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
    /// `--partitions`.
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
        assert!(
            !prefix.contains(['{', '}']),
            "a Redis key prefix must not contain `{{` or `}}`; got `{prefix}`"
        );
        self.prefix = prefix.into();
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

    /// Takes the time of the source's waits from `clock`.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }
}

impl fmt::Debug for RedisSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The URL may hold a password.
        f.debug_struct("RedisSource")
            .field("prefix", &self.prefix)
            .field("group", &self.group)
            .field("partitions", &self.partitions)
            .field("signed", &self.keys.is_some())
            .finish_non_exhaustive()
    }
}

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
                let connecting = RedisStore::builder(&self.url)
                    .prefix(&self.prefix)
                    .connect();
                let connected = tokio::select! {
                    () = cancel.cancelled() => return Ok(()),
                    connected = connecting => connected,
                };
                match connected {
                    Ok(store) => break store,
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
            let mut consumer = broker.consumer(&self.group).clock(clock);
            if let Some(ttl) = self.lease_ttl {
                consumer = consumer.lease_ttl(ttl);
            }
            *self.commands.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(consumer.commands());
            let result = Box::new(consumer).run(deliveries, cancel).await;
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
}

/// The command sink of a [`RedisSource`]: the running consumer's, once it
/// connected.
struct LazyCommands(Arc<Mutex<Option<RedisCommands>>>);

impl LazyCommands {
    fn current(&self) -> Option<RedisCommands> {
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

    fn send(&self, command: ShardCommand) -> BoxFuture<'_, Result<(), CommandError>> {
        Box::pin(async move {
            match self.current() {
                Some(commands) => commands.send(command).await,
                None => Err(CommandError::ShardStopped),
            }
        })
    }
}
