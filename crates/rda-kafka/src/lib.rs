//! The RDA event broker on Apache Kafka (and Kafka-compatible servers such
//! as Redpanda).
//!
//! In a split deployment, gateway processes (`rda-proxy gateway`) run the
//! shards and publish every dispatch; worker processes consume them and run
//! the handlers. This crate provides the log that carries the events:
//! [`KafkaLog`], on Kafka topics, through the pure-Rust
//! client `rskafka` (no librdkafka, no C toolchain). The broker logic itself (partition
//! ownership, progress, redelivery, quarantine, worker commands) is RDA's
//! log broker, coordinated through the bot's store. Kafka consumer groups are not
//! used.
//!
//! Bots use it through `rda`: a worker takes
//! `rda::broker::Broker::kafka(..)` (feature `kafka` of `rda`), or
//! `Broker::kafka_with(..)` with the settings of a [`KafkaLogBuilder`], and the
//! gateway process runs `rda-proxy gateway --broker kafka://...`:
//!
//! ```
//! use rda_kafka::KafkaLog;
//!
//! let settings = KafkaLog::builder(["kafka-0:9092", "kafka-1:9092"])
//!     .partitions(256)
//!     .prefix("bot");
//! # let _ = settings;
//! ```
//!
//! # Stability
//!
//! The settings ([`KafkaLog::builder`], [`KafkaLogBuilder`] and its methods, the
//! constants) and [`KafkaLog`]'s own methods follow RDA's semver promise and
//! version, like the `rda` crate. [`KafkaLog`] also implements the gateway's
//! log trait (`PartitionLog` of `rda-gateway`, feature
//! `unstable-event-source`); using it through that trait is unstable, as
//! that trait is.
//!
//! # Layout in Kafka
//!
//! Three topics, created on [connect](KafkaLogBuilder::connect) when they
//! do not exist (an existing topic is left alone, and used with the
//! partitions it has):
//!
//! | Topic | Kafka partitions | Holds |
//! |---|---|---|
//! | `<prefix>.events` | [`partitions`](KafkaLogBuilder::partitions) | gateway events |
//! | `<prefix>.quarantine` | [`partitions`](KafkaLogBuilder::partitions) | events that failed too often |
//! | `<prefix>.commands` | [`command_partitions`](KafkaLogBuilder::command_partitions) | worker commands |
//!
//! The prefix defaults to `rda`. Broker partition `p` (and the commands of
//! shard `p`) go to Kafka partition `p mod n` of the topic, keyed by `p`;
//! a reader skips records of other keys. Give the events topic as many
//! Kafka partitions as the broker has partitions (256 by default), so no
//! reader skips anything. A partition's offsets are the Kafka offsets of
//! its records.
//!
//! Topics are created with the server's default retention: set
//! `retention.ms` or `retention.bytes` on them for how long workers may
//! fall behind (this client cannot set topic configuration). Records
//! carry the publishing process's wall time as their
//! timestamp, which time-based retention uses.
//!
//! # Delivery
//!
//! A publish returns once the partition leader acknowledged the records
//! (`acks=all` is the server default for `rskafka`'s produce requests:
//! every in-sync replica). The client has no idempotent producer, so a
//! gateway process that publishes an event again after a failed
//! acknowledgement stores it twice; workers drop the copy through the log
//! broker's window of recent `(shard, session, seq)` keys.
//!
//! An event with a trace context also gets a `traceparent` record header
//! (W3C trace context), so tools that read the topic see the trace.
//! Workers take the trace from that header when it is valid UTF-8 and a
//! valid `traceparent`, and from the envelope's copy otherwise.
//!
//! # Large events
//!
//! Kafka refuses a batch larger than `message.max.bytes` of the broker (or
//! `max.message.bytes` of the topic), about 1 MB by default. The log splits
//! what it publishes to stay below that, but a single event can be larger:
//! the `GUILD_CREATE` of a big server can take several megabytes. The
//! gateway process drops an event the broker never takes and says so in its
//! log, and workers load that server over REST. Raise the limit to 8 MB or
//! more when the bot is in big servers.
//!
//! # A deleted topic
//!
//! Kafka counts a topic that was deleted and created again from 0. Workers
//! and gateway processes notice when the position they saved is past the
//! topic's end, say so in their logs and read the new topic from its
//! beginning. A process that misses a topic while it runs creates it again,
//! with the partitions the old one had; turn `auto.create.topics.enable` of
//! the brokers off, or a broker may create it first, with another number.
//!
//! # Security
//!
//! Anyone who can produce to the topics can make workers handle events of
//! their choosing: give publishers and workers the same
//! [`EnvelopeKeys`](rda_gateway::source::EnvelopeKeys) (envelopes and
//! commands are then signed), and restrict the topics with ACLs. An account
//! that may not create topics needs them to exist, and the right to describe
//! them. SASL
//! (`PLAIN`, `SCRAM-SHA-256`, `SCRAM-SHA-512`) is supported through
//! [`sasl`](KafkaLogBuilder::sasl); prefer SCRAM over `PLAIN`.
//!
//! With the feature `tls` (`kafka-tls` of `rda`), connections can be
//! encrypted: `KafkaLogBuilder::tls` checks the brokers' certificates like
//! a browser, `tls_roots` takes the CA of a private cluster, and
//! `tls_identity` a client certificate. Without TLS, keep Kafka on a private
//! network: the events hold what people write.
//!
//! The feature compiles ring next to the TLS backend in use. A bot that also
//! connects to Redis with a `rediss://` URL then has to say which one the
//! Redis client takes: call `rda_rt::tls::TlsBackend::install_default()`
//! first in `main`.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_base::trace::TRACEPARENT;
#[cfg(feature = "tls")]
pub use rda_rt::tls::{Identity, TrustRoots};
use rda_rt::tokio::RealClock;
use rda_store::{StoreError, StoreErrorKind};
use rskafka::BackoffConfig;
use rskafka::chrono::DateTime;
use rskafka::client::error::{Error as KafkaError, ProtocolError};
use rskafka::client::partition::{Compression, OffsetAt, PartitionClient, UnknownTopicHandling};
use rskafka::client::{Client, ClientBuilder, Credentials, SaslConfig};
use rskafka::record::Record;

use rda_gateway::source::log::{Append, LogEntry, LogReader, PartitionLog, Topic};

/// The Kafka partitions of the events and quarantine topics by default:
/// the log broker's default partition count.
pub const DEFAULT_PARTITIONS: u32 = 256;
/// The Kafka partitions of the commands topic by default.
pub const DEFAULT_COMMAND_PARTITIONS: u32 = 16;
/// The record header that carries the record's deduplication ID.
const ID_HEADER: &str = "rda-id";
/// How long a fetch waits on the server for new records: not at all.
/// The client sends every request to a broker over one connection, and
/// Kafka answers the requests of a connection one at a time in order
/// (Kafka protocol guide, "Network"), so a fetch waiting on the server
/// would hold up the fetches of every other partition read through the
/// same broker. Readers wait between empty fetches on their own instead;
/// see [`KafkaLogBuilder::fetch_interval`].
const FETCH_WAIT_MS: i32 = 0;
/// How long a reader waits after an empty fetch by default.
pub const DEFAULT_FETCH_INTERVAL: Duration = Duration::from_millis(200);
/// The bytes a reader asks for at once. A worker holds up to that much for
/// every partition it reads: 64 MiB for 256 partitions that have a backlog.
/// The server returns the first batch of records in any case, however large
/// it is.
// Apache Kafka documentation, "Consumer Configs", `max.partition.fetch.bytes`:
// a first batch above the limit "will still be returned to ensure that the
// consumer can make progress".
const FETCH_BYTES: i32 = 256 * 1024;
/// The most bytes a reader asks for, step by step, of a server that does not
/// do that.
const MAX_FETCH_BYTES: i32 = 32 * 1024 * 1024;
/// The most bytes one produce request carries, unless a single record is
/// larger. Kafka's limit applies to the whole batch of a request.
// Apache Kafka documentation, "Broker Configs": `message.max.bytes` is
// 1048588 by default; the rest is room for the batch's own fields.
const PRODUCE_BYTES: usize = 900 * 1024;

/// The Kafka log; see the [crate docs](crate). Cheap to clone.
#[derive(Clone)]
pub struct KafkaLog {
    inner: Arc<Inner>,
}

struct Inner {
    client: Client,
    prefix: String,
    partitions: u32,
    quarantine_partitions: u32,
    command_partitions: u32,
    fetch_interval: Duration,
    replicas: i16,
    clock: Arc<dyn Clock>,
    /// Partition clients by topic and Kafka partition, created on first use.
    clients: Mutex<HashMap<(Topic, i32), Arc<PartitionClient>>>,
}

impl KafkaLog {
    /// Settings for a log on the Kafka cluster reachable through
    /// `bootstrap` (`host:port` of one or more brokers).
    pub fn builder<I, S>(bootstrap: I) -> KafkaLogBuilder
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        KafkaLogBuilder {
            bootstrap: bootstrap.into_iter().map(Into::into).collect(),
            prefix: "rda".to_owned(),
            partitions: None,
            if_new: DEFAULT_PARTITIONS,
            command_partitions: None,
            fetch_interval: DEFAULT_FETCH_INTERVAL,
            replicas: 1,
            sasl: None,
            #[cfg(feature = "tls")]
            tls: None,
        }
    }

    /// Deletes the log's three topics with everything in them. For tests
    /// and for taking a bot down for good: stop its processes first, because
    /// one that still runs creates the topics again.
    ///
    /// A topic that is already gone is no error, so a deletion that failed
    /// halfway can be repeated.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Kafka cannot be reached or
    /// refuses (topic deletion may be turned off on the server).
    pub async fn delete_all(&self) -> Result<(), StoreError> {
        let controller = self.inner.client.controller_client().map_err(unavailable)?;
        for topic in [Topic::Events, Topic::Quarantine, Topic::Commands] {
            let deleted = controller.delete_topic(self.inner.topic(topic), 30_000);
            match deleted.await {
                Err(error) if !topic_is_gone(&error) => return Err(unavailable(error)),
                _ => {}
            }
        }
        lock(&self.inner.clients).clear();
        Ok(())
    }

    /// Kafka partition and key of broker partition `partition` of `topic`.
    fn place(&self, topic: Topic, partition: u32) -> (i32, Vec<u8>) {
        place(self.inner.count(topic), partition)
    }

    /// The client of Kafka partition `kafka` of `topic`.
    async fn partition_client(
        &self,
        topic: Topic,
        kafka: i32,
    ) -> Result<Arc<PartitionClient>, StoreError> {
        if let Some(client) = lock(&self.inner.clients).get(&(topic, kafka)) {
            return Ok(Arc::clone(client));
        }
        let made = self
            .inner
            .client
            .partition_client(self.inner.topic(topic), kafka, UnknownTopicHandling::Retry)
            .await;
        let client = match made {
            Ok(client) => Arc::new(client),
            // It asks for the partition's leader, which a topic that is gone
            // does not have.
            Err(error) => return Err(self.failed(topic, error).await),
        };
        lock(&self.inner.clients).insert((topic, kafka), Arc::clone(&client));
        Ok(client)
    }

    /// What to answer to a request about `topic` that failed with `error`.
    /// Creates the topic again when that was the reason.
    async fn failed(&self, topic: Topic, error: KafkaError) -> StoreError {
        if !topic_is_gone(&error) {
            return unavailable(error);
        }
        let name = self.inner.topic(topic);
        tracing::warn!(
            topic = name,
            "kafka: the topic is gone, with what was in it; creating it again"
        );
        lock(&self.inner.clients).retain(|(other, _), _| *other != topic);
        match self.inner.create(topic).await {
            // The caller tries again.
            Ok(()) => unavailable(error),
            Err(refused) => refused,
        }
    }
}

impl Inner {
    /// Creates `topic`, unless another process was quicker.
    async fn create(&self, topic: Topic) -> Result<(), StoreError> {
        let controller = self.client.controller_client().map_err(unavailable)?;
        let count = i32::try_from(self.count(topic)).unwrap_or(i32::MAX);
        match controller
            .create_topic(self.topic(topic), count, self.replicas, 30_000)
            .await
        {
            Ok(()) => Ok(()),
            Err(error) if code(&error) == Some(ProtocolError::TopicAlreadyExists) => Ok(()),
            Err(error) => Err(topic_error(error)),
        }
    }

    /// How many Kafka partitions `topic` has, if it exists and this account
    /// may see it.
    async fn found(&self, topics: &[Topic]) -> Result<Vec<Option<u32>>, StoreError> {
        let listed = self.client.list_topics().await.map_err(unavailable)?;
        Ok(topics
            .iter()
            .map(|&topic| {
                let name = self.topic(topic);
                let topic = listed.iter().find(|topic| topic.name == name)?;
                u32::try_from(topic.partitions.len()).ok()
            })
            .collect())
    }

    fn topic(&self, topic: Topic) -> String {
        format!("{}.{}", self.prefix, topic.name())
    }

    fn count(&self, topic: Topic) -> u32 {
        match topic {
            Topic::Commands => self.command_partitions,
            Topic::Quarantine => self.quarantine_partitions,
            _ => self.partitions,
        }
    }
}

impl fmt::Debug for KafkaLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KafkaLog")
            .field("prefix", &self.inner.prefix)
            .field("partitions", &self.inner.partitions)
            .field("command_partitions", &self.inner.command_partitions)
            .finish_non_exhaustive()
    }
}

/// SASL mechanisms; see [`KafkaLogBuilder::sasl`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SaslMechanism {
    /// `PLAIN`: the password is sent as is. Only over a trusted network.
    Plain,
    /// `SCRAM-SHA-256`.
    ScramSha256,
    /// `SCRAM-SHA-512`.
    ScramSha512,
}

/// How the brokers are checked, and what they are shown.
#[cfg(feature = "tls")]
#[derive(Clone, Debug, Default)]
struct Tls {
    /// The operating system's authorities when `None`.
    roots: Option<TrustRoots>,
    identity: Option<Identity>,
}

/// Settings of a [`KafkaLog`]; see [`KafkaLog::builder`].
#[derive(Clone)]
#[must_use = "the settings do nothing until `connect` is called"]
pub struct KafkaLogBuilder {
    bootstrap: Vec<String>,
    prefix: String,
    /// The settings; `None` takes what the topic has.
    partitions: Option<u32>,
    /// The Kafka partitions of topics to create without `partitions`.
    if_new: u32,
    command_partitions: Option<u32>,
    fetch_interval: Duration,
    replicas: i16,
    sasl: Option<(SaslMechanism, String, String)>,
    #[cfg(feature = "tls")]
    tls: Option<Tls>,
}

impl KafkaLogBuilder {
    /// The topic name prefix (default `rda`): the topics are
    /// `<prefix>.events`, `<prefix>.quarantine` and `<prefix>.commands`.
    ///
    /// # Panics
    ///
    /// Panics when `prefix` is empty, longer than 200 bytes or holds a
    /// character other than ASCII letters, digits, `.`, `_` and `-`, which
    /// Kafka topic names cannot.
    pub fn prefix(mut self, prefix: &str) -> Self {
        assert!(
            valid_prefix(prefix),
            "a Kafka topic prefix must be 1 to 200 ASCII letters, digits, `.`, `_` or `-`; got \
             `{prefix}`"
        );
        self.prefix = prefix.to_owned();
        self
    }

    /// The Kafka partitions of the events and quarantine topics (at least 1).
    /// Use the broker's partition count.
    ///
    /// Without this setting, topics that exist are used with the partitions
    /// they have, and new ones get 256 (from a worker of `rda`, its own
    /// partition count). With it, [`connect`](Self::connect) fails when a topic
    /// exists with another number.
    pub fn partitions(mut self, partitions: u32) -> Self {
        self.partitions = Some(partitions.clamp(1, i32::MAX.unsigned_abs()));
        self
    }

    /// The Kafka partitions of the events and quarantine topics when they are
    /// created and [`partitions`](Self::partitions) was not called.
    ///
    /// Only for `rda`, which knows the worker's partition count. Not part of
    /// the public API.
    #[doc(hidden)]
    pub fn partitions_if_new(mut self, partitions: u32) -> Self {
        self.if_new = partitions.clamp(1, i32::MAX.unsigned_abs());
        self
    }

    /// The Kafka partitions of the commands topic (at least 1). Without this
    /// setting, a topic that exists is used with the partitions it has, and a
    /// new one gets 16. With it, [`connect`](Self::connect) fails when the
    /// topic exists with another number.
    pub fn command_partitions(mut self, partitions: u32) -> Self {
        self.command_partitions = Some(partitions.clamp(1, i32::MAX.unsigned_abs()));
        self
    }

    /// How long a reader waits before it asks again after a fetch found
    /// no new records (default 200 ms, at least 10 ms). While records keep
    /// coming, readers fetch again at once; the interval is how late a
    /// record can be noticed in a partition that was idle.
    ///
    /// Every partition a process reads costs one fetch request per
    /// interval while idle, so a shorter interval means quicker delivery
    /// and more requests: a worker reading 64 idle partitions sends 320
    /// requests a second at the default. Fetches do not wait on the
    /// server, because the client reads every partition of a broker over
    /// one connection, which Kafka serves one request at a time.
    pub fn fetch_interval(mut self, interval: Duration) -> Self {
        self.fetch_interval = interval.max(Duration::from_millis(10));
        self
    }

    /// How many brokers store each partition (default 1; 3 in a
    /// production cluster). Applies when the topics are created.
    pub fn replicas(mut self, replicas: u16) -> Self {
        self.replicas = i16::try_from(replicas.max(1)).unwrap_or(i16::MAX);
        self
    }

    /// Authenticates with SASL `mechanism` as `username`.
    pub fn sasl(mut self, mechanism: SaslMechanism, username: &str, password: &str) -> Self {
        self.sasl = Some((mechanism, username.to_owned(), password.to_owned()));
        self
    }

    /// Encrypts every connection with TLS and checks the brokers'
    /// certificates against the authorities the operating system trusts.
    ///
    /// The names in the certificates must be the host names the cluster
    /// advertises (`advertised.listeners`): after the first connection, the
    /// client goes on with those, not with the bootstrap addresses.
    ///
    /// Give the bootstrap addresses of the cluster's TLS listener, often port
    /// 9093 or 9094. A client that speaks TLS to a listener without it, or
    /// the other way round, gets no useful answer: connecting then fails
    /// after about 30 seconds.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_kafka::{KafkaLog, SaslMechanism};
    ///
    /// let settings = KafkaLog::builder(["kafka.example.com:9093"])
    ///     .tls()
    ///     .sasl(SaslMechanism::ScramSha512, "bot", "a long password");
    /// # let _ = settings;
    /// ```
    #[cfg(feature = "tls")]
    pub fn tls(mut self) -> Self {
        self.tls.get_or_insert_default();
        self
    }

    /// Like [`tls`](Self::tls), for brokers whose certificates come from a
    /// private authority: only certificates issued by `roots` are accepted,
    /// no others.
    #[cfg(feature = "tls")]
    pub fn tls_roots(mut self, roots: TrustRoots) -> Self {
        self.tls.get_or_insert_default().roots = Some(roots);
        self
    }

    /// Like [`tls`](Self::tls), and shows brokers that ask for one the
    /// client certificate `identity` (mutual TLS).
    #[cfg(feature = "tls")]
    pub fn tls_identity(mut self, identity: Identity) -> Self {
        self.tls.get_or_insert_default().identity = Some(identity);
        self
    }

    /// Connects and creates the topics that do not exist yet.
    ///
    /// # Errors
    ///
    /// [`StoreError`]: `Unavailable` when no bootstrap broker can be
    /// reached within about 30 seconds, or a topic cannot be created for now.
    /// A broker whose certificate is refused counts as one that cannot be
    /// reached. `Invalid` when TLS cannot be set up, for example because the
    /// key does not belong to the client certificate, the brokers refuse the
    /// login, they do not allow or accept a topic, or a topic has another
    /// number of partitions than was set; trying again does not help then.
    pub async fn connect(self) -> Result<KafkaLog, StoreError> {
        let mut builder = ClientBuilder::new(self.bootstrap)
            .client_id("rda")
            .backoff_config(backoff());
        if let Some((mechanism, username, password)) = self.sasl {
            let credentials = Credentials::new(username, password);
            builder = builder.sasl_config(match mechanism {
                SaslMechanism::Plain => SaslConfig::Plain(credentials),
                SaslMechanism::ScramSha256 => SaslConfig::ScramSha256(credentials),
                SaslMechanism::ScramSha512 => SaslConfig::ScramSha512(credentials),
            });
        }
        #[cfg(feature = "tls")]
        if let Some(Tls { roots, identity }) = &self.tls {
            let config = rda_rt::tls::client_config_with(&[], roots.as_ref(), identity.as_ref())
                .map_err(|error| {
                    let cause = std::error::Error::source(&error)
                        .map(|cause| format!(" ({cause})"))
                        .unwrap_or_default();
                    StoreError::new(StoreErrorKind::Invalid, format!("kafka: {error}{cause}"))
                })?;
            builder = builder.tls_config(Arc::new(config));
        }
        let client = builder.build().await.map_err(connect_error)?;
        let mut inner = Inner {
            client,
            prefix: self.prefix,
            partitions: self.partitions.unwrap_or(self.if_new),
            quarantine_partitions: self.partitions.unwrap_or(self.if_new),
            command_partitions: self
                .command_partitions
                .unwrap_or(DEFAULT_COMMAND_PARTITIONS),
            fetch_interval: self.fetch_interval,
            replicas: self.replicas,
            clock: Arc::new(RealClock::new()),
            clients: Mutex::default(),
        };
        let topics = [Topic::Events, Topic::Quarantine, Topic::Commands];
        // Looks first: an account may use topics it may not create.
        let mut found = inner.found(&topics).await?;
        if found.contains(&None) {
            for (&topic, found) in topics.iter().zip(&found) {
                if found.is_none() {
                    inner.create(topic).await?;
                }
            }
            // Another process may have created them, with another number.
            found = inner.found(&topics).await?;
        }
        // Where a record lies depends on the number of Kafka partitions, so
        // everybody has to go by the number the topic really has.
        let count =
            |topic: Topic, set, found| agreed(&inner.topic(topic), set, found, inner.count(topic));
        let events = count(Topic::Events, self.partitions, found[0])?;
        let quarantine = count(Topic::Quarantine, self.partitions, found[1])?;
        let commands = count(Topic::Commands, self.command_partitions, found[2])?;
        inner.partitions = events;
        inner.quarantine_partitions = quarantine;
        inner.command_partitions = commands;
        Ok(KafkaLog {
            inner: Arc::new(inner),
        })
    }
}

impl fmt::Debug for KafkaLogBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("KafkaLogBuilder");
        #[cfg(feature = "tls")]
        debug.field("tls", &self.tls);
        // Never the password.
        debug
            .field("bootstrap", &self.bootstrap)
            .field("prefix", &self.prefix)
            .field("partitions", &self.partitions)
            .field("command_partitions", &self.command_partitions)
            .field("fetch_interval", &self.fetch_interval)
            .field("replicas", &self.replicas)
            .field("sasl", &self.sasl.as_ref().map(|(mechanism, ..)| mechanism))
            .finish_non_exhaustive()
    }
}

impl PartitionLog for KafkaLog {
    fn append<'a>(
        &'a self,
        topic: Topic,
        records: &'a [Append<'a>],
    ) -> BoxFuture<'a, Result<Vec<u64>, StoreError>> {
        Box::pin(async move {
            let millis = self.inner.clock.wall().as_unix_millis();
            let timestamp = DateTime::from_timestamp_millis(millis).unwrap_or_default();
            // By Kafka partition, keeping each record's place in `records`
            // to return the offsets in order.
            let mut batches: BTreeMap<i32, Vec<(usize, Record)>> = BTreeMap::new();
            for (index, append) in records.iter().enumerate() {
                let (kafka, key) = self.place(topic, append.partition);
                let mut headers = BTreeMap::new();
                if let Some(id) = append.id {
                    headers.insert(ID_HEADER.to_owned(), id.as_bytes().to_vec());
                }
                if let Some(traceparent) = append.traceparent {
                    headers.insert(TRACEPARENT.to_owned(), traceparent.as_bytes().to_vec());
                }
                let record = Record {
                    key: Some(key),
                    value: Some(append.data.to_vec()),
                    headers,
                    timestamp,
                };
                batches.entry(kafka).or_default().push((index, record));
            }
            let mut offsets = vec![0; records.len()];
            for (kafka, batch) in batches {
                let client = self.partition_client(topic, kafka).await?;
                // In order: each request waits for the one before.
                let mut requests = VecDeque::from(split(batch, PRODUCE_BYTES));
                while let Some(mut request) = requests.pop_front() {
                    let produce = request.iter().map(|(_, record)| record.clone()).collect();
                    let stored = match client.produce(produce, Compression::NoCompression).await {
                        Ok(stored) => stored,
                        Err(error) if too_large(&error) => {
                            if request.len() == 1 {
                                return Err(StoreError::new(
                                    StoreErrorKind::TooLarge,
                                    format!("kafka: {error}; raise `message.max.bytes`"),
                                ));
                            }
                            // The server allows less than the default.
                            let rest = request.split_off(request.len() / 2);
                            requests.push_front(rest);
                            requests.push_front(request);
                            continue;
                        }
                        Err(error) => return Err(self.failed(topic, error).await),
                    };
                    if stored.len() != request.len() {
                        return Err(StoreError::unavailable(
                            "kafka: the broker acknowledged a different number of records",
                        ));
                    }
                    for ((index, _), offset) in request.into_iter().zip(stored) {
                        offsets[index] = u64::try_from(offset).unwrap_or(0);
                    }
                }
            }
            Ok(offsets)
        })
    }

    fn open(
        &self,
        topic: Topic,
        partition: u32,
        from: Option<u64>,
    ) -> BoxFuture<'_, Result<Box<dyn LogReader>, StoreError>> {
        Box::pin(async move {
            let (kafka, key) = self.place(topic, partition);
            let client = self.partition_client(topic, kafka).await?;
            let at = match from {
                Some(_) => OffsetAt::Earliest,
                None => OffsetAt::Latest,
            };
            let found = match client.get_offset(at).await {
                Ok(offset) => offset,
                Err(error) => return Err(self.failed(topic, error).await),
            };
            let from = from.map_or(0, |from| i64::try_from(from).unwrap_or(i64::MAX));
            let offset = found.max(from);
            Ok(Box::new(Reader {
                client,
                key,
                offset,
                fetched: VecDeque::new(),
                clock: Arc::clone(&self.inner.clock),
                interval: self.inner.fetch_interval,
                bytes: FETCH_BYTES,
            }) as Box<dyn LogReader>)
        })
    }

    fn next_offset(
        &self,
        topic: Topic,
        partition: u32,
    ) -> BoxFuture<'_, Result<Option<u64>, StoreError>> {
        Box::pin(async move {
            let (kafka, _) = self.place(topic, partition);
            let client = self.partition_client(topic, kafka).await?;
            // The offset after the last record, whatever its name says.
            match client.get_offset(OffsetAt::Latest).await {
                Ok(offset) => Ok(u64::try_from(offset).ok()),
                Err(error) => Err(self.failed(topic, error).await),
            }
        })
    }
}

/// One broker partition read from its Kafka partition.
struct Reader {
    client: Arc<PartitionClient>,
    /// The key of the broker partition's records.
    key: Vec<u8>,
    /// The next Kafka offset to fetch.
    offset: i64,
    /// Records of a fetch that no call has returned yet: a fetch often
    /// brings more than one call asks for.
    fetched: VecDeque<LogEntry>,
    clock: Arc<dyn Clock>,
    /// The wait after a fetch that found nothing new.
    interval: Duration,
    /// The bytes to ask for next; see [`FETCH_BYTES`].
    bytes: i32,
}

impl LogReader for Reader {
    fn next(&mut self, max: usize) -> BoxFuture<'_, Result<Vec<LogEntry>, StoreError>> {
        Box::pin(async move {
            loop {
                if !self.fetched.is_empty() {
                    let count = self.fetched.len().min(max.max(1));
                    return Ok(self.fetched.drain(..count).collect());
                }
                let fetched = self
                    .client
                    .fetch_records(self.offset, 1..self.bytes, FETCH_WAIT_MS)
                    .await;
                let records = match fetched {
                    Ok((records, high_watermark)) if records.is_empty() => {
                        match more_bytes(self.bytes, self.offset, high_watermark) {
                            Some(bytes) => self.bytes = bytes,
                            None => self.clock.sleep(self.interval).await,
                        }
                        continue;
                    }
                    Ok((records, _high_watermark)) => {
                        self.bytes = FETCH_BYTES;
                        records
                    }
                    // Retention removed what was next: go on from what is
                    // left, as the log contract asks.
                    Err(error) if code(&error) == Some(ProtocolError::OffsetOutOfRange) => {
                        let earliest = self
                            .client
                            .get_offset(OffsetAt::Earliest)
                            .await
                            .map_err(unavailable)?;
                        if earliest <= self.offset {
                            let latest = self
                                .client
                                .get_offset(OffsetAt::Latest)
                                .await
                                .map_err(unavailable)?;
                            if latest < self.offset {
                                // Past the end: the topic was created again, or
                                // lost records. Whoever reads decides where to
                                // go on.
                                return Err(StoreError::unavailable(format!(
                                    "kafka: the partition ends at {latest}, before the position \
                                     {} to read from",
                                    self.offset
                                )));
                            }
                            continue;
                        }
                        tracing::warn!(
                            skipped = earliest - self.offset,
                            "kafka: records were removed by retention before they were read"
                        );
                        self.offset = earliest;
                        continue;
                    }
                    Err(error) => return Err(unavailable(error)),
                };
                // Everything fetched is either kept in `fetched` or skipped
                // as another key's: a future dropped while fetching loses
                // nothing, as the offset moves only here.
                for record in records {
                    if record.offset < self.offset {
                        continue;
                    }
                    self.offset = record.offset + 1;
                    if record.record.key.as_deref() != Some(self.key.as_slice()) {
                        continue;
                    }
                    let traceparent = traceparent(&record.record.headers);
                    let data = Bytes::from(record.record.value.unwrap_or_default());
                    self.fetched.push_back(
                        LogEntry::new(u64::try_from(record.offset).unwrap_or(0), data)
                            .with_traceparent(traceparent),
                    );
                }
            }
        })
    }
}

/// How many bytes to ask for after a fetch of at most `bytes` from `offset`
/// brought nothing: more when there is a record at `offset` or after it, which
/// was too large then. `None` when there is nothing to read, or no more to ask
/// for.
fn more_bytes(bytes: i32, offset: i64, high_watermark: i64) -> Option<i32> {
    (offset < high_watermark && bytes < MAX_FETCH_BYTES)
        .then(|| bytes.saturating_mul(4).min(MAX_FETCH_BYTES))
}

/// The `traceparent` header of a record, if it has one in UTF-8; the
/// consumer checks that it is valid before it prefers it to the
/// envelope's copy.
fn traceparent(headers: &BTreeMap<String, Vec<u8>>) -> Option<String> {
    String::from_utf8(headers.get(TRACEPARENT)?.clone()).ok()
}

/// Kafka partition (of `count`) and record key of broker partition (or
/// shard) `partition`.
fn place(count: u32, partition: u32) -> (i32, Vec<u8>) {
    let kafka = i32::try_from(partition % count.max(1)).unwrap_or(0);
    (kafka, partition.to_string().into_bytes())
}

/// Retries inside the client: quick at first, giving up after 30 seconds
/// so a broker outage surfaces as an error the log broker retries on.
fn backoff() -> BackoffConfig {
    BackoffConfig {
        init_backoff: Duration::from_millis(100),
        max_backoff: Duration::from_secs(5),
        base: 2.0,
        deadline: Some(Duration::from_secs(30)),
    }
}

/// The protocol error code of `error`, if the server answered with one.
fn code(error: &KafkaError) -> Option<ProtocolError> {
    match error {
        KafkaError::ServerError { protocol_error, .. } => Some(*protocol_error),
        _ => None,
    }
}

/// Whether a request failed because its topic does not exist. The client
/// tries for a while first; its error then holds the reason only as text.
fn topic_is_gone(error: &KafkaError) -> bool {
    let missing = ProtocolError::UnknownTopicOrPartition;
    match error {
        KafkaError::ServerError { protocol_error, .. } => *protocol_error == missing,
        KafkaError::RetryFailed(_) => error.to_string().contains(&missing.to_string()),
        _ => false,
    }
}

/// Whether the server refused a request because of its size.
fn too_large(error: &KafkaError) -> bool {
    matches!(
        code(error),
        Some(ProtocolError::MessageTooLarge | ProtocolError::RecordListTooLarge)
    )
}

/// Splits `batch` into batches of at most about `limit` bytes, in order; a
/// record larger than that gets a batch of its own.
fn split(batch: Vec<(usize, Record)>, limit: usize) -> Vec<Vec<(usize, Record)>> {
    let mut out: Vec<Vec<(usize, Record)>> = Vec::new();
    let mut size = 0;
    for (index, record) in batch {
        let bytes = record.approximate_size();
        match out.last_mut() {
            Some(last) if size + bytes <= limit => {
                size += bytes;
                last.push((index, record));
            }
            _ => {
                size = bytes;
                out.push(vec![(index, record)]);
            }
        }
    }
    out
}

/// How many Kafka partitions to go by for a topic that exists: as many as it
/// has, `found`, which must be what was `set`. `assumed` is for a topic the
/// cluster does not show (an access rule may hide it).
fn agreed(
    topic: &str,
    set: Option<u32>,
    found: Option<u32>,
    assumed: u32,
) -> Result<u32, StoreError> {
    let Some(found) = found.filter(|&found| found > 0) else {
        tracing::warn!(
            topic,
            assumed,
            "kafka: cannot see how many partitions a topic has; going by the settings"
        );
        return Ok(assumed);
    };
    match set {
        Some(set) if set != found => Err(StoreError::invalid(format!(
            "kafka: the topic `{topic}` has {found} partitions, but the settings say {set}, so \
             events would be looked for in the wrong place: set the number the topic has, or \
             delete the topic so that it is created again"
        ))),
        _ => Ok(found),
    }
}

/// Whether `prefix` is a valid topic name prefix.
fn valid_prefix(prefix: &str) -> bool {
    // Kafka topic names are at most 249 characters of [a-zA-Z0-9._-]
    // (Apache Kafka's `Topic.validate`); the longest suffix added here is
    // `.quarantine`.
    (1..=200).contains(&prefix.len())
        && prefix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Why connecting failed. A refused login stays one until somebody changes
/// the settings, but the client only passes it on as text, inside the error of
/// its last attempt.
fn connect_error(error: KafkaError) -> StoreError {
    let text = error.to_string();
    let refused = [
        ProtocolError::SaslAuthenticationFailed.to_string(),
        ProtocolError::UnsupportedSaslMechanism.to_string(),
        "unsupported sasl mechanism".to_owned(),
    ];
    if refused.iter().any(|reason| text.contains(reason)) {
        return StoreError::invalid(format!("kafka: {text}")).with_source(error);
    }
    unavailable(error)
}

/// Why a topic could not be created: `Invalid` for what only another setting
/// or another access rule changes.
fn topic_error(error: KafkaError) -> StoreError {
    match code(&error) {
        Some(
            ProtocolError::TopicAuthorizationFailed
            | ProtocolError::ClusterAuthorizationFailed
            | ProtocolError::InvalidTopicException
            | ProtocolError::InvalidPartitions
            | ProtocolError::InvalidConfig
            | ProtocolError::PolicyViolation,
        ) => StoreError::invalid(format!("kafka: {error}")).with_source(error),
        _ => unavailable(error),
    }
}

/// A Kafka failure as a store error. The client's errors hold broker
/// addresses but never the SASL password.
fn unavailable(error: impl std::error::Error + Send + Sync + 'static) -> StoreError {
    StoreError::unavailable(format!("kafka: {error}")).with_source(error)
}

#[cfg(test)]
mod tests {
    use rskafka::client::error::RequestContext;

    use super::*;

    #[test]
    fn topic_prefixes_are_checked() {
        assert!(valid_prefix("rda") && valid_prefix("bot-prod_1.events"));
        assert!(!valid_prefix("") && !valid_prefix("a b") && !valid_prefix("a/b"));
        assert!(!valid_prefix(&"x".repeat(201)));
    }

    #[test]
    fn partitions_map_onto_kafka_partitions_by_key() {
        assert_eq!(place(256, 7), (7, b"7".to_vec()));
        assert_eq!(place(16, 300), (12, b"300".to_vec()));
        assert_eq!(place(1, 5).0, 0);
    }

    #[test]
    fn the_traceparent_header_is_read() {
        const TRACE: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
        let mut headers = BTreeMap::new();
        assert_eq!(traceparent(&headers), None);
        headers.insert(TRACEPARENT.to_owned(), TRACE.as_bytes().to_vec());
        assert_eq!(traceparent(&headers).as_deref(), Some(TRACE));
        headers.insert(TRACEPARENT.to_owned(), vec![0xff, 0xfe]);
        assert_eq!(traceparent(&headers), None, "not UTF-8");
    }

    #[test]
    fn batches_are_split_by_size_in_order() {
        let record = |bytes: usize| Record {
            key: None,
            value: Some(vec![0; bytes]),
            headers: BTreeMap::new(),
            timestamp: DateTime::default(),
        };
        let batch = [400, 400, 400, 5000, 100]
            .into_iter()
            .map(record)
            .enumerate()
            .collect();
        let places: Vec<Vec<usize>> = split(batch, 1000)
            .into_iter()
            .map(|batch| batch.into_iter().map(|(index, _)| index).collect())
            .collect();
        assert_eq!(places, [vec![0, 1], vec![2], vec![3], vec![4]]);
        assert!(split(Vec::new(), 1000).is_empty());
    }

    #[test]
    fn a_fetch_grows_only_for_a_record_that_did_not_fit() {
        assert_eq!(more_bytes(FETCH_BYTES, 5, 5), None, "nothing to read");
        let mut bytes = FETCH_BYTES;
        while let Some(more) = more_bytes(bytes, 5, 6) {
            assert!(more > bytes);
            bytes = more;
        }
        assert_eq!(bytes, MAX_FETCH_BYTES);
    }

    #[test]
    #[should_panic(expected = "topic prefix")]
    fn invalid_prefixes_are_refused() {
        let _ = KafkaLog::builder(["127.0.0.1:9092"]).prefix("a b");
    }

    #[test]
    fn the_builder_never_shows_the_password() {
        let builder = KafkaLog::builder(["127.0.0.1:9092"])
            .sasl(SaslMechanism::ScramSha512, "bot", "hunter2")
            .partitions(0)
            .replicas(3);
        let debug = format!("{builder:?}");
        assert!(!debug.contains("hunter2"), "{debug}");
        assert!(debug.contains("partitions: Some(1)"), "{debug}");
    }

    #[test]
    fn a_topic_with_another_partition_count_is_refused() {
        assert_eq!(agreed("rda.events", None, Some(64), 256).unwrap(), 64);
        assert_eq!(agreed("rda.events", Some(64), Some(64), 64).unwrap(), 64);
        assert_eq!(agreed("rda.events", Some(64), None, 64).unwrap(), 64);
        let error = agreed("rda.events", Some(256), Some(64), 256).unwrap_err();
        assert_eq!(error.kind(), StoreErrorKind::Invalid);
        let text = error.to_string();
        for part in ["rda.events", "256", "64"] {
            assert!(text.contains(part), "{text}");
        }
    }

    #[test]
    fn a_refused_login_or_topic_is_not_tried_again() {
        let refused = |protocol_error| KafkaError::ServerError {
            protocol_error,
            error_message: None,
            request: RequestContext::Topic("rda.events".to_owned()),
            response: None,
            is_virtual: false,
        };
        let kind = |error| topic_error(refused(error)).kind();
        assert_eq!(
            kind(ProtocolError::TopicAuthorizationFailed),
            StoreErrorKind::Invalid
        );
        assert_eq!(
            kind(ProtocolError::NotController),
            StoreErrorKind::Unavailable
        );
        let login = refused(ProtocolError::SaslAuthenticationFailed);
        assert_eq!(connect_error(login).kind(), StoreErrorKind::Invalid);
        let gone = refused(ProtocolError::LeaderNotAvailable);
        assert_eq!(connect_error(gone).kind(), StoreErrorKind::Unavailable);
    }

    #[cfg(feature = "tls")]
    fn pem(name: &str) -> Vec<u8> {
        std::fs::read(format!(
            "{}/../rda-rt/tests/fixtures/tls/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// What a broker with the test certificate sees of a client with
    /// `settings`: the start of its first request, or `None` when there is no
    /// connection. The certificate is for `localhost`.
    #[cfg(feature = "tls")]
    async fn first_request(
        settings: impl FnOnce(KafkaLogBuilder) -> KafkaLogBuilder,
    ) -> Option<Vec<u8>> {
        use rda_rt::tls::ClientCertificates;
        use tokio::io::AsyncReadExt as _;

        let server = Identity::from_pem(&pem("server.pem"), &pem("server-key.pem")).unwrap();
        let clients = TrustRoots::from_pem(&pem("ca.pem")).unwrap();
        let acceptor =
            rda_rt::tls::acceptor(&server, ClientCertificates::Required(&clients), &[]).unwrap();
        let listener = tokio::net::TcpListener::bind("localhost:0").await.unwrap();
        let address = format!("localhost:{}", listener.local_addr().unwrap().port());
        let client = settings(KafkaLog::builder([address])).connect();
        let broker = async {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = acceptor.accept(stream).await.ok()?;
            let mut start = vec![0; 8];
            stream.read_exact(&mut start).await.ok()?;
            Some(start)
        };
        tokio::select! {
            _ = client => panic!("this is no Kafka"),
            start = broker => start,
        }
    }

    #[cfg(feature = "tls")]
    #[tokio::test]
    async fn tls_checks_both_sides() {
        let ca = || TrustRoots::from_pem(&pem("ca.pem")).unwrap();
        let identity = || Identity::from_pem(&pem("client.pem"), &pem("client-key.pem")).unwrap();

        let start = first_request(|kafka| kafka.tls_roots(ca()).tls_identity(identity()))
            .await
            .expect("a connection");
        // The length of the request, then ApiVersions (key 18).
        assert_eq!(start[4..6], [0, 18], "{start:?}");

        assert_eq!(
            first_request(KafkaLogBuilder::tls).await,
            None,
            "an unknown authority"
        );
        let other = TrustRoots::from_pem(&pem("other-ca.pem")).unwrap();
        let refused = first_request(|kafka| kafka.tls_roots(other).tls_identity(identity())).await;
        assert_eq!(refused, None, "another authority");
        let refused = first_request(|kafka| kafka.tls_roots(ca())).await;
        assert_eq!(refused, None, "no client certificate");
        let plain = first_request(|kafka| kafka).await;
        assert_eq!(plain, None, "TLS only when asked for");
    }

    #[cfg(feature = "tls")]
    #[tokio::test]
    async fn a_key_of_another_certificate_is_refused_at_once() {
        let mixed = Identity::from_pem(&pem("client.pem"), &pem("server-key.pem")).unwrap();
        let error = KafkaLog::builder(["localhost:1"])
            .tls_identity(mixed)
            .connect()
            .await
            .unwrap_err();
        assert_eq!(error.kind(), StoreErrorKind::Invalid, "{error}");
        assert!(error.to_string().contains("together"), "{error}");
    }
}
