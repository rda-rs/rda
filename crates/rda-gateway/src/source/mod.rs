//! Event sources other than the process's own shards (feature
//! `unstable-event-source`).
//!
//! In a split deployment, a gateway process runs the shards and publishes
//! every dispatch to a broker; worker processes consume them and run the
//! handlers. Both sides use this module:
//!
//! - The publishing side turns each dispatch into an [`EventEnvelope`]:
//!   the raw frame with its shard, session and sequence number, and the
//!   [partition] that orders it. [`codec`] writes it as bytes,
//!   signed with an [`EnvelopeKeys`] MAC.
//! - The consuming side implements [`EventSource`]: it reads envelopes back
//!   and hands each to the pipeline as a [`Delivery`] with a
//!   [`SeqToken::external`] whose drop acknowledges it to the broker. The
//!   [`router`] feeds deliveries into the same processing tasks
//!   ([`process::run`](crate::pipeline::process::run)) a shard feeds, so
//!   the cache, the dispatcher and the handlers see no difference.
//!
//! Acknowledgement follows the watermark rule: an event is acknowledged
//! when its token is dropped, that is when every handler finished or gave
//! up on it, and never before. A worker that stops (or crashes) with
//! events in flight leaves them unacknowledged, and the broker delivers
//! them again.
//!
//! # Stability
//!
//! The feature is named `unstable-event-source` because the envelope
//! layout and these traits may still change in a minor release while the
//! split deployment matures. The wire format carries a version byte, so a
//! reader recognizes envelopes it cannot decode.

pub mod codec;
pub mod command;
#[cfg(feature = "unstable-conformance")]
pub mod conformance;
#[doc(hidden)]
pub mod control;
pub mod log;
pub mod partition;
#[doc(hidden)]
pub mod router;

use std::fmt;
use std::sync::Arc;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_rt::tokio::Cancellation;
use rda_store::{StoreError, StoreErrorKind};
use tokio::sync::mpsc;

pub use codec::{DecodeError, EnvelopeKeys};

use crate::pipeline::watermark::SeqToken;

/// One dispatch on its way from a shard to a worker, as a broker carries
/// it.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EventEnvelope {
    /// The shard that received the event.
    pub shard: u32,
    /// The gateway session the event belongs to.
    pub session_id: Box<str>,
    /// The publishing process's session epoch: it increments with every
    /// new session (READY) of the shard.
    pub session_epoch: u64,
    /// The dispatch's sequence number in its session.
    pub seq: u64,
    /// The partition that orders the event (see [`partition`]).
    pub partition: u32,
    /// The event name (`t`), such as `MESSAGE_CREATE`.
    pub t: Box<str>,
    /// The whole gateway frame, as the shard received it (decompressed).
    pub raw: Bytes,
    /// A W3C `traceparent` to continue the publisher's trace, if any.
    pub traceparent: Option<Box<str>>,
    /// When the shard received the frame (the publisher's wall clock).
    pub received_at: Wall,
    /// How often the source has delivered this envelope before, as far as
    /// the source knows; 0 on the first delivery. Set by the consuming
    /// source and not part of the encoded envelope.
    pub attempt: u32,
}

impl EventEnvelope {
    /// An envelope for the dispatch frame `raw` named `t`, with sequence
    /// number `seq` of session `session_id` (epoch `session_epoch`) on
    /// `shard`, in `partition`, received at `received_at`. No trace context
    /// and no earlier attempts.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        shard: u32,
        session_id: impl Into<Box<str>>,
        session_epoch: u64,
        seq: u64,
        partition: u32,
        t: impl Into<Box<str>>,
        raw: Bytes,
        received_at: Wall,
    ) -> Self {
        Self {
            shard,
            session_id: session_id.into(),
            session_epoch,
            seq,
            partition,
            t: t.into(),
            raw,
            traceparent: None,
            received_at,
            attempt: 0,
        }
    }
}

/// An event a broker set aside: one whose handling did not finish too often,
/// or one in a format the consumer could not read.
///
/// `RedisBroker` and [`LogBroker`](log::LogBroker) list them with
/// `quarantined`; `replay` publishes one again once its cause is fixed, and
/// `discard` gives it up. Both take its [`partition`](Self::partition) and
/// [`id`](Self::id).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct QuarantinedEvent {
    /// The partition the event belongs to.
    pub partition: u32,
    /// Its ID in the quarantine of the partition: the stream entry ID on
    /// Redis, the offset in a log.
    pub id: Box<str>,
    /// How often it was handed to a worker; `None` for a log broker, which
    /// does not keep it.
    pub attempts: Option<u32>,
    /// The event, or why it cannot be read with the broker's keys and this
    /// release.
    pub event: Result<EventEnvelope, DecodeError>,
}

impl QuarantinedEvent {
    /// The quarantined `event` with its place; for brokers.
    pub fn new(
        partition: u32,
        id: impl Into<Box<str>>,
        attempts: Option<u32>,
        event: Result<EventEnvelope, DecodeError>,
    ) -> Self {
        Self {
            partition,
            id: id.into(),
            attempts,
            event,
        }
    }
}

impl fmt::Debug for EventEnvelope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The frame is user content; its size is enough here.
        f.debug_struct("EventEnvelope")
            .field("shard", &self.shard)
            .field("session_epoch", &self.session_epoch)
            .field("seq", &self.seq)
            .field("partition", &self.partition)
            .field("t", &self.t)
            .field("bytes", &self.raw.len())
            .field("attempt", &self.attempt)
            .finish_non_exhaustive()
    }
}

/// An envelope handed to the pipeline, with the token that acknowledges it.
#[derive(Debug)]
#[non_exhaustive]
pub struct Delivery {
    /// The event.
    pub envelope: EventEnvelope,
    /// Acknowledges the event to its source when dropped; see
    /// [`SeqToken::external`]. Dropping it
    /// [unfinished](SeqToken::leave_unfinished) leaves the event for the
    /// source to deliver again.
    pub token: SeqToken,
}

impl Delivery {
    /// `envelope` with `token`.
    pub fn new(envelope: EventEnvelope, token: SeqToken) -> Self {
        Self { envelope, token }
    }

    /// Drops the delivery without acknowledging it: the source delivers
    /// the event again (to this or another consumer).
    pub fn leave_unfinished(self) {
        self.token.leave_unfinished();
    }
}

/// Why an [`EventSource`] stopped for good.
#[derive(Debug)]
pub struct SourceError {
    message: String,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl SourceError {
    /// An error with `message`, which says what went wrong and what to do.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            source: None,
        }
    }

    /// Attaches the underlying error.
    #[must_use]
    pub fn with_source(mut self, source: impl std::error::Error + Send + Sync + 'static) -> Self {
        self.source = Some(Box::new(source));
        self
    }
}

/// The error of a source that a failure of its log or store stopped; see
/// [`is_passing`].
impl From<StoreError> for SourceError {
    fn from(error: StoreError) -> Self {
        Self::new(format!("the broker cannot be used: {error}")).with_source(error)
    }
}

/// Whether a source goes on after `error` of its log or store, by trying
/// again, instead of stopping with it.
///
/// A backend that cannot be reached comes back, and after a lost conditional
/// write the next round reads again. Everything else stays as it is until
/// somebody changes a setting or repairs the data: a source that kept trying
/// would look as if it ran while it handles nothing.
pub fn is_passing(error: &StoreError) -> bool {
    matches!(
        error.kind(),
        StoreErrorKind::Unavailable | StoreErrorKind::Conflict
    )
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for SourceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

/// Where an [`EventSource`] puts its deliveries. Cheap to clone.
#[derive(Clone, Debug)]
pub struct Deliveries {
    sender: mpsc::Sender<Delivery>,
}

impl Deliveries {
    /// A channel with room for `slots` deliveries (at least 1) and its
    /// receiving end, for [`router::run`] or a consumer of your own.
    pub fn channel(slots: usize) -> (Self, mpsc::Receiver<Delivery>) {
        let (sender, receiver) = mpsc::channel(slots.max(1));
        (Self { sender }, receiver)
    }

    /// Hands `delivery` to the pipeline, waiting while it is full (the
    /// source then reads no further).
    ///
    /// # Errors
    ///
    /// The delivery back when the pipeline has stopped; it has not been
    /// acknowledged, so drop it with
    /// [`leave_unfinished`](Delivery::leave_unfinished) and stop.
    // The delivery comes back as it was sent, so the caller can leave it
    // unfinished; the error only happens once, at shutdown, so its size
    // does not matter.
    #[allow(clippy::result_large_err)]
    pub async fn send(&self, delivery: Delivery) -> Result<(), Delivery> {
        self.sender.send(delivery).await.map_err(|error| error.0)
    }

    /// Waits for room for one delivery and returns the slot; `None` when
    /// the pipeline has stopped.
    ///
    /// Unlike [`send`](Self::send), this can be abandoned while it waits
    /// without dropping a delivery, and with it an acknowledging token
    /// (which would mark an event as handled that never reached a
    /// handler). A source that must stop handing out events at once, for
    /// example because it is giving a partition up, races the reservation
    /// against its stop signal (a `tokio::select!` that drops the
    /// reservation when the signal comes first) and builds the delivery
    /// and its token only once it holds a slot; the slot's
    /// [`send`](mpsc::Permit::send) then hands the delivery over without
    /// waiting. Dropping a slot unused gives the room back.
    ///
    /// Waiting for a slot reserves room in order: callers are served in
    /// the order they started waiting.
    pub async fn reserve(&self) -> Option<mpsc::Permit<'_, Delivery>> {
        self.sender.reserve().await.ok()
    }

    /// Whether the pipeline has stopped taking deliveries.
    pub fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }
}

/// A source of dispatch events other than the process's own shards, such
/// as a broker that a gateway process publishes to.
///
/// [`run`](Self::run) delivers events until `cancel` fires or the source
/// fails for good. A source that loses its connection reconnects by itself;
/// it returns an error only when retrying cannot help (for example the
/// configuration is wrong); [`is_passing`] tells the two apart.
///
/// # Contract
///
/// - Each [`Delivery`] carries a [`SeqToken::external`] that acknowledges
///   the event to the source when dropped. Until then the source must not
///   consider it done; if the consumer goes away without dropping it (a
///   crash), the event must be delivered again, possibly to another
///   consumer.
/// - Events of one [partition] are delivered in the order they
///   were published, and two consumers never receive the same partition at
///   the same time while both are healthy. Delivery is at least once:
///   after a failure an event may arrive twice, and a source should drop
///   repeats it can recognize.
/// - When `cancel` fires, the source stops reading and returns; deliveries
///   it read but could not hand over are dropped
///   [unfinished](Delivery::leave_unfinished).
pub trait EventSource: Send + 'static {
    /// Delivers events into `deliveries` until `cancel` fires.
    ///
    /// # Errors
    ///
    /// [`SourceError`] when the source cannot continue.
    fn run(
        self: Box<Self>,
        deliveries: Deliveries,
        cancel: Cancellation,
    ) -> BoxFuture<'static, Result<(), SourceError>>;

    /// Where the consumer's gateway commands go, if the source can carry
    /// them back to the process that runs the shards (see [`command`]).
    /// Called once per run, before [`run`](Self::run). The default carries
    /// none: commands then fail as if no shard were running.
    fn commands(&self) -> Option<Arc<dyn command::CommandSink>> {
        None
    }

    /// Gives the source the consumer's cache (feature `cache`), called
    /// once per run, before [`run`](Self::run), when the consumer has one.
    /// A partitioned source uses it to warm the cache with the guilds of a
    /// partition it takes over and to drop those of a partition it gives
    /// up (see [`PartitionHooks`]). The default ignores it.
    #[cfg(feature = "cache")]
    fn cache(&mut self, cache: Arc<rda_cache::Cache>) {
        let _ = cache;
    }
}

/// What a partitioned [`EventSource`] calls when the partitions it reads
/// change, so the consumer's state follows them.
///
/// A source that takes over a partition calls
/// [`acquired`](Self::acquired) and waits for it before it hands over any
/// event of that partition; one that stops reading a partition calls
/// [`released`](Self::released) once the partition's events in flight
/// are done (or abandoned). A worker's cache uses them to load the
/// partition's guilds from a snapshot of the publishing process, and to
/// drop them again.
pub trait PartitionHooks: Send + Sync + 'static {
    /// The source holds `partition` of `partitions` now and reads it once
    /// the returned future completes. Keep it bounded: the partition's
    /// events wait for it.
    fn acquired(&self, partition: u32, partitions: u32) -> BoxFuture<'static, ()>;

    /// The source no longer reads `partition` of `partitions`.
    fn released(&self, partition: u32, partitions: u32);
}
