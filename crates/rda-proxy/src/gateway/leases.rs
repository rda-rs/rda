//! The session leases of the proxy's shards.
//!
//! A lease keeps a second proxy from running a shard (and so its session)
//! at the same time. The leases are renewed by a
//! [`LeaseKeeper`] from the moment each is taken until the sessions are
//! saved at shutdown: neither waiting for another shard's lease at
//! startup, restoring a large cache snapshot nor a drain longer than the
//! lease's TTL lets one expire. A lease the keeper gives up (lost, or
//! unconfirmed for most of its TTL) stops the proxy; that shard is neither
//! saved nor released at shutdown.

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_gateway::persist::lease::LeaseKeeper;
use rda_store::Lease;
use rda_store::session::SessionStore;

/// The session leases of the proxy's shards and the task renewing them.
pub(crate) struct ShardLeases {
    keeper: LeaseKeeper,
}

impl ShardLeases {
    /// Starts renewing, every third of `ttl`, the leases
    /// [added](Self::push) from now on.
    pub(crate) fn start(sessions: SessionStore, ttl: Duration, clock: Arc<dyn Clock>) -> Self {
        // The proxy watches `lost` instead: any loss stops it.
        let (keeper, renewal) = LeaseKeeper::new(sessions, ttl, clock, Box::new(|_, _| {}));
        // Not tracked: it ends when the leases are released or dropped.
        tokio::spawn(renewal);
        Self { keeper }
    }

    /// Adds `lease`, acquired by a request sent at `asked`, as the next
    /// one; it is renewed from now on. Leases are numbered from 0 in the
    /// order they are added.
    pub(crate) fn push(&self, lease: Lease, asked: Mono) {
        self.keeper.push(lease, asked);
    }

    /// Lease `index`, unless it was given up.
    #[cfg(test)]
    fn get(&self, index: usize) -> Option<Lease> {
        self.keeper.get(index)
    }

    /// Completes once a lease has been given up.
    pub(crate) async fn lost(&self) {
        self.keeper.lost().await;
    }

    /// Renews lease `index` once more, so it surely lasts a whole TTL from
    /// now, and returns it; call it right before a write fenced by the
    /// lease. `None` when it was given up before or the renewal fails: it
    /// is given up then.
    pub(crate) async fn confirm(&self, index: usize) -> Option<Lease> {
        match self.keeper.confirm(index).await {
            Ok(lease) => lease,
            Err(error) => {
                tracing::error!(
                    shard_index = index,
                    %error,
                    "cannot renew the shard's session lease; not saving its session"
                );
                None
            }
        }
    }

    /// Stops renewing, then releases every lease still held, so the next
    /// process starts those shards at once.
    pub(crate) async fn release(self) {
        self.keeper.release().await;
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
