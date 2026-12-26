//! Looking after the events a [`RedisBroker`] set aside.

use rda_gateway::source::{QuarantinedEvent, codec};
use rda_store::StoreError;
use redis::Value;

use super::consumer::{StreamEntry, entries};
use super::{EntryId, FIELD, RedisBroker, TRACEPARENT};
use crate::unavailable;

/// Partitions looked at in one round trip.
const AT_ONCE: usize = 64;

impl RedisBroker {
    /// The events in quarantine, at most `limit` of them, ordered by
    /// partition and then by age: those a worker did not finish
    /// [too often](super::RedisConsumer::max_attempts), and those written in
    /// a format this release cannot read.
    ///
    /// Looks at every partition: for a tool or an admin command, not for
    /// every event.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached.
    pub async fn quarantined(&self, limit: usize) -> Result<Vec<QuarantinedEvent>, StoreError> {
        let mut found = Vec::new();
        for start in (0..self.partitions).step_by(AT_ONCE) {
            let left = limit - found.len();
            if left == 0 {
                break;
            }
            let end = (start + AT_ONCE as u32).min(self.partitions);
            let mut pipe = redis::pipe();
            for partition in start..end {
                pipe.cmd("XRANGE")
                    .arg(self.quarantine(partition))
                    .arg("-")
                    .arg("+")
                    .arg("COUNT")
                    .arg(left);
            }
            let lists: Vec<Value> = pipe
                .query_async(&mut self.store.connection())
                .await
                .map_err(unavailable)?;
            for (partition, list) in (start..end).zip(lists) {
                for entry in entries(list)? {
                    found.push(self.set_aside(partition, entry));
                }
            }
            found.truncate(limit);
        }
        Ok(found)
    }

    /// Publishes the quarantined event `id` of `partition` again, for the
    /// workers to handle like a new one, and removes it from the
    /// quarantine. `false` when the quarantine holds no such event.
    ///
    /// Every consumer group gets the event again, also one that handled it,
    /// unless that is within its
    /// [window for repeats](super::RedisConsumer::dedup_window). It takes
    /// its place after the events published since, so a worker's cache shows
    /// the state it carries until the next event of that kind.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached.
    pub async fn replay(&self, partition: u32, id: &str) -> Result<bool, StoreError> {
        let Some(entry) = self.set_aside_at(partition, id).await? else {
            return Ok(false);
        };
        let mut pipe = redis::pipe();
        pipe.atomic();
        pipe.cmd("XADD")
            .arg(self.stream(partition))
            .arg("MAXLEN")
            .arg("~")
            .arg(self.max_len)
            .arg("*")
            .arg(FIELD)
            .arg(entry.data.unwrap_or_default());
        if let Some(traceparent) = entry.traceparent {
            pipe.arg(TRACEPARENT).arg(traceparent);
        }
        pipe.ignore();
        pipe.cmd("XDEL")
            .arg(self.quarantine(partition))
            .arg(id)
            .ignore();
        pipe.query_async::<()>(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(true)
    }

    /// Removes the quarantined event `id` of `partition` for good, without
    /// handling it. `false` when the quarantine holds no such event.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached.
    pub async fn discard(&self, partition: u32, id: &str) -> Result<bool, StoreError> {
        if EntryId::parse(id).is_none() || partition >= self.partitions {
            return Ok(false);
        }
        let deleted: u64 = redis::cmd("XDEL")
            .arg(self.quarantine(partition))
            .arg(id)
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(deleted > 0)
    }

    async fn set_aside_at(
        &self,
        partition: u32,
        id: &str,
    ) -> Result<Option<StreamEntry>, StoreError> {
        if EntryId::parse(id).is_none() || partition >= self.partitions {
            return Ok(None);
        }
        let found: Value = redis::cmd("XRANGE")
            .arg(self.quarantine(partition))
            .arg(id)
            .arg(id)
            .query_async(&mut self.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(entries(found)?.into_iter().next())
    }

    fn set_aside(&self, partition: u32, entry: StreamEntry) -> QuarantinedEvent {
        let data = entry.data.unwrap_or_default();
        let event = codec::decode(&data, self.keys.as_ref());
        QuarantinedEvent::new(partition, entry.id, entry.attempts, event)
    }
}
