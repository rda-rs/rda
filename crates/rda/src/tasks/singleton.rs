//! Singleton tasks: a task runs only in the process that holds its lease.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::time::{Boot, Clock, ClockEpoch};
use rda_rt::tokio::Cancellation;
use rda_store::{Lease, LeaseStore};

use super::Entry;
use super::ctx::TaskCtx;
use super::runner::{Common, jitter, schedule};

/// The share of the TTL after which a holder that could not renew stops
/// on its own: before the lease expires in the store and another process
/// can take it.
const SELF_FENCE: f64 = 0.6;

/// The lease key of task `name`.
pub(super) fn key(name: &str) -> String {
    format!("rda:task:{name}")
}

/// A lease this process holds, shared by the renewal loop and the runs'
/// contexts.
pub(crate) struct Held {
    leases: Arc<dyn LeaseStore>,
    clock: Arc<dyn Clock>,
    ttl: Duration,
    state: Mutex<Renewed>,
    /// Fires when the lease is lost or the runner stops.
    stop: Cancellation,
    lost: AtomicBool,
}

/// The lease as last renewed, and when (boot time, which counts a
/// suspend) and in which clock epoch.
struct Renewed {
    lease: Lease,
    at: Boot,
    epoch: ClockEpoch,
}

impl Held {
    fn new(
        lease: Lease,
        leases: Arc<dyn LeaseStore>,
        common: &Common,
        ttl: Duration,
        stop: Cancellation,
    ) -> Self {
        let clock = Arc::clone(&common.clock);
        let state = Renewed {
            lease,
            at: clock.boot(),
            epoch: clock.epoch(),
        };
        Self {
            leases,
            clock,
            ttl,
            state: Mutex::new(state),
            stop,
            lost: AtomicBool::new(false),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Renewed> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn fence(&self) -> u64 {
        self.state().lease.fence
    }

    pub(super) fn is_lost(&self) -> bool {
        self.lost.load(Ordering::Acquire)
    }

    /// Gives the lease up for the runs: they are told to stop.
    fn lose(&self, name: &str, why: &str) {
        if !self.lost.swap(true, Ordering::AcqRel) {
            tracing::warn!(task = %name, fence = self.fence(), "{why}; stopping the singleton task here");
        }
        self.stop.cancel();
    }

    /// How long ago the lease was last renewed, counting a suspend.
    fn since_renewal(&self) -> Duration {
        self.clock.boot().saturating_duration_since(self.state().at)
    }

    /// Whether the lease is still held, asking the store when the clock
    /// jumped since the last renewal or the lease is in its last third.
    pub(super) async fn check(&self) -> bool {
        if self.is_lost() {
            return false;
        }
        let (lease, epoch) = {
            let state = self.state();
            (state.lease.clone(), state.epoch)
        };
        let fresh = self.since_renewal() < self.ttl * 2 / 3;
        if fresh && epoch == self.clock.epoch() {
            return true;
        }
        if self.since_renewal().as_secs_f64() >= self.ttl.as_secs_f64() * SELF_FENCE {
            self.lose(&lease.key, "the singleton lease was not renewed in time");
            return false;
        }
        match self.leases.current(&lease.key).await {
            Ok(Some(current)) if current.owner == lease.owner && current.fence == lease.fence => {
                self.state().epoch = self.clock.epoch();
                true
            }
            Ok(_) => {
                self.lose(&lease.key, "the singleton lease passed to another process");
                false
            }
            // The store cannot tell; the renewal loop decides.
            Err(error) => {
                tracing::warn!(key = %lease.key, %error, "could not check the singleton lease");
                true
            }
        }
    }

    /// Renews the lease every third of the TTL until it is lost; never
    /// returns.
    async fn keep(&self, name: &str) {
        let mut jumps = self.clock.subscribe_jumps();
        let fence_after = self.ttl.mul_f64(SELF_FENCE);
        let mut next = self.clock.mono() + self.ttl / 3;
        loop {
            if self.is_lost() {
                return std::future::pending().await;
            }
            tokio::select! {
                () = self.clock.sleep_until(next) => {}
                // A suspend may have used up the lease: check at once.
                Some(_) = jumps.next() => {}
            }
            // Stop on our own before the store lets another process in.
            let left = fence_after.saturating_sub(self.since_renewal());
            if left.is_zero() {
                self.lose(name, "the singleton lease was not renewed in time");
                continue;
            }
            let lease = self.state().lease.clone();
            let renewed = tokio::select! {
                renewed = self.leases.renew(&lease, self.ttl) => Some(renewed),
                () = self.clock.sleep(left) => None,
            };
            match renewed {
                Some(Ok(lease)) => {
                    let mut state = self.state();
                    *state = Renewed {
                        lease,
                        at: self.clock.boot(),
                        epoch: self.clock.epoch(),
                    };
                    next = self.clock.mono() + self.ttl / 3;
                }
                Some(Err(error)) if error.is_conflict() => {
                    self.lose(name, "another process holds the singleton lease");
                }
                Some(Err(error)) => {
                    tracing::warn!(task = %name, %error, "could not renew the singleton lease");
                    next = self.clock.mono() + Duration::from_secs(1).min(self.ttl / 6);
                }
                None => self.lose(name, "the singleton lease was not renewed in time"),
            }
        }
    }
}

/// Runs singleton task `entry`: takes its lease when it is free, runs the
/// task on its schedule while holding it, and gives it up when the runner
/// stops.
pub(super) async fn run(
    entry: Arc<Entry>,
    common: Common,
    stop: Cancellation,
    leases: Arc<dyn LeaseStore>,
    owner: Arc<str>,
) {
    let (clock, ttl, key) = (
        Arc::clone(&common.clock),
        entry.options.lease_ttl,
        key(&entry.name),
    );
    let mut attempt = 0u64;
    while !stop.is_cancelled() && !entry.control.is_finished() {
        match leases.acquire(&key, &owner, ttl).await {
            Ok(Some(lease)) => {
                tracing::info!(task = %entry.name, fence = lease.fence, "took the singleton lease");
                let held = Arc::new(Held::new(
                    lease,
                    Arc::clone(&leases),
                    &common,
                    ttl,
                    stop.child(),
                ));
                let make = |run, run_stop| {
                    TaskCtx::new(
                        Arc::clone(&entry.name),
                        run,
                        run_stop,
                        common.http.clone(),
                        common.states.clone(),
                        Some(Arc::clone(&held)),
                        Arc::clone(&common.clock),
                    )
                };
                tokio::select! {
                    () = schedule(&entry, &common, &held.stop, &make) => {}
                    () = held.keep(&entry.name) => {}
                }
                if !held.is_lost() {
                    let lease = held.state().lease.clone();
                    match leases.release(&lease).await {
                        Ok(()) => tracing::info!(task = %entry.name, "gave up the singleton lease"),
                        Err(error) => {
                            tracing::warn!(task = %entry.name, %error, "could not give up the singleton lease")
                        }
                    }
                }
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(task = %entry.name, %error, "could not take the singleton lease")
            }
        }
        // Try again every half TTL, with jitter so processes do not knock
        // in step.
        attempt += 1;
        let wait = ttl * 3 / 8 + jitter(ttl / 4, (&*owner, attempt));
        tokio::select! {
            () = stop.cancelled() => {}
            () = clock.sleep(wait) => {}
        }
    }
}
