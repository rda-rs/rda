//! Looking after the events a [`LogBroker`] set aside.
//!
//! A log is append-only, so nothing is taken out of the quarantine log.
//! What was replayed or discarded is remembered in the store instead, per
//! partition and in the form of a consumer group's progress: every offset
//! below `next`, and those listed above it.

use std::time::Duration;

use rda_store::{Expect, StoreError};
use tokio::task::JoinSet;

use super::record::Commit;
use super::{Append, LogBroker, LogEntry, Topic};
use crate::source::{QuarantinedEvent, codec};

/// Partitions looked at together.
const AT_ONCE: u32 = 32;
/// Records read in one go.
const BATCH: usize = 64;
/// How long to wait for the first record of a log that cannot tell whether
/// it holds one: opening it can take a few round trips.
const FIRST_WAIT: Duration = Duration::from_secs(3);
/// How long to wait for the records after those.
const WAIT: Duration = Duration::from_secs(1);

impl LogBroker {
    /// The events in quarantine that were neither [replayed](Self::replay)
    /// nor [discarded](Self::discard), at most `limit` of them, ordered by
    /// partition and then by age. The log's retention removes the oldest
    /// ones at some point.
    ///
    /// Looks at every partition, which can take a few seconds with many
    /// partitions: for a tool or an admin command, not for every event. A
    /// log that sends nothing for three seconds counts as empty, as Kafka
    /// and NATS do not say that a partition holds nothing.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the log or the store fails.
    pub async fn quarantined(&self, limit: usize) -> Result<Vec<QuarantinedEvent>, StoreError> {
        let mut found = Vec::new();
        let mut start = 0;
        while start < self.partitions && found.len() < limit {
            let end = start.saturating_add(AT_ONCE).min(self.partitions);
            let mut reads = JoinSet::new();
            for partition in start..end {
                let broker = self.clone();
                reads.spawn(async move {
                    let entries = broker.set_aside(partition, limit).await;
                    (partition, entries)
                });
            }
            let mut lists = Vec::new();
            while let Some(read) = reads.join_next().await {
                let (partition, entries) = read.map_err(|error| {
                    StoreError::unavailable("reading a quarantine partition did not finish")
                        .with_source(error)
                })?;
                lists.push((partition, entries?));
            }
            lists.sort_unstable_by_key(|(partition, _)| *partition);
            for (partition, entries) in lists {
                found.extend(entries.into_iter().map(|entry| {
                    let event = codec::decode(&entry.data, self.keys.as_ref());
                    QuarantinedEvent::new(partition, entry.offset.to_string(), None, event)
                }));
            }
            start = end;
        }
        found.truncate(limit);
        Ok(found)
    }

    /// Publishes the quarantined event `id` of `partition` again, for the
    /// workers to handle like a new one, and takes it off the
    /// [list](Self::quarantined). `false` when the list holds no such event.
    ///
    /// Every consumer group gets the event again, also one that handled it.
    /// It takes its place after the events published since, so a worker's
    /// cache shows the state it carries until the next event of that kind.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the log or the store fails. The event may have
    /// been published already and still be on the list; replaying it once
    /// more is harmless within the workers' window for repeats.
    pub async fn replay(&self, partition: u32, id: &str) -> Result<bool, StoreError> {
        let Some(entry) = self.set_aside_at(partition, id).await? else {
            return Ok(false);
        };
        let id = format!("replay:{partition}:{}", entry.offset);
        let record = [Append::new(partition, Some(&id), &entry.data)
            .with_traceparent(entry.traceparent.as_deref())];
        self.log.append(Topic::Events, &record).await?;
        self.settle(partition, entry.offset).await
    }

    /// Takes the quarantined event `id` of `partition` off the
    /// [list](Self::quarantined) without handling it. `false` when the list
    /// holds no such event. The record itself stays in the log until the
    /// log's retention removes it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the log or the store fails.
    pub async fn discard(&self, partition: u32, id: &str) -> Result<bool, StoreError> {
        match self.set_aside_at(partition, id).await? {
            Some(entry) => self.settle(partition, entry.offset).await,
            None => Ok(false),
        }
    }

    /// The records of `partition` that are still set aside.
    async fn set_aside(&self, partition: u32, limit: usize) -> Result<Vec<LogEntry>, StoreError> {
        let (settled, _) = self.settled(partition).await?;
        let next = self.log.next_offset(Topic::Quarantine, partition).await?;
        if next.is_some_and(|next| next <= settled.next) {
            return Ok(Vec::new());
        }
        let from = Some(settled.next);
        let mut reader = self.log.open(Topic::Quarantine, partition, from).await?;
        let mut found = Vec::new();
        let mut wait = FIRST_WAIT;
        while found.len() < limit {
            let read = tokio::select! {
                read = reader.next(BATCH) => read?,
                () = self.clock.sleep(wait) => break,
            };
            wait = WAIT;
            let last = read.last().map(|entry| entry.offset);
            found.extend(
                read.into_iter()
                    .filter(|entry| settled.above.binary_search(&entry.offset).is_err()),
            );
            if let (Some(last), Some(next)) = (last, next)
                && last.saturating_add(1) >= next
            {
                break;
            }
        }
        found.truncate(limit);
        Ok(found)
    }

    /// The record `id` of `partition`, if it is still set aside.
    async fn set_aside_at(&self, partition: u32, id: &str) -> Result<Option<LogEntry>, StoreError> {
        let Ok(offset) = id.parse::<u64>() else {
            return Ok(None);
        };
        if partition >= self.partitions {
            return Ok(None);
        }
        let (settled, _) = self.settled(partition).await?;
        if offset < settled.next || settled.above.binary_search(&offset).is_ok() {
            return Ok(None);
        }
        let next = self.log.next_offset(Topic::Quarantine, partition).await?;
        if next.is_some_and(|next| next <= offset) {
            return Ok(None);
        }
        let from = Some(offset);
        let mut reader = self.log.open(Topic::Quarantine, partition, from).await?;
        let read = tokio::select! {
            read = reader.next(1) => read?,
            () = self.clock.sleep(FIRST_WAIT) => Vec::new(),
        };
        Ok(read.into_iter().find(|entry| entry.offset == offset))
    }

    /// Records that `offset` of `partition` is no longer set aside; `false`
    /// when it was not any more.
    async fn settle(&self, partition: u32, offset: u64) -> Result<bool, StoreError> {
        let key = self.settled_key(partition);
        loop {
            let (mut settled, version) = self.settled(partition).await?;
            if offset < settled.next {
                return Ok(false);
            }
            let Err(place) = settled.above.binary_search(&offset) else {
                return Ok(false);
            };
            settled.above.insert(place, offset);
            self.compact(partition, &mut settled).await?;
            let expect = version.map_or(Expect::Absent, Expect::Version);
            match self.kv.put(&key, settled.encode(), None, expect).await {
                Ok(_) => return Ok(true),
                Err(error) if error.is_conflict() => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Moves `next` past the settled records it has reached, so the list
    /// above it stays short.
    async fn compact(&self, partition: u32, settled: &mut Commit) -> Result<(), StoreError> {
        let from = Some(settled.next);
        let mut reader = self.log.open(Topic::Quarantine, partition, from).await?;
        while !settled.above.is_empty() {
            let read = tokio::select! {
                read = reader.next(BATCH) => read?,
                () = self.clock.sleep(WAIT) => return Ok(()),
            };
            for entry in read {
                // Records below the first one the log still holds are gone.
                settled.above.retain(|&offset| offset >= entry.offset);
                settled.next = entry.offset;
                if settled.above.first() != Some(&entry.offset) {
                    return Ok(());
                }
                settled.above.remove(0);
                settled.next = entry.offset + 1;
                if settled.above.is_empty() {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// What was settled in `partition`, and the version of the record.
    async fn settled(&self, partition: u32) -> Result<(Commit, Option<u64>), StoreError> {
        let Some(entry) = self.kv.get(&self.settled_key(partition)).await? else {
            return Ok((Commit::default(), None));
        };
        let settled = Commit::decode(&entry.value)
            .ok_or_else(|| StoreError::corrupt("a broker quarantine record does not decode"))?;
        // The log was deleted and counts from the beginning again.
        let next = self.log.next_offset(Topic::Quarantine, partition).await?;
        if next.is_some_and(|next| next < settled.next) {
            return Ok((Commit::default(), Some(entry.version)));
        }
        Ok((settled, Some(entry.version)))
    }

    fn settled_key(&self, partition: u32) -> String {
        self.key(&format!("quarantine.settled.{partition}"))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use bytes::Bytes;
    use rda_base::time::Wall;
    use rda_rt::tokio::RealClock;
    use rda_store::Memory;

    use super::*;
    use crate::source::log::{MemoryLog, PartitionLog as _};
    use crate::source::{DecodeError, EventEnvelope};

    fn event(seq: u64, partition: u32) -> Vec<u8> {
        let raw = Bytes::from_static(b"{}");
        let envelope = EventEnvelope::new(0, "s", 1, seq, partition, "X", raw, Wall::UNIX_EPOCH);
        codec::encode(&envelope, None)
    }

    async fn ids(broker: &LogBroker) -> Vec<(u32, String)> {
        let events = broker.quarantined(100).await.unwrap();
        events
            .iter()
            .map(|event| (event.partition, event.id.to_string()))
            .collect()
    }

    #[tokio::test]
    async fn set_aside_events_are_listed_replayed_and_discarded() {
        let log = MemoryLog::new();
        let store = Arc::new(Memory::new(Arc::new(RealClock::new())));
        let broker =
            LogBroker::new(Arc::new(log.clone()), store.clone(), store.clone()).partitions(4);
        assert!(broker.quarantined(10).await.unwrap().is_empty());

        let (first, second, other) = (event(1, 1), event(2, 1), event(3, 3));
        let records = [
            Append::new(1, None, &first),
            Append::new(1, None, &second),
            Append::new(3, None, &other),
            Append::new(3, None, b"\x63"),
        ];
        log.append(Topic::Quarantine, &records).await.unwrap();

        let listed = broker.quarantined(100).await.unwrap();
        assert_eq!(listed.len(), 4);
        assert_eq!(listed[0].event.as_ref().unwrap().seq, 1);
        assert_eq!(listed[2].partition, 3);
        assert_eq!(listed[3].event, Err(DecodeError::Version(0x63)));
        assert_eq!(broker.quarantined(3).await.unwrap().len(), 3);

        // Out of order: the second first.
        assert!(broker.replay(1, "1").await.unwrap());
        assert!(!broker.replay(1, "1").await.unwrap(), "only once");
        assert_eq!(log.len(Topic::Events, 1), 1);
        assert!(broker.discard(3, "2").await.unwrap());
        assert_eq!(
            ids(&broker).await,
            [(1, "0".to_owned()), (3, "3".to_owned())]
        );
        assert!(broker.discard(1, "0").await.unwrap());
        assert_eq!(broker.settled(1).await.unwrap().0.next, 2);
        assert!(broker.settled(1).await.unwrap().0.above.is_empty());

        for (partition, id) in [(1, "x"), (1, "0"), (2, "0"), (3, "99"), (9, "0")] {
            assert!(!broker.discard(partition, id).await.unwrap(), "{id}");
        }
        assert_eq!(ids(&broker).await, [(3, "3".to_owned())]);
    }
}
