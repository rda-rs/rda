//! The session leases of the proxy's shards.
//!
//! A lease keeps a second proxy from running a shard (and so its session)
//! at the same time. Each lease is renewed on a task of its own from the
//! moment it is taken until the sessions are saved at shutdown: neither
//! waiting for another shard's lease at startup, restoring a large cache
//! snapshot nor a drain longer than the lease's TTL lets it expire.
//!
//! A renewal the store cannot answer is retried soon. A lease is given up
//! when the store reports it lost (it expired, or another process took
//! it), or when no renewal was confirmed for most of its TTL: by then
//! another process may take the shard over. A shard whose lease was given
//! up is neither saved nor released at shutdown.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_rt::tokio::Cancellation;
use rda_store::Lease;
use rda_store::session::SessionStore;

/// How long a lease may go without a confirmed renewal before it is given
/// up, as a fraction of its TTL: well before it can expire in the store
/// and another process take the shard over.
const GIVE_UP_NUMERATOR: u32 = 3;
const GIVE_UP_DENOMINATOR: u32 = 5;

/// A lease the proxy holds, and since when it surely lasts its TTL (when
/// the last successful acquire or renewal was asked for).
#[derive(Clone)]
struct Held {
    lease: Lease,
    confirmed: Mono,
}

/// The leases, in the order they were taken; `None` once given up.
type Slots = Arc<Mutex<Vec<Option<Held>>>>;

/// The session leases of the proxy's shards and the task renewing them.
pub(crate) struct ShardLeases {
    sessions: SessionStore,
    clock: Arc<dyn Clock>,
    ttl: Duration,
    slots: Slots,
    /// Fired when a lease is given up.
    lost: Cancellation,
    /// Stops the renewal task.
    stop: Cancellation,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl ShardLeases {
    /// Starts renewing, every third of `ttl`, the leases
    /// [added](Self::push) from now on.
    pub(crate) fn start(sessions: SessionStore, ttl: Duration, clock: Arc<dyn Clock>) -> Self {
        let slots: Slots = Arc::new(Mutex::new(Vec::new()));
        let lost = Cancellation::new();
        let stop = Cancellation::new();
        let task = tokio::spawn(renewal(
            sessions.clone(),
            ttl,
            Arc::clone(&clock),
            Arc::clone(&slots),
            lost.clone(),
            stop.clone(),
        ));
        Self {
            sessions,
            clock,
            ttl,
            slots,
            lost,
            stop,
            task: Some(task),
        }
    }

    /// Adds `lease`, acquired by a request sent at `asked`, as the next
    /// one; it is renewed from now on. Leases are numbered from 0 in the
    /// order they are added.
    pub(crate) fn push(&self, lease: Lease, asked: Mono) {
        lock(&self.slots).push(Some(Held {
            lease,
            confirmed: asked,
        }));
    }

    /// Lease `index`, unless it was given up.
    #[cfg(test)]
    fn get(&self, index: usize) -> Option<Lease> {
        held(&self.slots, index).map(|held| held.lease)
    }

    /// Completes once a lease has been given up.
    pub(crate) async fn lost(&self) {
        self.lost.cancelled().await;
    }

    /// Renews lease `index` once more, so it surely lasts a whole TTL from
    /// now, and returns it; call it right before a write fenced by the
    /// lease. `None` when it was given up before or the renewal fails: it
    /// is given up then.
    pub(crate) async fn confirm(&self, index: usize) -> Option<Lease> {
        let held = held(&self.slots, index)?;
        let asked = self.clock.mono();
        match self.sessions.renew(&held.lease, self.ttl).await {
            Ok(lease) => {
                set(
                    &self.slots,
                    index,
                    Some(Held {
                        lease: lease.clone(),
                        confirmed: asked,
                    }),
                );
                Some(lease)
            }
            Err(error) => {
                tracing::error!(
                    lease = held.lease.key.as_ref(),
                    %error,
                    "cannot renew the shard's session lease; not saving its session"
                );
                set(&self.slots, index, None);
                self.lost.cancel();
                None
            }
        }
    }

    /// Stops renewing, then releases every lease still held, so the next
    /// process starts those shards at once.
    pub(crate) async fn release(mut self) {
        // Stopped first: a renewal after the release would only fail.
        self.stop.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        let held: Vec<Held> = lock(&self.slots).drain(..).flatten().collect();
        for held in held {
            if let Err(error) = self.sessions.release(&held.lease).await {
                tracing::warn!(
                    lease = held.lease.key.as_ref(),
                    %error,
                    "cannot release the session lease"
                );
            }
        }
    }
}

impl Drop for ShardLeases {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// Renews the leases in `slots` every third of `ttl` until `stop` fires.
/// A renewal the store cannot answer is retried after a tenth of the TTL;
/// a lease the store reports lost, or one without a confirmed renewal for
/// 0.6 of the TTL, is given up and `lost` fired.
async fn renewal(
    sessions: SessionStore,
    ttl: Duration,
    clock: Arc<dyn Clock>,
    slots: Slots,
    lost: Cancellation,
    stop: Cancellation,
) {
    let every = ttl / 3;
    let retry = (ttl / 10).max(Duration::from_millis(100));
    let give_up = ttl * GIVE_UP_NUMERATOR / GIVE_UP_DENOMINATOR;
    let mut wait = every;
    while stop.run_until_cancelled(clock.sleep(wait)).await.is_some() {
        wait = every;
        let count = lock(&slots).len();
        for index in 0..count {
            let Some(current) = held(&slots, index) else {
                continue;
            };
            let asked = clock.mono();
            match sessions.renew(&current.lease, ttl).await {
                Ok(lease) => set(
                    &slots,
                    index,
                    Some(Held {
                        lease,
                        confirmed: asked,
                    }),
                ),
                Err(error) if error.is_conflict() => {
                    tracing::error!(
                        lease = current.lease.key.as_ref(),
                        %error,
                        "lost a shard's session lease: it expired or another process took it"
                    );
                    set(&slots, index, None);
                    lost.cancel();
                }
                Err(error) => {
                    let unconfirmed = clock.mono().saturating_duration_since(current.confirmed);
                    if unconfirmed >= give_up {
                        tracing::error!(
                            lease = current.lease.key.as_ref(),
                            %error,
                            unconfirmed_ms = u64::try_from(unconfirmed.as_millis()).unwrap_or(u64::MAX),
                            "cannot renew a shard's session lease in time; giving it up"
                        );
                        set(&slots, index, None);
                        lost.cancel();
                    } else {
                        tracing::warn!(
                            lease = current.lease.key.as_ref(),
                            %error,
                            "cannot renew a shard's session lease; retrying"
                        );
                        wait = retry;
                    }
                }
            }
        }
    }
}

fn lock(slots: &Slots) -> std::sync::MutexGuard<'_, Vec<Option<Held>>> {
    slots.lock().unwrap_or_else(PoisonError::into_inner)
}

fn held(slots: &Slots, index: usize) -> Option<Held> {
    lock(slots).get(index).cloned().flatten()
}

fn set(slots: &Slots, index: usize, value: Option<Held>) {
    if let Some(slot) = lock(slots).get_mut(index) {
        *slot = value;
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::atomic::{AtomicU8, Ordering};

    use rda_base::rt::BoxFuture;
    use rda_base::time::Wall;
    use rda_rt::test::TestClock;
    use rda_store::{LeaseStore, Memory, StoreError};

    use super::*;

    const TTL: Duration = Duration::from_secs(30);

    /// What [`Unreliable`] answers: as the memory store does, that it is
    /// unavailable, or (for a renewal) that the lease was lost.
    pub(crate) const RENEW: u8 = 0;
    pub(crate) const UNAVAILABLE: u8 = 1;
    pub(crate) const CONFLICT: u8 = 2;

    /// Leases in memory whose renewal, and whose check of a fenced write
    /// (`current`), fail on demand.
    pub(crate) struct Unreliable {
        pub(crate) inner: Arc<Memory>,
        pub(crate) renew: AtomicU8,
        pub(crate) current: AtomicU8,
    }

    impl Unreliable {
        /// Leases in `memory` that work until told otherwise.
        pub(crate) fn new(memory: Arc<Memory>) -> Self {
            Self {
                inner: memory,
                renew: AtomicU8::new(RENEW),
                current: AtomicU8::new(RENEW),
            }
        }
    }

    impl LeaseStore for Unreliable {
        fn acquire<'a>(
            &'a self,
            key: &'a str,
            owner: &'a str,
            ttl: Duration,
        ) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
            self.inner.acquire(key, owner, ttl)
        }

        fn renew<'a>(
            &'a self,
            lease: &'a Lease,
            ttl: Duration,
        ) -> BoxFuture<'a, Result<Lease, StoreError>> {
            match self.renew.load(Ordering::SeqCst) {
                UNAVAILABLE => Box::pin(async { Err(StoreError::unavailable("down")) }),
                CONFLICT => Box::pin(async { Err(StoreError::conflict("taken over")) }),
                _ => self.inner.renew(lease, ttl),
            }
        }

        fn release<'a>(&'a self, lease: &'a Lease) -> BoxFuture<'a, Result<(), StoreError>> {
            self.inner.release(lease)
        }

        fn current<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
            match self.current.load(Ordering::SeqCst) {
                UNAVAILABLE => Box::pin(async { Err(StoreError::unavailable("down")) }),
                _ => self.inner.current(key),
            }
        }
    }

    struct Setup {
        clock: TestClock,
        sessions: SessionStore,
        store: Arc<Unreliable>,
        leases: ShardLeases,
    }

    /// Leases of shard 0 and 1, taken by this proxy, on a store whose
    /// renewals the test controls.
    async fn setup() -> Setup {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let memory = Arc::new(Memory::new(Arc::new(clock.clone())));
        let store = Arc::new(Unreliable::new(Arc::clone(&memory)));
        let sessions = SessionStore::new(memory, store.clone());
        let leases = ShardLeases::start(sessions.clone(), TTL, Arc::new(clock.clone()));
        for shard in 0..2 {
            let asked = clock.mono();
            let lease = sessions
                .acquire(shard, "proxy", TTL)
                .await
                .unwrap()
                .unwrap();
            leases.push(lease, asked);
        }
        Setup {
            clock,
            sessions,
            store,
            leases,
        }
    }

    /// Lets `duration` pass a second at a time, so the renewal task runs
    /// in between as it would in real time.
    pub(crate) async fn pass(clock: &TestClock, duration: Duration) {
        let mut left = duration;
        while !left.is_zero() {
            let step = left.min(Duration::from_secs(1));
            clock.advance(step).await;
            tokio::task::yield_now().await;
            left -= step;
        }
    }

    async fn taken_by_another(sessions: &SessionStore, shard: u32) -> bool {
        sessions
            .acquire(shard, "other", TTL)
            .await
            .unwrap()
            .is_some()
    }

    #[tokio::test(start_paused = true)]
    async fn leases_outlive_a_drain_longer_than_their_ttl_and_are_released() {
        let Setup {
            clock,
            sessions,
            leases,
            ..
        } = setup().await;
        // A long drain at shutdown: the leases are still renewed.
        pass(&clock, TTL * 3).await;
        assert!(!taken_by_another(&sessions, 0).await);
        assert!(leases.confirm(0).await.is_some());
        assert!(leases.confirm(1).await.is_some());
        leases.release().await;
        assert!(taken_by_another(&sessions, 0).await, "released");
        assert!(taken_by_another(&sessions, 1).await, "released");
    }

    #[tokio::test(start_paused = true)]
    async fn a_store_that_is_briefly_down_keeps_the_leases() {
        let Setup {
            clock,
            store,
            leases,
            ..
        } = setup().await;
        pass(&clock, Duration::from_secs(9)).await;
        store.renew.store(UNAVAILABLE, Ordering::SeqCst);
        pass(&clock, Duration::from_secs(8)).await;
        store.renew.store(RENEW, Ordering::SeqCst);
        // Retried every tenth of the TTL: the store answers again before
        // the lease went unconfirmed for too long.
        pass(&clock, Duration::from_secs(4)).await;
        assert!(
            tokio::time::timeout(Duration::ZERO, leases.lost())
                .await
                .is_err(),
            "no lease was given up"
        );
        assert!(leases.get(0).is_some());
        assert!(leases.confirm(0).await.is_some());
        leases.release().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_taken_over_is_given_up_and_not_released() {
        let Setup {
            clock,
            sessions,
            store,
            leases,
        } = setup().await;
        pass(&clock, Duration::from_secs(5)).await;
        store.renew.store(CONFLICT, Ordering::SeqCst);
        pass(&clock, Duration::from_secs(6)).await;
        leases.lost().await;
        assert!(leases.get(0).is_none());
        store.renew.store(RENEW, Ordering::SeqCst);
        assert!(leases.confirm(0).await.is_none());
        // Another process takes over shard 0 once its lease expires; the
        // release does not touch it.
        pass(&clock, TTL).await;
        assert!(taken_by_another(&sessions, 0).await);
        leases.release().await;
        let current = store
            .inner
            .current(&SessionStore::lease_key(0))
            .await
            .unwrap()
            .expect("still held");
        assert_eq!(&*current.owner, "other", "the release left it alone");
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_not_confirmed_for_most_of_its_ttl_is_given_up() {
        let Setup {
            clock,
            store,
            leases,
            ..
        } = setup().await;
        pass(&clock, Duration::from_secs(9)).await;
        store.renew.store(UNAVAILABLE, Ordering::SeqCst);
        // Unconfirmed for 0.6 of the TTL: given up, although the store
        // answers again before the lease would expire there.
        pass(&clock, TTL * 3 / 5 + Duration::from_secs(3)).await;
        store.renew.store(RENEW, Ordering::SeqCst);
        leases.lost().await;
        assert!(leases.get(0).is_none());
        assert!(leases.get(1).is_none());
        leases.release().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_confirmation_gives_the_lease_up() {
        let Setup { store, leases, .. } = setup().await;
        store.renew.store(UNAVAILABLE, Ordering::SeqCst);
        assert!(leases.confirm(1).await.is_none());
        leases.lost().await;
        assert!(leases.get(1).is_none());
        assert!(leases.get(0).is_some());
        leases.release().await;
    }
}
