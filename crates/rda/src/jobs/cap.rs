//! The global concurrency limit of a queue: slot leases in the store.
//!
//! A queue limited to `n` running jobs has `n` slot keys
//! (`rda:jobs:limit:<queue>:<i>`) in the store's [`LeaseStore`]. A worker
//! holds one slot for every job it runs from the queue, taken before it
//! claims and given back when the job ends, so all processes together run
//! at most `n`. The slots are renewed with the job claims; a slot whose
//! worker died lapses with its lease. A slot the worker could not renew
//! for the same share of the lease as a job claim (its fence) is given
//! up before it can lapse, and the worker stops a job for it.

use std::future::Future;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_store::lease::Lease;
use rda_store::{LeaseStore, StoreError};

/// The highest global limit of a queue; larger values are clamped. A
/// worker that waits for a slot tries each slot key, so the limit is a
/// number of store calls.
pub const MAX_GLOBAL_LIMIT: u32 = 1024;

/// How long a worker that found every slot taken waits before trying
/// again (it tries at once when one of its own jobs ends).
pub(crate) const RETRY: Duration = Duration::from_secs(2);

/// A slot the worker holds.
struct Held {
    lease: Lease,
    /// When the request of the last successful take or renewal was sent:
    /// the lease lasts at least its time to live from then.
    renewed: Mono,
}

/// The slots of one queue a worker holds.
pub(crate) struct Slots {
    leases: Arc<dyn LeaseStore>,
    clock: Arc<dyn Clock>,
    /// The key of slot `i` is `prefix` followed by `i`.
    prefix: String,
    limit: u32,
    owner: String,
    held: Vec<Held>,
}

impl Slots {
    pub(crate) fn new(
        leases: Arc<dyn LeaseStore>,
        clock: Arc<dyn Clock>,
        queue: &str,
        limit: u32,
        owner: &str,
    ) -> Self {
        Self {
            leases,
            clock,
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
            if self.held.iter().any(|held| *held.lease.key == *key) {
                continue;
            }
            let sent = self.clock.mono();
            if let Some(lease) = self.leases.acquire(&key, &self.owner, ttl).await? {
                self.held.push(Held {
                    lease,
                    renewed: sent,
                });
            }
        }
        Ok(())
    }

    /// Gives back slots until the worker holds at most `keep`.
    pub(crate) async fn trim(&mut self, keep: usize) {
        while self.held.len() > keep {
            let Some(Held { lease, .. }) = self.held.pop() else {
                break;
            };
            if let Err(error) = self.leases.release(&lease).await {
                // It lapses with its lease.
                tracing::warn!(slot = %lease.key, %error, "could not give back a queue slot");
            }
        }
    }

    /// Renews the held slots, with a time to live of `ttl`.
    ///
    /// A slot that was lost (another worker took it after its lease
    /// lapsed) is dropped. So is one that could not be renewed for `fence`
    /// since its last renewal: it may lapse before the next try, and
    /// another worker could then take it. Each renewal is bounded on the
    /// clock by its slot's fence, so a store call that never answers (a
    /// stalled connection) counts as a failed renewal at the fence instead
    /// of blocking the worker. The slots are renewed in the order of their
    /// fences, so a hanging call cannot carry another slot past an earlier
    /// fence either.
    ///
    /// After a slot was dropped the worker may run more jobs than it holds
    /// slots; the caller stops the extra jobs.
    pub(crate) async fn renew(&mut self, ttl: Duration, fence: Duration) {
        let mut held = std::mem::take(&mut self.held);
        held.sort_by_key(|held| held.renewed);
        let mut kept = Vec::with_capacity(held.len());
        for Held { lease, renewed } in held {
            let sent = self.clock.mono();
            let deadline = renewed.saturating_add(fence);
            // Biased towards the store, so an answer that is ready when the
            // fence has already passed still counts.
            // A hand-written race rather than `tokio::select!`: this module is
            // also built for wasm32, where there is no tokio.
            let result = {
                let mut renewal = std::pin::pin!(self.leases.renew(&lease, ttl));
                let mut fence_passed = std::pin::pin!(self.clock.sleep_until(deadline));
                std::future::poll_fn(|cx| {
                    if let Poll::Ready(result) = renewal.as_mut().poll(cx) {
                        return Poll::Ready(result);
                    }
                    if fence_passed.as_mut().poll(cx).is_ready() {
                        return Poll::Ready(Err(StoreError::unavailable(
                            "the store did not answer a queue slot renewal in time",
                        )));
                    }
                    Poll::Pending
                })
                .await
            };
            match result {
                Ok(lease) => kept.push(Held {
                    lease,
                    renewed: sent,
                }),
                Err(error) if error.is_conflict() => {
                    tracing::warn!(slot = %lease.key, "lost a queue slot to another worker; giving it up");
                }
                Err(error) => {
                    let unrenewed = self.clock.mono().saturating_duration_since(renewed);
                    if unrenewed >= fence {
                        tracing::warn!(slot = %lease.key, %error, ?unrenewed, "could not renew a queue slot for too long; giving it up before its lease lapses and another worker takes it");
                    } else {
                        tracing::warn!(slot = %lease.key, %error, "could not renew a queue slot");
                        kept.push(Held { lease, renewed });
                    }
                }
            }
        }
        self.held = kept;
    }
}
