//! Poison events: events whose processing panicked twice.
//!
//! The processing task runs every event (parse and stages, such as the cache
//! apply) behind a panic boundary. If processing an event panics, the task
//! tries it once more, since the cause may have been transient. If it panics
//! again, the event is *quarantined*: it is not dispatched, a
//! [`QuarantineRecord`] goes into the shard's [`QuarantineLog`], and the
//! dispatcher gets a [`Lifecycle::Quarantined`](crate::dispatch::Lifecycle)
//! notice in its place, which carries the event's sequence number, so the
//! watermark moves past it once the notice is handled. A poison event
//! therefore costs at most two attempts and never stops the shard.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use rda_model::gateway::EventKind;

/// How many records a [`QuarantineLog`] keeps by default; older ones are
/// dropped and counted.
pub const DEFAULT_QUARANTINE_CAPACITY: usize = 256;

/// One quarantined event.
///
/// It holds only identifiers, never the payload or the panic message: those
/// may contain message content or other user data.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct QuarantineRecord {
    /// The shard that received the event.
    pub shard: u32,
    /// The session epoch and sequence number of the event, if it had one.
    pub position: Option<(u64, u64)>,
    /// The event's type, if RDA knows it.
    pub kind: Option<EventKind>,
}

/// A bounded log of [quarantined](self) events, shared by the processing
/// tasks it is given to.
#[derive(Debug)]
pub struct QuarantineLog {
    records: Mutex<VecDeque<QuarantineRecord>>,
    capacity: usize,
    total: AtomicU64,
    dropped: AtomicU64,
}

impl Default for QuarantineLog {
    fn default() -> Self {
        Self::new(DEFAULT_QUARANTINE_CAPACITY)
    }
}

impl QuarantineLog {
    /// A log that keeps the newest `capacity` records (at least one).
    pub fn new(capacity: usize) -> Self {
        Self {
            records: Mutex::new(VecDeque::new()),
            capacity: capacity.max(1),
            total: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }
    }

    /// Adds `record`, dropping the oldest record if the log is full.
    pub(crate) fn push(&self, record: QuarantineRecord) {
        self.total.fetch_add(1, Ordering::Relaxed);
        let mut records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        if records.len() == self.capacity {
            records.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        records.push_back(record);
    }

    /// The kept records, oldest first.
    pub fn records(&self) -> Vec<QuarantineRecord> {
        let records = self.records.lock().unwrap_or_else(PoisonError::into_inner);
        records.iter().copied().collect()
    }

    /// How many events were quarantined, including records since dropped.
    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    /// How many records were dropped because the log was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_log_drops_its_oldest_record_and_counts_it() {
        let log = QuarantineLog::new(2);
        for seq in 1..=3 {
            log.push(QuarantineRecord {
                shard: 0,
                position: Some((1, seq)),
                kind: None,
            });
        }
        let kept: Vec<_> = log.records().iter().map(|r| r.position).collect();
        assert_eq!(kept, [Some((1, 2)), Some((1, 3))]);
        assert_eq!((log.total(), log.dropped()), (3, 1));
    }
}
