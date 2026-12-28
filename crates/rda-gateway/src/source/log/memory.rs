//! [`MemoryLog`]: an in-process [`PartitionLog`].

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_store::StoreError;
use tokio::sync::Notify;

use super::{Append, LogEntry, LogReader, PartitionLog, Topic};

/// A [`PartitionLog`] in process memory, for tests and for running the
/// gateway and its workers in one process. Cheap to clone; clones share
/// the records.
///
/// Offsets come from one counter per topic, shared by its partitions, so
/// a partition's offsets have gaps, as JetStream's stream sequences do.
/// With [`dedup`](Self::dedup) it also drops records whose ID it saw
/// recently, as JetStream does with `Nats-Msg-Id`; without, it keeps every
/// record, as a Kafka topic without an idempotent producer does. Records
/// are never trimmed.
#[derive(Clone, Default)]
pub struct MemoryLog {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    appended: Notify,
}

#[derive(Default)]
struct State {
    partitions: BTreeMap<(Topic, u32), Vec<LogEntry>>,
    /// The next offset of each topic.
    next: HashMap<Topic, u64>,
    /// How many recent IDs to remember per topic; 0 turns deduplication
    /// off.
    window: usize,
    /// Recent IDs per topic with the offset they were stored at, oldest
    /// first.
    recent: HashMap<Topic, VecDeque<(Box<str>, u64)>>,
}

impl MemoryLog {
    /// An empty log without deduplication.
    pub fn new() -> Self {
        Self::default()
    }

    /// Remembers the IDs of the last `window` records of each topic and
    /// stores a record with one of them only once, returning the
    /// original's offset.
    #[must_use]
    pub fn dedup(self, window: usize) -> Self {
        self.state().window = window;
        self
    }

    /// Forgets every record and counts from 0 again, as a topic that was
    /// deleted and created again does. Readers that are open wait where they
    /// were.
    pub fn clear(&self) {
        let mut state = self.state();
        state.partitions.clear();
        state.next.clear();
        state.recent.clear();
    }

    /// How many records `partition` of `topic` holds.
    pub fn len(&self, topic: Topic, partition: u32) -> usize {
        self.state()
            .partitions
            .get(&(topic, partition))
            .map_or(0, Vec::len)
    }

    /// Whether `partition` of `topic` holds no record.
    pub fn is_empty(&self, topic: Topic, partition: u32) -> bool {
        self.len(topic, partition) == 0
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for MemoryLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state();
        f.debug_struct("MemoryLog")
            .field("partitions", &state.partitions.len())
            .field("dedup", &state.window)
            .finish()
    }
}

impl PartitionLog for MemoryLog {
    fn append<'a>(
        &'a self,
        topic: Topic,
        records: &'a [Append<'a>],
    ) -> BoxFuture<'a, Result<Vec<u64>, StoreError>> {
        let mut offsets = Vec::with_capacity(records.len());
        {
            let mut state = self.state();
            let state = &mut *state;
            for record in records {
                let repeat = record.id.and_then(|id| {
                    state
                        .recent
                        .get(&topic)?
                        .iter()
                        .find(|(seen, _)| &**seen == id)
                        .map(|&(_, offset)| offset)
                });
                if let Some(offset) = repeat {
                    offsets.push(offset);
                    continue;
                }
                let next = state.next.entry(topic).or_insert(0);
                let offset = *next;
                *next += 1;
                state
                    .partitions
                    .entry((topic, record.partition))
                    .or_default()
                    .push(
                        LogEntry::new(offset, Bytes::copy_from_slice(record.data))
                            .with_traceparent(record.traceparent.map(str::to_owned)),
                    );
                if let Some(id) = record.id
                    && state.window > 0
                {
                    let recent = state.recent.entry(topic).or_default();
                    recent.push_back((id.into(), offset));
                    while recent.len() > state.window {
                        recent.pop_front();
                    }
                }
                offsets.push(offset);
            }
        }
        self.inner.appended.notify_waiters();
        Box::pin(std::future::ready(Ok(offsets)))
    }

    fn open(
        &self,
        topic: Topic,
        partition: u32,
        from: Option<u64>,
    ) -> BoxFuture<'_, Result<Box<dyn LogReader>, StoreError>> {
        let position = from.unwrap_or_else(|| self.state().next.get(&topic).copied().unwrap_or(0));
        let reader = Reader {
            log: self.clone(),
            topic,
            partition,
            position,
        };
        Box::pin(std::future::ready(Ok(
            Box::new(reader) as Box<dyn LogReader>
        )))
    }

    fn next_offset(
        &self,
        topic: Topic,
        _partition: u32,
    ) -> BoxFuture<'_, Result<Option<u64>, StoreError>> {
        let next = self.state().next.get(&topic).copied().unwrap_or(0);
        Box::pin(std::future::ready(Ok(Some(next))))
    }
}

/// A reader of one partition of a [`MemoryLog`].
struct Reader {
    log: MemoryLog,
    topic: Topic,
    partition: u32,
    /// The lowest offset still to be returned.
    position: u64,
}

impl Reader {
    fn available(&self, max: usize) -> Vec<LogEntry> {
        let state = self.log.state();
        let Some(entries) = state.partitions.get(&(self.topic, self.partition)) else {
            return Vec::new();
        };
        let start = entries.partition_point(|entry| entry.offset < self.position);
        entries[start..].iter().take(max.max(1)).cloned().collect()
    }
}

impl LogReader for Reader {
    fn next(&mut self, max: usize) -> BoxFuture<'_, Result<Vec<LogEntry>, StoreError>> {
        Box::pin(async move {
            let inner = Arc::clone(&self.log.inner);
            loop {
                // Registered before looking, so an append in between wakes
                // it.
                let appended = inner.appended.notified();
                tokio::pin!(appended);
                appended.as_mut().enable();
                let found = self.available(max);
                if let Some(last) = found.last() {
                    // Only now: a cancelled call loses nothing.
                    self.position = last.offset + 1;
                    return Ok(found);
                }
                appended.await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn offsets_grow_per_topic_and_readers_follow_appends() {
        let log = MemoryLog::new().dedup(8);
        let offsets = log
            .append(
                Topic::Events,
                &[
                    Append::new(0, Some("a"), b"one"),
                    Append::new(1, Some("b"), b"two"),
                    Append::new(0, Some("a"), b"one again"),
                ],
            )
            .await
            .unwrap();
        assert_eq!(offsets, [0, 1, 0], "the repeat returns the original");
        assert_eq!(log.len(Topic::Events, 0), 1);

        let mut reader = log.open(Topic::Events, 0, Some(0)).await.unwrap();
        let read = reader.next(10).await.unwrap();
        assert_eq!(read, [LogEntry::new(0, Bytes::from_static(b"one"))]);
        let mut fresh = log.open(Topic::Events, 0, None).await.unwrap();
        let waiting = tokio::spawn(async move { fresh.next(10).await.unwrap() });
        tokio::task::yield_now().await;
        log.append(Topic::Events, &[Append::new(0, None, b"three")])
            .await
            .unwrap();
        let read = waiting.await.unwrap();
        assert_eq!(read, [LogEntry::new(2, Bytes::from_static(b"three"))]);
        assert_eq!(reader.next(10).await.unwrap(), read);
    }

    #[tokio::test]
    async fn without_dedup_every_record_is_kept() {
        let log = MemoryLog::new();
        let records = [
            Append::new(0, Some("a"), b"x"),
            Append::new(0, Some("a"), b"x"),
        ];
        let offsets = log.append(Topic::Commands, &records).await.unwrap();
        assert_eq!(offsets, [0, 1]);
    }
}
