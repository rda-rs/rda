//! A broker over any partitioned, append-only log: NATS JetStream, Kafka,
//! or the in-process [`MemoryLog`].
//!
//! A log keeps records per partition in the order they were appended and
//! gives each an offset that grows within its partition. That is all the
//! broker needs from it; everything else (partition ownership, progress,
//! redelivery, quarantine, commands) is built here on the
//! [`rda-store`](rda_store) traits, so every log backend behaves the same:
//!
//! - [`PartitionLog`] is what a backend implements: append records to a
//!   partition, and read a partition from an offset.
//! - [`LogBroker`] is the publisher for the gateway process: it appends
//!   envelopes to the events log, carries worker commands over the commands
//!   log, and records the shard count and each shard's last presence in a
//!   [`Kv`](rda_store::Kv) store.
//! - [`LogConsumer`] is the [`EventSource`](super::EventSource) for
//!   workers. Partitions are leased through a
//!   [`LeaseStore`](rda_store::LeaseStore) and a consumer group's progress
//!   in each partition (the offset below which every event was handled) is
//!   committed to the `Kv` store, guarded by compare-and-set so an owner
//!   that lost its partition cannot overwrite the new owner's progress.
//!
//! # Mapping of the broker contract
//!
//! | Contract | How the log broker keeps it |
//! |---|---|
//! | Order per partition | One reader per held partition, delivering in offset order |
//! | One consumer per partition | Fenced lease per partition, self-fencing at 60% of the TTL; a partition moving away is released only after its reader stopped handing out events |
//! | Acknowledgement | A dropped token marks its offset done; the committed offset advances over the done prefix after each batch |
//! | Crash redelivery | The next owner reads from the committed offset; offsets done above it are skipped |
//! | Delivery count | The commit record holds how far events were handed out and how often the oldest unfinished one was |
//! | Quarantine | The oldest unfinished event, once handed out too often, is copied to the quarantine log and skipped; [`LogBroker::quarantined`] lists it and [`LogBroker::replay`] publishes it again |
//! | Repeats | The log's own deduplication by message ID when it has one (JetStream `Nats-Msg-Id`), plus a per-partition window of recent `(shard, session, seq)` keys |

mod broker;
mod consumer;
mod memory;
mod quarantine;
mod record;

pub use broker::{LogBroker, LogCommandReader, LogCommands};
pub use consumer::{LogConsumer, LogConsumerStats};
pub use memory::MemoryLog;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_store::StoreError;

/// The logs a [`LogBroker`] uses. A backend maps each to a stream, subject
/// space or topic of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Topic {
    /// Gateway events, one partition per broker partition.
    Events,
    /// Events set aside after failing too often, partitioned like
    /// [`Events`](Self::Events).
    Quarantine,
    /// Worker commands, one partition per shard.
    Commands,
}

impl Topic {
    /// A short lowercase name (`events`, `quarantine`, `commands`), for
    /// subject and topic names.
    pub fn name(self) -> &'static str {
        match self {
            Self::Events => "events",
            Self::Quarantine => "quarantine",
            Self::Commands => "commands",
        }
    }
}

/// One record to append.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Append<'a> {
    /// The partition to append to.
    pub partition: u32,
    /// An ID unique to this record's content, such as the event's shard,
    /// session and sequence number. A log that deduplicates by message ID
    /// stores a record with an ID it has seen recently only once; others
    /// ignore it.
    pub id: Option<&'a str>,
    /// The record's bytes.
    pub data: &'a [u8],
    /// The W3C `traceparent` of the event the record carries, if any. The
    /// record's bytes hold it already; a log that supports message headers
    /// also stores it in a `traceparent` header, so tools that read the
    /// log see the trace.
    pub traceparent: Option<&'a str>,
}

impl<'a> Append<'a> {
    /// `data` for `partition`, with the deduplication ID `id`.
    pub fn new(partition: u32, id: Option<&'a str>, data: &'a [u8]) -> Self {
        Self {
            partition,
            id,
            data,
            traceparent: None,
        }
    }

    /// The record, with the trace context `traceparent` (`None` for
    /// none).
    #[must_use]
    pub fn with_traceparent(mut self, traceparent: Option<&'a str>) -> Self {
        self.traceparent = traceparent;
        self
    }
}

/// A record read back from a log.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LogEntry {
    /// The record's offset in its partition.
    pub offset: u64,
    /// The record's bytes.
    pub data: Bytes,
    /// The record's `traceparent` header, for a log that stores
    /// [`Append::traceparent`] as a message header; `None` without one.
    ///
    /// The consumer takes the event's trace context from it when it is a
    /// valid W3C `traceparent`, and from the envelope's copy otherwise
    /// (an older publisher, a log without headers, or a value that does
    /// not parse). The value is passed on as read; the consumer checks
    /// it.
    pub traceparent: Option<String>,
}

impl LogEntry {
    /// The record `data` at `offset`, without a `traceparent` header.
    pub fn new(offset: u64, data: Bytes) -> Self {
        Self {
            offset,
            data,
            traceparent: None,
        }
    }

    /// The record, with the `traceparent` header the log read (`None`
    /// for none).
    #[must_use]
    pub fn with_traceparent(mut self, traceparent: Option<String>) -> Self {
        self.traceparent = traceparent;
        self
    }
}

/// A partitioned, append-only log: the part of a broker a backend
/// provides.
///
/// # Contract
///
/// - Offsets grow strictly within a partition of a topic, in append
///   order, and are never reused. They need not be dense (JetStream's
///   stream sequence is shared by all partitions of a stream).
/// - [`append`](Self::append) returns only once every record is stored
///   durably enough for the deployment, with the offset of each, in the
///   order given. A record whose [`id`](Append::id) the log recognizes as a
///   repeat returns the offset of the stored original.
/// - A reader returns records in offset order, starting at the first
///   record at or after the requested offset that the log still holds.
pub trait PartitionLog: Send + Sync + 'static {
    /// Appends `records` to `topic`.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when the log cannot be reached; some
    /// records may have been stored, so append them all again. With the kind
    /// `TooLarge`, the log never takes one of the records, because of its
    /// size: append them one at a time to find out which.
    fn append<'a>(
        &'a self,
        topic: Topic,
        records: &'a [Append<'a>],
    ) -> BoxFuture<'a, Result<Vec<u64>, StoreError>>;

    /// A reader of `partition` of `topic`, from the first record at or after
    /// offset `from`; with `None`, from the records appended after the
    /// reader was opened.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when the log cannot be reached.
    fn open(
        &self,
        topic: Topic,
        partition: u32,
        from: Option<u64>,
    ) -> BoxFuture<'_, Result<Box<dyn LogReader>, StoreError>>;

    /// An offset that every record appended to `partition` of `topic` from
    /// now on will reach or exceed, and that no record stored so far has
    /// reached; `None` (the default) when the log cannot tell.
    ///
    /// A saved position above it can only come from a log that was deleted
    /// or lost its data and started counting again. The broker then reads
    /// the partition from its beginning, instead of waiting until the new
    /// log has caught up with the old position.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when the log cannot be reached.
    fn next_offset(
        &self,
        topic: Topic,
        partition: u32,
    ) -> BoxFuture<'_, Result<Option<u64>, StoreError>> {
        let _ = (topic, partition);
        Box::pin(std::future::ready(Ok(None)))
    }
}

/// Reads one partition of a log, in offset order; see
/// [`PartitionLog::open`].
pub trait LogReader: Send {
    /// The next records, at most `max` of them, waiting until there is at
    /// least one.
    ///
    /// The future must be cancel-safe: dropping it before it completes
    /// loses no record, and the next call returns the same records.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when the log cannot be reached; the
    /// caller opens a new reader.
    fn next(&mut self, max: usize) -> BoxFuture<'_, Result<Vec<LogEntry>, StoreError>>;
}
