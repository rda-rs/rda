//! [`LogSource`]: workers on a log broker (NATS JetStream, Kafka or a log
//! of your own).

use std::fmt;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_gateway::source::command::CommandSink;
use rda_gateway::source::log::{LogBroker, PartitionLog};
use rda_gateway::source::partition::DEFAULT_PARTITIONS;
use rda_gateway::source::{Deliveries, EventSource, SourceError, is_passing};
use rda_http::proxy::{ProxySecret, ProxyTls};
use rda_rt::tokio::{Cancellation, RealClock};
use rda_store::StoreError;

use super::{Broker, EnvelopeKeys, LazyCommands, RECONNECT, Shared};
use crate::store::Store;

/// Opens the log for a worker with that many partitions; called again after a
/// failure.
type Connect =
    Arc<dyn Fn(u32) -> BoxFuture<'static, Result<Arc<dyn PartitionLog>, StoreError>> + Send + Sync>;

impl Broker {
    /// A broker on `log`, coordinated through `store` (partition leases,
    /// each group's progress, the member list, worker commands' shard
    /// count): a worker's event source on a log of your own, such as the
    /// in-process [`MemoryLog`](rda_gateway::source::log::MemoryLog).
    /// Consumer group `bot` and 256 partitions unless changed.
    ///
    /// Needs the feature `unstable-event-source`: [`PartitionLog`] is the
    /// gateway's unstable log API.
    #[cfg(feature = "unstable-event-source")]
    pub fn log(log: Arc<dyn PartitionLog>, store: &Store) -> LogSource {
        LogSource::new(
            Arc::new(move |_| {
                let log = Arc::clone(&log);
                Box::pin(std::future::ready(Ok(log)))
            }),
            store,
        )
    }

    /// The NATS JetStream broker at `url` (`nats://host:4222`, with
    /// `user:password@` when the server needs it, or `tls://`), coordinated
    /// through `store`, as a worker's event source; the gateway proxy runs
    /// with `--broker nats://...` and the same store. Streams `RDA_*`,
    /// subjects `rda.*`, consumer group `bot` and 256 partitions unless
    /// changed; see [`nats_with`](Self::nats_with) for other stream
    /// settings. Give it a store on the proxy's Redis server with the
    /// proxy's `--redis-prefix` (`rda:` by default, as
    /// `Store::redis` uses).
    ///
    /// Nothing connects until the client runs; while NATS cannot be
    /// reached, the worker keeps retrying and receives no events. When trying
    /// again cannot help, as with a wrong password, the client's `run` ends
    /// with the error.
    #[cfg(feature = "nats")]
    pub fn nats(url: &str, store: &Store) -> LogSource {
        Self::nats_with(rda_nats::NatsLog::builder(url), store)
    }

    /// The NATS JetStream broker with the settings of `log` (stream and
    /// subject prefixes, credentials file), coordinated through `store`;
    /// see [`nats`](Self::nats).
    #[cfg(feature = "nats")]
    pub fn nats_with(log: rda_nats::NatsLogBuilder, store: &Store) -> LogSource {
        LogSource::new(
            Arc::new(move |_| {
                let log = log.clone();
                Box::pin(async move {
                    let log = log.connect().await?;
                    Ok(Arc::new(log) as Arc<dyn PartitionLog>)
                })
            }),
            store,
        )
    }

    /// The Kafka broker reachable through `bootstrap` (`host:port` of one
    /// or more brokers), coordinated through `store`, as a worker's event
    /// source; the gateway proxy runs with `--broker kafka://...` and the
    /// same store. Topics `rda.*`, consumer group `bot` and 256 partitions
    /// unless changed; topics that do not exist yet get as many Kafka
    /// partitions as the worker has partitions. See
    /// [`kafka_with`](Self::kafka_with) for other topic settings. Give it a
    /// store on the proxy's Redis server with the proxy's `--redis-prefix`.
    ///
    /// Nothing connects until the client runs; while Kafka cannot be
    /// reached, the worker keeps retrying and receives no events. When trying
    /// again cannot help, as with a wrong password, the client's `run` ends
    /// with the error.
    #[cfg(feature = "kafka")]
    pub fn kafka<I, S>(bootstrap: I, store: &Store) -> LogSource
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self::kafka_with(rda_kafka::KafkaLog::builder(bootstrap), store)
    }

    /// The Kafka broker with the settings of `log` (topic prefix, Kafka
    /// partitions, SASL), coordinated through `store`; see
    /// [`kafka`](Self::kafka).
    #[cfg(feature = "kafka")]
    pub fn kafka_with(log: rda_kafka::KafkaLogBuilder, store: &Store) -> LogSource {
        LogSource::new(
            Arc::new(move |partitions| {
                let log = log.clone().partitions_if_new(partitions);
                Box::pin(async move {
                    let log = log.connect().await?;
                    Ok(Arc::new(log) as Arc<dyn PartitionLog>)
                })
            }),
            store,
        )
    }
}

/// A worker's source on a log broker: NATS JetStream (`Broker::nats`,
/// feature `nats`), Kafka (`Broker::kafka`, feature `kafka`) or a log of
/// your own (`Broker::log`, feature `unstable-event-source`).
#[derive(Clone)]
#[must_use = "a source does nothing until it is given to `ClientBuilder::source`"]
pub struct LogSource {
    connect: Connect,
    store: Store,
    store_prefix: String,
    group: String,
    partitions: u32,
    keys: Option<EnvelopeKeys>,
    lease_ttl: Option<Duration>,
    max_attempts: Option<u32>,
    dedup_events: Option<usize>,
    clock: Option<Arc<dyn Clock>>,
    commands: Shared,
    snapshots: Vec<String>,
    snapshot_secret: Option<ProxySecret>,
    snapshot_tls: Option<ProxyTls>,
    #[cfg(feature = "cache")]
    cache: Option<Arc<rda_cache::Cache>>,
}

impl LogSource {
    fn new(connect: Connect, store: &Store) -> Self {
        Self {
            connect,
            store: store.clone(),
            store_prefix: String::new(),
            group: "bot".into(),
            partitions: DEFAULT_PARTITIONS,
            keys: None,
            lease_ttl: None,
            max_attempts: None,
            dedup_events: None,
            clock: None,
            commands: Shared::default(),
            snapshots: Vec::new(),
            snapshot_secret: None,
            snapshot_tls: None,
            #[cfg(feature = "cache")]
            cache: None,
        }
    }

    /// The consumer group (default `bot`). The workers of one bot use one
    /// group; a second group receives every event again.
    ///
    /// # Panics
    ///
    /// Panics when `group` is empty or contains `:`.
    pub fn group(mut self, group: &str) -> Self {
        assert!(
            !group.is_empty() && !group.contains(':'),
            "a consumer group name must not be empty or contain `:`; got `{group}`"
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

    /// A prefix for what the broker keeps in the store (leases, progress),
    /// after the prefix of the store itself (default none).
    ///
    /// Only for a gateway process of your own that sets one too. To match
    /// `rda-proxy gateway`, which uses none, leave this out and give the
    /// source a store with the proxy's `--redis-prefix`. The names of the
    /// streams and topics are a setting of the log:
    /// `NatsLogBuilder::prefix` and `KafkaLogBuilder::prefix`.
    pub fn store_prefix(mut self, prefix: &str) -> Self {
        self.store_prefix = prefix.into();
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

    /// How many events each partition remembers to drop repeats of them
    /// (default 4096). Unlike with Redis this is a number, not a time, and
    /// the memory is the worker's.
    pub fn dedup_events(mut self, events: usize) -> Self {
        self.dedup_events = Some(events);
        self
    }

    /// Takes the time of the source's waits from `clock`.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Loads the guilds of each partition the worker takes over from the
    /// gateway proxy whose management port is at `url`; see
    /// [Warming the cache](super#warming-the-cache). Call it once per
    /// gateway proxy. Needs the cache (it is ignored without).
    pub fn snapshots(mut self, url: &str) -> Self {
        self.snapshots.push(url.trim_end_matches('/').to_owned());
        self
    }

    /// Sends `secret` with snapshot requests (the gateway proxy's
    /// `--snapshot-secret-file`).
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

impl fmt::Debug for LogSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LogSource")
            .field("store_prefix", &self.store_prefix)
            .field("group", &self.group)
            .field("partitions", &self.partitions)
            .field("signed", &self.keys.is_some())
            .field("snapshots", &self.snapshots.len())
            .field("snapshot_tls", &self.snapshot_tls.is_some())
            .finish_non_exhaustive()
    }
}

impl super::sealed::Sealed for LogSource {
    fn event_source(&self) -> Box<dyn EventSource> {
        Box::new(self.clone())
    }
}

impl EventSource for LogSource {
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
            let log = loop {
                let connected = tokio::select! {
                    () = cancel.cancelled() => return Ok(()),
                    connected = (self.connect)(self.partitions) => connected,
                };
                match connected {
                    Ok(log) => break log,
                    Err(error) if !is_passing(&error) => return Err(error.into()),
                    Err(error) => tracing::warn!(%error, "cannot reach the broker yet; retrying"),
                }
                tokio::select! {
                    () = cancel.cancelled() => return Ok(()),
                    () = clock.sleep(RECONNECT) => {}
                }
            };
            let mut broker = LogBroker::new(
                log,
                Arc::clone(self.store.kv()),
                Arc::clone(self.store.leases()),
            )
            .prefix(&self.store_prefix)
            .partitions(self.partitions)
            .clock(Arc::clone(&clock));
            if let Some(keys) = self.keys.clone() {
                broker = broker.keys(keys);
            }
            let mut consumer = broker.consumer(&self.group);
            if let Some(ttl) = self.lease_ttl {
                consumer = consumer.lease_ttl(ttl);
            }
            if let Some(attempts) = self.max_attempts {
                consumer = consumer.max_attempts(attempts);
            }
            if let Some(events) = self.dedup_events {
                consumer = consumer.dedup_window(events);
            }
            #[cfg(feature = "cache")]
            if let Some(cache) = self.cache.clone() {
                match super::warm::Warmup::new(
                    cache,
                    self.snapshots.clone(),
                    self.snapshot_secret.clone(),
                    self.snapshot_tls.clone(),
                    self.partitions,
                    clock,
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
            let _ = clock;
            *self.commands.lock().unwrap_or_else(PoisonError::into_inner) =
                Some(Arc::new(consumer.commands()));
            let result = Box::new(consumer).run(deliveries, cancel).await;
            self.commands
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            result
        })
    }

    fn commands(&self) -> Option<Arc<dyn CommandSink>> {
        Some(Arc::new(LazyCommands(Arc::clone(&self.commands))))
    }

    #[cfg(feature = "cache")]
    fn cache(&mut self, cache: Arc<rda_cache::Cache>) {
        self.cache = Some(cache);
    }
}

// The tests run on the in-memory log, through `Broker::log`.
#[cfg(all(test, feature = "unstable-event-source"))]
mod tests {
    use bytes::Bytes;
    use rda_base::time::Wall;
    use rda_gateway::source::EventEnvelope;
    use rda_gateway::source::log::MemoryLog;

    use super::*;

    #[tokio::test]
    async fn a_worker_reads_what_the_gateway_published_and_routes_its_commands() {
        let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
        let store = Store::in_memory_with_clock(Arc::clone(&clock));
        let log = Arc::new(MemoryLog::new().dedup(64));
        let publisher = LogBroker::new(
            log.clone(),
            Arc::clone(store.kv()),
            Arc::clone(store.leases()),
        )
        .partitions(4);
        publisher.announce_shards(1).await.unwrap();

        let source = Broker::log(log, &store)
            .partitions(4)
            .clock(Arc::clone(&clock));
        let commands = source.commands().unwrap();
        // Before the source runs, commands fail like a stopped shard.
        assert_eq!(commands.shard_count().await, None);
        let (deliveries, mut received) = Deliveries::channel(8);
        let cancel = Cancellation::new();
        let running = tokio::spawn(Box::new(source).run(deliveries, cancel.clone()));

        let raw = Bytes::from_static(
            br#"{"op":0,"s":1,"t":"MESSAGE_CREATE","d":{"id":"1","guild_id":"9"}}"#,
        );
        let partition = publisher.partition_of(0, &raw);
        let envelope = EventEnvelope::new(
            0,
            "session",
            1,
            1,
            partition,
            "MESSAGE_CREATE",
            raw,
            Wall::UNIX_EPOCH,
        );
        publisher.publish(&[envelope]).await.unwrap();
        let delivery = tokio::time::timeout(Duration::from_secs(10), received.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(delivery.envelope.seq, 1);
        assert_eq!(delivery.envelope.partition, partition);
        drop(delivery);
        assert_eq!(commands.shard_count().await, Some(1));

        cancel.cancel();
        running.await.unwrap().unwrap();
        assert_eq!(commands.shard_count().await, None, "stopped again");
    }

    /// A setting that is wrong stays wrong: the client has to hear of it.
    #[tokio::test(start_paused = true)]
    async fn only_errors_that_pass_are_tried_again() {
        let clock: Arc<dyn Clock> = Arc::new(rda_rt::test::TestClock::new(Wall::UNIX_EPOCH));
        let store = Store::in_memory_with_clock(Arc::clone(&clock));
        let tries = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counted = Arc::clone(&tries);
        let connect: Connect = Arc::new(move |partitions| {
            assert_eq!(partitions, 4, "the log hears of the worker's partitions");
            let first = counted.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0;
            Box::pin(std::future::ready(Err(if first {
                StoreError::unavailable("no broker answers")
            } else {
                StoreError::invalid("the password is wrong")
            })))
        });
        let source = LogSource::new(connect, &store).partitions(4).clock(clock);
        let (deliveries, _received) = Deliveries::channel(8);
        let ended = Box::new(source).run(deliveries, Cancellation::new()).await;
        let error = ended.unwrap_err().to_string();
        assert!(error.contains("the password is wrong"), "{error}");
        assert_eq!(tries.load(std::sync::atomic::Ordering::Relaxed), 2);
    }
}
