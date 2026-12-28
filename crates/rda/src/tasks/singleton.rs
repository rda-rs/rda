//! Singleton tasks: a task runs only in the process that holds its lease.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::time::{Clock, ClockEpoch};
use rda_rt::tokio::Cancellation;
use rda_store::{Hold, LeaseStore, Renewal};

use super::Entry;
use super::ctx::TaskCtx;
use super::runner::{Common, jitter, schedule};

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

/// The lease as last renewed, and in which clock epoch it was asked for.
struct Renewed {
    hold: Hold,
    epoch: ClockEpoch,
}

impl Held {
    fn new(
        state: Renewed,
        leases: Arc<dyn LeaseStore>,
        common: &Common,
        ttl: Duration,
        stop: Cancellation,
    ) -> Self {
        let clock = Arc::clone(&common.clock);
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
        self.state().hold.lease().fence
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

    /// Whether the lease is still held. One that was not renewed until its
    /// [fence](Hold::fence_at) counts as lost; otherwise the store is asked
    /// only when the clock jumped since the last renewal, since the
    /// renewal loop asks it every third of that time anyway.
    pub(super) async fn check(&self) -> bool {
        if self.is_lost() {
            return false;
        }
        let (hold, epoch) = {
            let state = self.state();
            (state.hold.clone(), state.epoch)
        };
        let lease = hold.lease();
        if !hold.is_live(self.clock.boot()) {
            self.lose(&lease.key, "the singleton lease was not renewed in time");
            return false;
        }
        if epoch == self.clock.epoch() {
            return true;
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

    /// Renews the lease every third of the TTL until it is lost, and
    /// returns once another process may hold it: the runs, which were told
    /// to stop, must have ended by then.
    async fn keep(&self, name: &str) {
        let mut jumps = self.clock.subscribe_jumps();
        let mut next = self.clock.mono() + self.ttl / 3;
        let mut stopping = false;
        loop {
            if self.is_lost() {
                // From the fence to the end of the lease.
                return self.clock.sleep(self.ttl / 5 * 2).await;
            }
            tokio::select! {
                () = self.clock.sleep_until(next) => {}
                // A run found the lease lost, or the runner stops (the
                // lease is kept meanwhile).
                () = self.stop.cancelled(), if !stopping => {
                    stopping = true;
                    continue;
                }
                // A suspend may have used up the lease: check at once.
                Some(_) = jumps.next() => {}
            }
            // Stop on our own before the store lets another process in.
            let mut hold = self.state().hold.clone();
            if !hold.is_live(self.clock.boot()) {
                self.lose(name, "the singleton lease was not renewed in time");
                continue;
            }
            let (asked, epoch) = (self.clock.boot(), self.clock.epoch());
            let answer = tokio::select! {
                answer = self.leases.renew(hold.lease(), self.ttl) => Some(answer),
                () = hold.fenced(&*self.clock) => None,
            };
            let Some(answer) = answer else {
                self.lose(name, "the singleton lease was not renewed in time");
                continue;
            };
            match hold.renewed(asked, self.ttl, answer) {
                Renewal::Held => {
                    *self.state() = Renewed { hold, epoch };
                    next = self.clock.mono() + self.ttl / 3;
                }
                Renewal::Lost(_) => {
                    self.lose(name, "another process holds the singleton lease");
                }
                Renewal::Failed(error) => {
                    tracing::warn!(task = %name, %error, "could not renew the singleton lease");
                    next = self.clock.mono() + Duration::from_secs(1).min(self.ttl / 6);
                }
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
        let (asked, epoch) = (clock.boot(), clock.epoch());
        let taken = leases.acquire(&key, &owner, ttl).await;
        match taken.map(|lease| lease.map(|lease| Hold::new(lease, asked, ttl))) {
            // The answer took so long that the lease may lapse any moment.
            Ok(Some(hold)) if !hold.is_live(clock.boot()) => {
                tracing::warn!(task = %entry.name, "the store took too long to hand out the singleton lease; giving it back");
                if let Err(error) = leases.release(hold.lease()).await {
                    tracing::warn!(task = %entry.name, %error, "could not give up the singleton lease");
                }
            }
            Ok(Some(hold)) => {
                tracing::info!(task = %entry.name, fence = hold.lease().fence, "took the singleton lease");
                let held = Arc::new(Held::new(
                    Renewed { hold, epoch },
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
                    () = held.keep(&entry.name) => {
                        tracing::warn!(task = %entry.name, "dropping a singleton run that did not stop before another process may take the lease");
                    }
                }
                if !held.is_lost() {
                    let lease = held.state().hold.lease().clone();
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

#[cfg(test)]
mod tests {
    use rda_base::time::Wall;
    use rda_rt::test::TestClock;
    use rda_store::Memory;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_lease_not_renewed_for_most_of_its_time_is_lost() {
        let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
        let leases: Arc<dyn LeaseStore> = Arc::new(Memory::new(Arc::clone(&clock)));
        let ttl = Duration::from_secs(30);
        let lease = leases.acquire("task", "me", ttl).await.unwrap().unwrap();
        let held = Held {
            leases,
            ttl,
            state: Mutex::new(Renewed {
                hold: Hold::new(lease, clock.boot(), ttl),
                epoch: clock.epoch(),
            }),
            clock: Arc::clone(&clock),
            stop: Cancellation::new(),
            lost: AtomicBool::new(false),
        };
        clock.sleep(Duration::from_secs(17)).await;
        assert!(held.check().await, "57% of the time");
        // The store still names this process as the holder, but a write
        // started now could end after another one took over.
        clock.sleep(Duration::from_secs(1)).await;
        assert!(!held.check().await, "60% of the time");
        assert!(held.is_lost());
    }
}
