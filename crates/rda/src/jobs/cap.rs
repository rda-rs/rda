//! The global concurrency limit of a queue: slot leases in the store.
//!
//! A queue limited to `n` running jobs has `n` slot keys
//! (`rda:jobs:limit:<queue>:<i>`) in the store's [`LeaseStore`]. A worker
//! holds one slot for every job it runs from the queue, taken before it
//! claims and given back when the job ends, so all processes together run
//! at most `n`. The slots are renewed with the job claims; a slot whose
//! worker died lapses with its lease. A slot the worker could not renew
//! in time (see [`Hold`]) is given up before it can lapse, and the worker
//! stops a job for it.

use std::future::Future;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use rda_base::time::Clock;
use rda_store::{Hold, LeaseStore, Renewal, StoreError};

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
    clock: Arc<dyn Clock>,
    /// The key of slot `i` is `prefix` followed by `i`.
    prefix: String,
    limit: u32,
    owner: String,
    held: Vec<Hold>,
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
            if self.held.iter().any(|held| *held.lease().key == *key) {
                continue;
            }
            let asked = self.clock.boot();
            if let Some(lease) = self.leases.acquire(&key, &self.owner, ttl).await? {
                self.held.push(Hold::new(lease, asked, ttl));
            }
        }
        Ok(())
    }

    /// Gives back slots until the worker holds at most `keep`.
    pub(crate) async fn trim(&mut self, keep: usize) {
        while self.held.len() > keep {
            let Some(held) = self.held.pop() else {
                break;
            };
            if let Err(error) = self.leases.release(held.lease()).await {
                // It lapses with its lease.
                tracing::warn!(slot = %held.lease().key, %error, "could not give back a queue slot");
            }
        }
    }

    /// Renews the held slots, with a time to live of `ttl`.
    ///
    /// A slot that was lost (another worker took it after its lease
    /// lapsed) is dropped. So is one that could not be renewed until its
    /// [fence](Hold::fence_at): it may lapse before the next try, and
    /// another worker could then take it. Each renewal is bounded on the
    /// clock by its slot's fence, so a store call that never answers (a
    /// stalled connection) counts as a failed renewal at the fence instead
    /// of blocking the worker. The slots are renewed in the order of their
    /// fences, so a hanging call cannot carry another slot past an earlier
    /// fence either.
    ///
    /// After a slot was dropped the worker may run more jobs than it holds
    /// slots; the caller stops the extra jobs.
    pub(crate) async fn renew(&mut self, ttl: Duration) {
        let mut held = std::mem::take(&mut self.held);
        held.sort_by_key(Hold::fence_at);
        let mut kept = Vec::with_capacity(held.len());
        for mut hold in held {
            let asked = self.clock.boot();
            // Biased towards the store, so an answer that is ready when the
            // fence has already passed still counts.
            // A hand-written race rather than `tokio::select!`: this module is
            // also built for wasm32, where there is no tokio.
            let answer = {
                let mut renewal = std::pin::pin!(self.leases.renew(hold.lease(), ttl));
                let mut fence_passed = std::pin::pin!(hold.fenced(&*self.clock));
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
            let renewal = hold.renewed(asked, ttl, answer);
            let slot = &hold.lease().key;
            match renewal {
                Renewal::Held => kept.push(hold),
                Renewal::Lost(_) => {
                    tracing::warn!(%slot, "lost a queue slot to another worker; giving it up");
                }
                Renewal::Failed(error) if hold.is_live(self.clock.boot()) => {
                    tracing::warn!(%slot, %error, "could not renew a queue slot");
                    kept.push(hold);
                }
                Renewal::Failed(error) => {
                    let unrenewed = self.clock.boot().saturating_duration_since(hold.asked());
                    tracing::warn!(%slot, %error, ?unrenewed, "could not renew a queue slot for too long; giving it up before its lease lapses and another worker takes it");
                }
            }
        }
        self.held = kept;
    }
}

#[cfg(test)]
mod tests {
    use rda_base::time::{Wall, secs};
    use rda_rt::test::TestClock;
    use rda_store::Memory;
    use rda_store::conformance::{FlakyLeases, LeaseAnswer, LeaseCall};

    use super::*;

    const TTL: Duration = Duration::from_secs(30);

    #[tokio::test(start_paused = true)]
    async fn a_suspend_uses_up_the_time_of_a_slot() {
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let shared: Arc<dyn Clock> = Arc::new(clock.clone());
        let memory = Arc::new(Memory::new(Arc::clone(&shared)));
        let leases = Arc::new(FlakyLeases::new(memory, Arc::clone(&shared)));
        let mut slots = Slots::new(leases.clone(), shared, "default", 4, "me");
        slots.take(2, 0, TTL).await.unwrap();
        assert_eq!(slots.held(), 2);
        clock.advance(secs(10)).await;
        slots.renew(TTL).await;
        assert_eq!(slots.held(), 2);

        leases.answer(LeaseCall::Renew, LeaseAnswer::Unavailable);
        clock.advance(secs(10)).await;
        slots.renew(TTL).await;
        assert_eq!(slots.held(), 2, "there is time for another try");
        clock.suspend(secs(8));
        slots.renew(TTL).await;
        assert_eq!(slots.held(), 0, "18 of 30 s passed since the last one");
    }
}
