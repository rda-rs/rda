//! The RDA event broker on NATS JetStream.
//!
//! In a split deployment, gateway processes (`rda-proxy gateway`) run the
//! shards and publish every dispatch; worker processes consume them and run
//! the handlers. This crate provides the log that carries the events:
//! [`NatsLog`], on JetStream streams. The broker logic itself (partition
//! ownership, progress, redelivery, quarantine, worker commands) is RDA's
//! log broker, coordinated through the bot's store.
//!
//! Bots use it through `rda`: a worker takes
//! `rda::broker::Broker::nats(..)` (feature `nats` of `rda`), or
//! `Broker::nats_with(..)` with the settings of a [`NatsLogBuilder`], and the
//! gateway process runs `rda-proxy gateway --broker nats://...`:
//!
//! ```
//! use rda_nats::NatsLog;
//!
//! let settings = NatsLog::builder("nats://127.0.0.1:4222")
//!     .prefix("bot")
//!     .replicas(3);
//! # let _ = settings;
//! ```
//!
//! # Stability
//!
//! The settings ([`NatsLog::builder`], [`NatsLogBuilder`] and its methods, the
//! constants) and [`NatsLog`]'s own methods follow RDA's semver promise and
//! version, like the `rda` crate. [`NatsLog`] also implements the gateway's
//! log trait (`PartitionLog` of `rda-gateway`, feature
//! `unstable-event-source`); using it through that trait is unstable, as
//! that trait is.
//!
//! # Layout in JetStream
//!
//! Three streams, created on [connect](NatsLogBuilder::connect) when they
//! do not exist (an existing stream's settings are left alone):
//!
//! | Stream | Subjects | Holds |
//! |---|---|---|
//! | `<PREFIX>_EVENTS` | `<prefix>.events.<partition>` | gateway events, at most [`max_len`](NatsLogBuilder::max_len) per partition |
//! | `<PREFIX>_QUARANTINE` | `<prefix>.quarantine.<partition>` | events that failed too often |
//! | `<PREFIX>_COMMANDS` | `<prefix>.commands.<shard>` | worker commands, at most 1,000 per shard |
//!
//! The [prefix](NatsLogBuilder::prefix) defaults to `rda`; the names of the
//! streams have it in capital letters (`RDA_EVENTS`). A partition's offsets are the stream
//! sequences of its subject's messages: they grow within the partition, with
//! gaps where other partitions' messages sit.
//!
//! # Delivery
//!
//! Each event is published with the `Nats-Msg-Id` header
//! `<partition>:<shard>:<session>:<seq>`, so within the stream's
//! [duplicate window](NatsLogBuilder::duplicate_window) a gateway process
//! that publishes an event again (after a failed acknowledgement) stores
//! it once. A publish returns once JetStream acknowledged the message:
//! only then does the gateway process advance its watermark.
//!
//! An event with a trace context also gets a `traceparent` header (W3C
//! trace context), so tools that read the stream see the trace. Workers
//! take the trace from that header when it is valid and from the
//! envelope's copy otherwise.
//!
//! Workers read each partition they hold with an ordered consumer (an
//! ephemeral, flow-controlled consumer that the client recreates from the
//! last sequence it saw when messages go missing), starting at the
//! group's committed offset. Acknowledgement, redelivery after a crash and
//! quarantine are tracked by the log broker in its store, not by JetStream
//! consumer acks: see [`rda_gateway::source::log`] for the mapping.
//!
//! # Large events
//!
//! NATS refuses a message larger than the server's `max_payload`, 1 MB by
//! default, and the `GUILD_CREATE` of a big server can take several
//! megabytes. The gateway process drops an event the server never takes
//! and says so in its log, and workers load that server over REST. Raise
//! `max_payload` to 8 MB when the bot is in big servers.
//!
//! # A deleted stream
//!
//! JetStream counts a stream that was deleted, or lost its data, from 1
//! again. The first process that misses the stream creates it again, with its
//! own settings, and logs a warning. Workers and gateway processes notice when
//! the position they saved is past the stream's end, say so in their logs and
//! read the new stream from its beginning. The events that were in the stream
//! are lost.
//!
//! # Security
//!
//! Anyone who can publish to the subjects can make workers handle events
//! of their choosing: give publishers and workers the same
//! [`EnvelopeKeys`](rda_gateway::source::EnvelopeKeys) (envelopes and
//! commands are then signed), and restrict the NATS accounts: gateway
//! processes publish to `<prefix>.events.>` and read `<prefix>.commands.>`,
//! workers read `<prefix>.events.>` and publish to `<prefix>.commands.>`
//! and `<prefix>.quarantine.>`.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

/// What to connect with TLS with; the same types as in `rda_rt::tls`.
pub use rda_rt::tls::{Identity, TrustRoots};
use std::fmt;
use std::future::poll_fn;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use async_nats::jetstream::context::{
    GetStreamError, GetStreamErrorKind, PublishError, PublishErrorKind,
};
use async_nats::jetstream::{self, consumer, stream};
use bytes::Bytes;
use futures_core::Stream;
use rda_base::rt::BoxFuture;
use rda_base::trace::TRACEPARENT;
use rda_store::{StoreError, StoreErrorKind};

use rda_gateway::source::log::{Append, LogEntry, LogReader, PartitionLog, Topic};

/// How many events each partition keeps by default.
pub const DEFAULT_MAX_LEN: u64 = 10_000;
/// How many commands each shard keeps.
const COMMAND_MAX_LEN: i64 = 1_000;

/// The NATS JetStream log; see the [crate docs](crate). Cheap to clone.
#[derive(Clone)]
pub struct NatsLog {
    context: jetstream::Context,
    names: Arc<Names>,
    settings: Arc<StreamSettings>,
}

/// What the streams are created with.
#[derive(Debug)]
struct StreamSettings {
    /// How many events each partition keeps.
    max_len: i64,
    replicas: usize,
    duplicate_window: Duration,
}

/// Stream and subject names.
#[derive(Debug)]
struct Names {
    stream: String,
    subject: String,
}

impl Names {
    /// The names for `prefix`: the subjects start with it as it is, and the
    /// streams with it in capital letters, where no `.` may be.
    fn new(prefix: &str) -> Self {
        Self {
            stream: prefix.to_ascii_uppercase().replace('.', "_"),
            subject: prefix.to_owned(),
        }
    }

    fn stream(&self, topic: Topic) -> String {
        let suffix = match topic {
            Topic::Commands => "COMMANDS",
            Topic::Quarantine => "QUARANTINE",
            _ => "EVENTS",
        };
        format!("{}_{suffix}", self.stream)
    }

    fn subject(&self, topic: Topic, partition: u32) -> String {
        format!("{}.{}.{partition}", self.subject, topic.name())
    }

    fn wildcard(&self, topic: Topic) -> String {
        format!("{}.{}.*", self.subject, topic.name())
    }
}

impl NatsLog {
    /// Settings for a log on the NATS server at `url` (`nats://host:4222`,
    /// with `user:password@` or a token when the server needs it, or
    /// `tls://` for TLS). For a cluster, give several complete URLs separated
    /// by commas; the first that answers is used, and the others when it is
    /// gone.
    pub fn builder(url: &str) -> NatsLogBuilder {
        NatsLogBuilder {
            url: url.to_owned(),
            prefix: "rda".to_owned(),
            max_len: i64::try_from(DEFAULT_MAX_LEN).unwrap_or(i64::MAX),
            replicas: 1,
            duplicate_window: Duration::from_secs(120),
            credentials: None,
            roots: None,
            identity: None,
        }
    }

    /// Creates the stream of `topic` unless it exists.
    async fn create(&self, topic: Topic) -> Result<(), StoreError> {
        let settings = &*self.settings;
        let config = stream::Config {
            name: self.names.stream(topic),
            subjects: vec![self.names.wildcard(topic)],
            max_messages_per_subject: match topic {
                Topic::Commands => COMMAND_MAX_LEN,
                _ => settings.max_len,
            },
            discard: stream::DiscardPolicy::Old,
            storage: stream::StorageType::File,
            num_replicas: settings.replicas,
            duplicate_window: settings.duplicate_window,
            ..stream::Config::default()
        };
        self.context
            .get_or_create_stream(config)
            .await
            .map_err(stream_error)?;
        Ok(())
    }

    /// Creates the stream of `topic` again, which is gone although it was
    /// there when this process connected.
    async fn create_again(&self, topic: Topic) -> Result<(), StoreError> {
        tracing::warn!(
            stream = self.names.stream(topic),
            "nats: the stream is gone, with what was in it; creating it again"
        );
        self.create(topic).await
    }

    /// Publishes `records` and returns their sequences.
    async fn publish(
        &self,
        topic: Topic,
        records: &[Append<'_>],
    ) -> Result<Vec<u64>, PublishError> {
        // Publish everything first, then wait for the acknowledgements:
        // one round trip for the batch, not one per record.
        let mut pending = Vec::with_capacity(records.len());
        for record in records {
            let mut headers = async_nats::HeaderMap::new();
            if let Some(id) = record.id {
                headers.insert(async_nats::header::NATS_MESSAGE_ID, id);
            }
            if let Some(traceparent) = record.traceparent {
                headers.insert(TRACEPARENT, traceparent);
            }
            let subject = self.names.subject(topic, record.partition);
            let data = Bytes::copy_from_slice(record.data);
            let ack = self
                .context
                .publish_with_headers(subject, headers, data)
                .await?;
            pending.push(ack);
        }
        let mut offsets = Vec::with_capacity(pending.len());
        for ack in pending {
            offsets.push(ack.await?.sequence);
        }
        Ok(offsets)
    }

    /// Opens the ordered consumer of `partition`.
    async fn consume(
        &self,
        topic: Topic,
        partition: u32,
        from: Option<u64>,
    ) -> Result<consumer::Consumer<consumer::pull::OrderedConfig>, stream::ConsumerError> {
        let config = consumer::pull::OrderedConfig {
            filter_subject: self.names.subject(topic, partition),
            deliver_policy: deliver_policy(from),
            ..consumer::pull::OrderedConfig::default()
        };
        self.context
            .create_consumer_on_stream(config, self.names.stream(topic))
            .await
    }

    /// Deletes the log's three streams with everything in them. For tests
    /// and for taking a bot down for good: stop its processes first, because
    /// one that still runs creates the streams again.
    ///
    /// A stream that is already gone is no error, so a deletion that failed
    /// halfway can be repeated.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when NATS cannot be reached or refuses.
    pub async fn delete_all(&self) -> Result<(), StoreError> {
        for topic in [Topic::Events, Topic::Quarantine, Topic::Commands] {
            match self.context.delete_stream(self.names.stream(topic)).await {
                Err(error) if !stream_is_missing(&error) => return Err(unavailable(error)),
                _ => {}
            }
        }
        Ok(())
    }
}

impl fmt::Debug for NatsLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NatsLog")
            .field("stream", &self.names.stream)
            .field("subject", &self.names.subject)
            .finish_non_exhaustive()
    }
}

/// Settings of a [`NatsLog`]; see [`NatsLog::builder`].
#[derive(Clone)]
#[must_use = "the settings do nothing until `connect` is called"]
pub struct NatsLogBuilder {
    url: String,
    prefix: String,
    max_len: i64,
    replicas: usize,
    duplicate_window: Duration,
    credentials: Option<PathBuf>,
    roots: Option<TrustRoots>,
    identity: Option<Identity>,
}

impl NatsLogBuilder {
    /// The prefix of the stream and subject names (default `rda`). With
    /// `bot`, the streams are `BOT_EVENTS`, `BOT_QUARANTINE` and
    /// `BOT_COMMANDS`, and events go to `bot.events.<partition>`. A `.` in
    /// the prefix becomes a `_` in the streams' names.
    ///
    /// Bots that share a NATS account need different prefixes. The gateway
    /// process and the workers of a bot use the same.
    ///
    /// # Panics
    ///
    /// Panics when `prefix` is empty, longer than 200 bytes, holds a character
    /// other than ASCII letters, digits, `.`, `_` and `-`, or has an empty
    /// part (`.bot`, `a..b`), which NATS subjects cannot.
    pub fn prefix(mut self, prefix: &str) -> Self {
        assert!(
            valid_prefix(prefix),
            "a NATS prefix must be 1 to 200 ASCII letters, digits, `.`, `_` or `-`, without an \
             empty part between two `.`; got `{prefix}`"
        );
        self.prefix = prefix.to_owned();
        self
    }

    /// How many events each partition keeps (default 10,000); older ones
    /// are discarded. Workers that fall further behind lose events: size it
    /// for the longest worker outage to ride out. Applies when the stream
    /// is created.
    pub fn max_len(mut self, max_len: u64) -> Self {
        self.max_len = i64::try_from(max_len.max(1)).unwrap_or(i64::MAX);
        self
    }

    /// How many servers store each stream (default 1; 3 or 5 in a
    /// cluster). Applies when the streams are created.
    pub fn replicas(mut self, replicas: u16) -> Self {
        self.replicas = usize::from(replicas.clamp(1, 5));
        self
    }

    /// How long JetStream remembers message IDs to drop a republished
    /// event (default 2 minutes, at least 1 second). Applies when the
    /// streams are created.
    pub fn duplicate_window(mut self, window: Duration) -> Self {
        self.duplicate_window = window.max(Duration::from_secs(1));
        self
    }

    /// Authenticates with the NATS credentials file (`.creds`, a user JWT
    /// and its NKey seed) at `path`.
    pub fn credentials_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.credentials = Some(path.into());
        self
    }

    /// Accepts only server certificates issued by `roots`, instead of those
    /// the operating system trusts: for a server whose certificate comes from
    /// a private authority, as with many managed databases. The connection
    /// uses TLS then, whatever the URL says.
    pub fn tls_roots(mut self, roots: TrustRoots) -> Self {
        self.roots = Some(roots);
        self
    }

    /// Shows a server that asks for one the client certificate `identity`
    /// (mutual TLS). The connection uses TLS then, whatever the URL says.
    pub fn tls_identity(mut self, identity: Identity) -> Self {
        self.identity = Some(identity);
        self
    }

    /// Connects and creates the streams that do not exist yet.
    ///
    /// # Errors
    ///
    /// [`StoreError`]: `Invalid` when the URL is wrong, the credentials file
    /// cannot be read, the server refuses the login, or it refuses the
    /// settings of a stream; trying again does not help then. `Unavailable`
    /// when the server cannot be reached or JetStream does not answer on it.
    pub async fn connect(self) -> Result<NatsLog, StoreError> {
        // TLS where a `tls://` or `wss://` URL or the server asks for it,
        // always with RDA's configuration (`rda_rt::tls`), never with
        // rustls's process-wide provider.
        let (roots, identity) = (self.roots.as_ref(), self.identity.as_ref());
        let own = roots.is_some() || identity.is_some();
        let tls = rda_rt::tls::client_config_with(&[], roots, identity).map_err(|error| {
            StoreError::invalid(format!("cannot set up TLS for NATS: {error}")).with_source(error)
        })?;
        let mut options = async_nats::ConnectOptions::new()
            .name("rda")
            .tls_client_config(tls);
        // Own certificates ask for TLS; otherwise the URL and the server decide.
        options = if own {
            options.require_tls(true)
        } else {
            options.tls_optional()
        };
        if let Some(path) = &self.credentials {
            options = options.credentials_file(path).await.map_err(|error| {
                StoreError::invalid("cannot read the NATS credentials file").with_source(error)
            })?;
        }
        let client = options
            .connect(servers(&self.url))
            .await
            .map_err(connect_error)?;
        let log = NatsLog {
            context: jetstream::new(client),
            names: Arc::new(Names::new(&self.prefix)),
            settings: Arc::new(StreamSettings {
                max_len: self.max_len,
                replicas: self.replicas,
                duplicate_window: self.duplicate_window,
            }),
        };
        for topic in [Topic::Events, Topic::Quarantine, Topic::Commands] {
            log.create(topic).await?;
        }
        Ok(log)
    }
}

impl fmt::Debug for NatsLogBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The URL may hold a password.
        f.debug_struct("NatsLogBuilder")
            .field("prefix", &self.prefix)
            .field("max_len", &self.max_len)
            .field("replicas", &self.replicas)
            .finish_non_exhaustive()
    }
}

impl PartitionLog for NatsLog {
    fn append<'a>(
        &'a self,
        topic: Topic,
        records: &'a [Append<'a>],
    ) -> BoxFuture<'a, Result<Vec<u64>, StoreError>> {
        Box::pin(async move {
            match self.publish(topic, records).await {
                Err(error) if error.kind() == PublishErrorKind::StreamNotFound => {
                    self.create_again(topic).await?;
                    self.publish(topic, records).await.map_err(publish_error)
                }
                published => published.map_err(publish_error),
            }
        })
    }

    fn open(
        &self,
        topic: Topic,
        partition: u32,
        from: Option<u64>,
    ) -> BoxFuture<'_, Result<Box<dyn LogReader>, StoreError>> {
        Box::pin(async move {
            let consumer = match self.consume(topic, partition, from).await {
                Err(error) if consumer_is_missing_stream(&error) => {
                    self.create_again(topic).await?;
                    self.consume(topic, partition, from).await
                }
                consumer => consumer,
            }
            .map_err(unavailable)?;
            let messages = consumer.messages().await.map_err(unavailable)?;
            Ok(Box::new(Reader {
                messages: Box::pin(messages),
            }) as Box<dyn LogReader>)
        })
    }

    fn next_offset(
        &self,
        topic: Topic,
        _partition: u32,
    ) -> BoxFuture<'_, Result<Option<u64>, StoreError>> {
        Box::pin(async move {
            // Sequences are shared by the subjects of the stream.
            let name = self.names.stream(topic);
            let stream = match self.context.get_stream(&name).await {
                Err(error) if stream_is_missing(&error) => {
                    self.create_again(topic).await?;
                    self.context.get_stream(&name).await
                }
                stream => stream,
            }
            .map_err(unavailable)?;
            Ok(Some(stream.cached_info().state.last_sequence + 1))
        })
    }
}

/// The URLs in the comma-separated list `urls`. A comma counts only before
/// another URL: a password may hold one.
fn servers(urls: &str) -> Vec<&str> {
    let mut servers = Vec::new();
    let mut start = 0;
    for (comma, _) in urls.match_indices(',') {
        let next = urls[comma + 1..].trim_start();
        if ["nats://", "tls://", "ws://", "wss://"]
            .iter()
            .any(|scheme| next.starts_with(scheme))
        {
            servers.push(urls[start..comma].trim());
            start = comma + 1;
        }
    }
    servers.push(urls[start..].trim());
    servers
}

/// Where an ordered consumer starts for a read from `from`. Stream
/// sequences start at 1, so offset 0 means the whole stream.
fn deliver_policy(from: Option<u64>) -> consumer::DeliverPolicy {
    match from {
        None => consumer::DeliverPolicy::New,
        Some(0) => consumer::DeliverPolicy::All,
        Some(start_sequence) => consumer::DeliverPolicy::ByStartSequence { start_sequence },
    }
}

/// Whether subjects and, with its `.` replaced, stream names can start with
/// `prefix`.
fn valid_prefix(prefix: &str) -> bool {
    prefix.len() <= 200
        && prefix.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        })
}

/// One partition read through an ordered consumer.
struct Reader {
    messages: Pin<Box<consumer::pull::Ordered>>,
}

impl LogReader for Reader {
    fn next(&mut self, max: usize) -> BoxFuture<'_, Result<Vec<LogEntry>, StoreError>> {
        Box::pin(poll_fn(move |cx| {
            // Everything taken from the stream is returned from this same
            // poll, so a dropped future loses nothing.
            let mut out = Vec::new();
            loop {
                match self.messages.as_mut().poll_next(cx) {
                    Poll::Ready(Some(Ok(message))) => {
                        let offset = match message.info() {
                            Ok(info) => info.stream_sequence,
                            Err(error) => return Poll::Ready(Err(unavailable(error))),
                        };
                        out.push(
                            LogEntry::new(offset, message.payload.clone())
                                .with_traceparent(traceparent(message.headers.as_ref())),
                        );
                        if out.len() >= max.max(1) {
                            return Poll::Ready(Ok(out));
                        }
                    }
                    Poll::Ready(Some(Err(error))) if out.is_empty() => {
                        return Poll::Ready(Err(unavailable(error)));
                    }
                    Poll::Ready(None) if out.is_empty() => {
                        return Poll::Ready(Err(StoreError::unavailable(
                            "nats: the ordered consumer ended",
                        )));
                    }
                    Poll::Pending if out.is_empty() => return Poll::Pending,
                    // Hand over what arrived; an error comes back next time.
                    _ => return Poll::Ready(Ok(out)),
                }
            }
        }))
    }
}

/// The `traceparent` header of a message, if it has one; the consumer
/// checks that it is valid before it prefers it to the envelope's copy.
fn traceparent(headers: Option<&async_nats::HeaderMap>) -> Option<String> {
    let value = headers?.get(TRACEPARENT)?;
    Some(value.as_str().to_owned())
}

/// Whether looking for a stream failed because there is none.
fn stream_is_missing(error: &GetStreamError) -> bool {
    matches!(error.kind(), GetStreamErrorKind::JetStream(error) if is_missing(&error))
}

/// Whether a consumer could not be created because its stream is gone.
fn consumer_is_missing_stream(error: &stream::ConsumerError) -> bool {
    matches!(error.kind(), stream::ConsumerErrorKind::JetStream(error) if is_missing(&error))
}

/// Whether JetStream says that it has no such stream.
fn is_missing(error: &jetstream::Error) -> bool {
    error.error_code() == jetstream::ErrorCode::STREAM_NOT_FOUND
}

/// A failed publish as a store error: a message above the server's
/// `max_payload` never goes through.
fn publish_error(error: PublishError) -> StoreError {
    if error.kind() == PublishErrorKind::MaxPayloadExceeded {
        return StoreError::new(
            StoreErrorKind::TooLarge,
            format!("nats: {error}; raise `max_payload`"),
        );
    }
    unavailable(error)
}

/// Why connecting failed: a refused login or a wrong setting stays one until
/// somebody changes it.
fn connect_error(error: async_nats::ConnectError) -> StoreError {
    use async_nats::ConnectErrorKind as Kind;
    match error.kind() {
        Kind::ServerParse
        | Kind::Authentication
        | Kind::AuthorizationViolation
        | Kind::Configuration => StoreError::invalid(format!("nats: {error}")),
        _ => unavailable(error),
    }
}

/// Why a stream could not be opened or created. JetStream answers settings
/// it does not take with a code of 400, as HTTP does.
fn stream_error(error: jetstream::context::CreateStreamError) -> StoreError {
    match error.kind() {
        jetstream::context::CreateStreamErrorKind::JetStream(refused) if refused.code() == 400 => {
            StoreError::invalid(format!("nats: {error}"))
        }
        _ => unavailable(error),
    }
}

/// A NATS failure as a store error that never shows the URL. The client's
/// error is not attached as the source, because its causes may.
fn unavailable(error: impl fmt::Display) -> StoreError {
    StoreError::unavailable(format!("nats: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_start_positions() {
        let names = Names::new("rda");
        assert_eq!(names.stream(Topic::Events), "RDA_EVENTS");
        assert_eq!(names.wildcard(Topic::Events), "rda.events.*");
        let names = Names::new("bot.prod");
        assert_eq!(names.stream(Topic::Events), "BOT_PROD_EVENTS");
        assert_eq!(names.stream(Topic::Commands), "BOT_PROD_COMMANDS");
        assert_eq!(names.subject(Topic::Quarantine, 7), "bot.prod.quarantine.7");
        assert_eq!(names.wildcard(Topic::Events), "bot.prod.events.*");
        assert_eq!(deliver_policy(None), consumer::DeliverPolicy::New);
        assert_eq!(deliver_policy(Some(0)), consumer::DeliverPolicy::All);
        assert_eq!(
            deliver_policy(Some(42)),
            consumer::DeliverPolicy::ByStartSequence { start_sequence: 42 }
        );
        for valid in ["rda", "bot.prod", "my_bot-2"] {
            assert!(valid_prefix(valid), "{valid}");
        }
        for invalid in ["", "a b", "a..b", ".a", "a.", "a.*", "a.>", "a/b"] {
            assert!(!valid_prefix(invalid), "{invalid}");
        }
    }

    #[test]
    fn a_list_of_servers_is_split_into_its_urls() {
        for (list, expected) in [
            ("nats://a:4222", vec!["nats://a:4222"]),
            ("a:4222", vec!["a:4222"]),
            (
                "nats://a:4222, tls://b:4222,nats://u:p,w@c",
                vec!["nats://a:4222", "tls://b:4222", "nats://u:p,w@c"],
            ),
        ] {
            let found = servers(list);
            assert_eq!(found, expected);
            for url in found {
                assert!(url.parse::<async_nats::ServerAddr>().is_ok(), "{url}");
            }
        }
        // The client itself reads a list as one URL, and refuses it.
        let list = "nats://a:4222,nats://b:4222";
        assert!(list.parse::<async_nats::ServerAddr>().is_err());
    }

    #[test]
    fn the_traceparent_header_is_read() {
        const TRACE: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
        let mut headers = async_nats::HeaderMap::new();
        assert_eq!(traceparent(Some(&headers)), None);
        assert_eq!(traceparent(None), None);
        headers.insert(async_nats::header::NATS_MESSAGE_ID, "0:s:1");
        headers.insert(TRACEPARENT, TRACE);
        assert_eq!(traceparent(Some(&headers)).as_deref(), Some(TRACE));
    }

    #[test]
    #[should_panic(expected = "NATS prefix")]
    fn invalid_prefixes_are_refused() {
        let _ = NatsLog::builder("nats://127.0.0.1:4222").prefix("a b");
    }
}

#[cfg(test)]
mod tls_tests {
    use rda_base::rt::BoxFuture;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    /// Connects to `localhost` with what `settings` adds.
    fn connect(
        settings: impl FnOnce(NatsLogBuilder) -> NatsLogBuilder,
    ) -> impl FnOnce(u16) -> BoxFuture<'static, Result<NatsLog, StoreError>> {
        move |port| {
            let url = format!("nats://localhost:{port}");
            Box::pin(settings(NatsLog::builder(&url)).connect())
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
            let (mut stream, _) = listener.accept().await.unwrap();
            let info = "INFO {\"server_id\":\"x\",\"version\":\"2.11.0\",\"proto\":1,\
                        \"host\":\"localhost\",\"port\":4222,\"headers\":true,\
                        \"max_payload\":1048576,\"tls_required\":true}\r\n";
            stream.write_all(info.as_bytes()).await.unwrap();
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
        let ca = || TrustRoots::from_pem(&pem("ca.pem")).unwrap();
        let identity = || Identity::from_pem(&pem("client.pem"), &pem("client-key.pem")).unwrap();
        let other = TrustRoots::from_pem(&pem("other-ca.pem")).unwrap();

        let both = connect(move |store| store.tls_roots(ca()).tls_identity(identity()));
        assert_eq!(first_byte(both).await, Some(b'C'));
        let another = connect(move |store| store.tls_roots(other).tls_identity(identity()));
        assert_eq!(first_byte(another).await, None, "another authority");
        let anonymous = connect(move |store| store.tls_roots(ca()));
        assert_eq!(first_byte(anonymous).await, None, "no client certificate");
    }
}
