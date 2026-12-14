//! The global concurrency limit of a queue: slot leases in the store.
//!
//! A queue limited to `n` running jobs has `n` slot keys
//! (`rda:jobs:limit:<queue>:<i>`) in the store's [`LeaseStore`]. A worker
//! holds one slot for every job it runs from the queue, taken before it
//! claims and given back when the job ends, so all processes together run
//! at most `n`. The slots are renewed with the job claims; a slot whose
//! worker died lapses with its lease.

use std::sync::Arc;
use std::time::Duration;

use rda_store::lease::Lease;
use rda_store::{LeaseStore, StoreError};

/// The highest global limit of a queue; larger values are clamped. A
/// worker that waits for a slot tries each slot key, so the limit is a
/// number of store calls.
pub const MAX_GLOBAL_LIMIT: u32 = 1024;

/// How long a worker that found every slot taken waits before trying
/// again (it tries at once when one of its own jobs ends).
pub(crate) const RETRY: Duration = Duration::from_secs(2);

/// The slots of one queue a worker holds.
pub(crate) struct Slots {
    leases: Arc<dyn LeaseStore>,
    /// The key of slot `i` is `prefix` followed by `i`.
    prefix: String,
    limit: u32,
    owner: String,
    held: Vec<Lease>,
}

impl Slots {
    pub(crate) fn new(leases: Arc<dyn LeaseStore>, queue: &str, limit: u32, owner: &str) -> Self {
        Self {
            leases,
            prefix: format!("{}:limit:{queue}:", super::QUEUE),
            limit: limit.clamp(1, MAX_GLOBAL_LIMIT),
            owner: owner.to_owned(),
            held: Vec::new(),
        }
    }

    /// How many slots the worker holds.
    pub(crate) fn held(&self) -> usize {
        self.held.len()
    }

    /// Takes free slots until the worker holds `wanted` (or every free
    /// one), starting the search at `start` so workers spread over the
    /// keys.
    ///
    /// # Errors
    ///
    /// The store's error; slots taken before it stay held.
    pub(crate) async fn take(
        &mut self,
        wanted: usize,
        start: u64,
        ttl: Duration,
    ) -> Result<(), StoreError> {
        let limit = u64::from(self.limit);
        for step in 0..limit {
            if self.held.len() >= wanted {
                break;
            }
            let key = format!("{}{}", self.prefix, (start + step) % limit);
            if self.held.iter().any(|lease| *lease.key == *key) {
                continue;
            }
            if let Some(lease) = self.leases.acquire(&key, &self.owner, ttl).await? {
                self.held.push(lease);
            }
        }
        Ok(())
    }

    /// Gives back slots until the worker holds at most `keep`.
    pub(crate) async fn trim(&mut self, keep: usize) {
        while self.held.len() > keep {
            let Some(lease) = self.held.pop() else { break };
            if let Err(error) = self.leases.release(&lease).await {
                // It lapses with its lease.
                tracing::warn!(slot = %lease.key, %error, "could not give back a queue slot");
            }
        }
    }

    /// Renews the held slots. A slot that was lost (the worker could not
    /// renew it in time and another took it) is dropped: until the worker's
    /// jobs end the queue may run one job more than its limit.
    pub(crate) async fn renew(&mut self, ttl: Duration) {
        let mut kept = Vec::with_capacity(self.held.len());
        for lease in std::mem::take(&mut self.held) {
            match self.leases.renew(&lease, ttl).await {
                Ok(renewed) => kept.push(renewed),
                Err(error) if error.is_conflict() => {
                    tracing::warn!(slot = %lease.key, "lost a queue slot; the queue may briefly run more jobs than its global limit");
                }
                Err(error) => {
                    tracing::warn!(slot = %lease.key, %error, "could not renew a queue slot");
                    kept.push(lease);
                }
            }
        }
        self.held = kept;
    }
}
