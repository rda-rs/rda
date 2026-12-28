//! The session leases of a process's shards: taking them, and keeping them
//! renewed until the sessions are saved.
//!
//! Not part of the public API: the other crates of RDA use it, and it may
//! change in any release.
//!
//! A lease per shard (in [`SessionStore`]) keeps two processes from running
//! the same shard, and so the same session, at once. [`acquire`] takes one,
//! waiting while another process holds it. A [`LeaseKeeper`] renews the
//! leases of a process every third of their TTL, from the moment each is
//! taken until the sessions are saved at shutdown: waiting for another
//! shard's lease at startup, restoring a large cache snapshot or a drain
//! longer than the TTL never lets one expire.
//!
//! A renewal the store cannot answer is retried every tenth of the TTL. A
//! lease is *given up* when the store reports it lost (it expired, or
//! another process took it: [`LeaseLoss::Conflict`]), or when no renewal
//! was confirmed for 0.6 of the TTL ([`LeaseLoss::Unconfirmed`]): by then
//! another process may take the shard over, so the owner must stop the
//! shard at once and never save its session. A lease given up is neither
//! renewed nor released any more.

use std::future::{Future, poll_fn};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Poll;
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_rt::tokio::Cancellation;
use rda_store::session::SessionStore;
use rda_store::{Lease, StoreError};
use tokio::sync::oneshot;

/// How often [`acquire`] asks again while another process holds the lease
/// or the store fails: once a second.
pub const ACQUIRE_RETRY: Duration = Duration::from_secs(1);

/// How long a lease may go without a confirmed renewal before it is given
/// up, as a fraction of its TTL: well before it can expire in the store and
/// another process take the shard over.
const GIVE_UP_NUMERATOR: u32 = 3;
const GIVE_UP_DENOMINATOR: u32 = 5;

/// Takes the lease of shard `shard` in `sessions` for `owner` for `ttl`,
/// waiting while another process holds it and retrying while the store
/// fails (every [`ACQUIRE_RETRY`]).
///
/// Returns the lease with the time it was asked for: from then on it
/// surely lasts its TTL, which is what a [`LeaseKeeper`] needs to know
/// ([`LeaseKeeper::push`]). `None` once `stop` fired.
pub async fn acquire(
    sessions: &SessionStore,
    shard: u32,
    owner: &str,
    ttl: Duration,
    clock: &dyn Clock,
    stop: &Cancellation,
) -> Option<(Lease, Mono)> {
    let mut waiting = false;
    loop {
        let asked = clock.mono();
        match sessions.acquire(shard, owner, ttl).await {
            Ok(Some(lease)) => return Some((lease, asked)),
            Ok(None) if !waiting => {
                waiting = true;
                tracing::info!(
                    shard,
                    "another process holds this shard's session lease; waiting for it to stop"
                );
            }
            Ok(None) => {}
            Err(error) => tracing::warn!(
                shard,
                %error,
                "cannot take this shard's session lease; retrying"
            ),
        }
        stop.run_until_cancelled(clock.sleep(ACQUIRE_RETRY)).await?;
    }
}

/// Why a [`LeaseKeeper`] gave a lease up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum LeaseLoss {
    /// The store reported the lease lost: it expired, or another process
    /// took it.
    Conflict,
    /// No renewal was confirmed for 0.6 of the TTL (the store did not
    /// answer); another process may take the shard over soon.
    Unconfirmed,
}

impl LeaseLoss {
    /// The loss as a metric label: `conflict` or `unconfirmed`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Conflict => "conflict",
            Self::Unconfirmed => "unconfirmed",
        }
    }
}

/// A lease the keeper renews, and since when it surely lasts its TTL (when
/// the last successful acquire or renewal was asked for).
#[derive(Clone)]
struct Held {
    lease: Lease,
    confirmed: Mono,
}

/// Told of each lease a [`LeaseKeeper`]'s renewal gives up: its index and
/// why.
pub type LossHandler = Box<dyn Fn(usize, LeaseLoss) + Send + Sync>;

/// What the keeper and its renewal share.
struct Shared {
    sessions: SessionStore,
    clock: Arc<dyn Clock>,
    ttl: Duration,
    /// The leases by index; `None` once given up.
    slots: Mutex<Vec<Option<Held>>>,
    /// Told of each lease the renewal gives up, by index.
    on_loss: LossHandler,
    /// Fired when a lease is given up.
    lost: Cancellation,
}

impl Shared {
    fn slots(&self) -> std::sync::MutexGuard<'_, Vec<Option<Held>>> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn held(&self, index: usize) -> Option<Held> {
        self.slots().get(index).cloned().flatten()
    }

    fn set(&self, index: usize, value: Option<Held>) {
        if let Some(slot) = self.slots().get_mut(index) {
            *slot = value;
        }
    }

    fn give_up(&self, index: usize, loss: LeaseLoss) {
        self.set(index, None);
        self.lost.cancel();
        (self.on_loss)(index, loss);
    }
}

/// Keeps a process's shard leases renewed; see the [module docs](self).
///
/// Leases are numbered from 0 in the order they are
/// [pushed](Self::push); an index stays the same when its lease is given
/// up and later [taken again](Self::restore). Share a keeper behind an
/// [`Arc`] to restore leases from other tasks; dropping the last one
/// stops the renewal without releasing the leases (they expire).
pub struct LeaseKeeper {
    shared: Arc<Shared>,
    /// Stops the renewal.
    stop: Cancellation,
    /// Completes when the renewal has ended.
    ended: Mutex<Option<oneshot::Receiver<()>>>,
}

impl std::fmt::Debug for LeaseKeeper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LeaseKeeper")
            .field("ttl", &self.shared.ttl)
            .field("leases", &self.shared.slots().len())
            .finish_non_exhaustive()
    }
}

impl LeaseKeeper {
    /// A keeper of leases of `sessions` lasting `ttl`, and its renewal:
    /// spawn the renewal on the runtime (it runs until
    /// [`release`](Self::release) or until the keeper is dropped). It
    /// renews every third of `ttl` the leases [pushed](Self::push) from
    /// now on, and tells `on_loss` of each one it gives up (the owner
    /// stops that shard at once).
    pub fn new(
        sessions: SessionStore,
        ttl: Duration,
        clock: Arc<dyn Clock>,
        on_loss: LossHandler,
    ) -> (Self, impl Future<Output = ()> + Send + 'static) {
        let shared = Arc::new(Shared {
            sessions,
            clock,
            ttl,
            slots: Mutex::new(Vec::new()),
            on_loss,
            lost: Cancellation::new(),
        });
        let stop = Cancellation::new();
        let (ended, ending) = oneshot::channel();
        let renewal = renewal(Arc::clone(&shared), stop.clone(), ended);
        (
            Self {
                shared,
                stop,
                ended: Mutex::new(Some(ending)),
            },
            renewal,
        )
    }

    /// Adds `lease`, acquired by a request sent at `asked`, and returns its
    /// index; it is renewed from now on.
    pub fn push(&self, lease: Lease, asked: Mono) -> usize {
        let mut slots = self.shared.slots();
        slots.push(Some(Held {
            lease,
            confirmed: asked,
        }));
        slots.len() - 1
    }

    /// Puts `lease`, acquired again by a request sent at `asked`, back at
    /// `index` after the lease there was given up; it is renewed again.
    /// Does nothing for an index never pushed.
    pub fn restore(&self, index: usize, lease: Lease, asked: Mono) {
        self.shared.set(
            index,
            Some(Held {
                lease,
                confirmed: asked,
            }),
        );
    }

    /// The lease at `index`, unless it was given up.
    pub fn get(&self, index: usize) -> Option<Lease> {
        self.shared.held(index).map(|held| held.lease)
    }

    /// Renews the lease at `index` once more, so it surely lasts a whole
    /// TTL from now, and returns it: call it right before a write fenced by
    /// the lease (saving the session). The renewal then keeps going.
    ///
    /// # Errors
    ///
    /// `Ok(None)` when the lease was given up before. The store's error
    /// when the renewal fails: the lease is given up then, and
    /// [`lost`](Self::lost) completes, but the loss handler is not called
    /// (the caller knows already).
    pub async fn confirm(&self, index: usize) -> Result<Option<Lease>, StoreError> {
        let Some(held) = self.shared.held(index) else {
            return Ok(None);
        };
        let asked = self.shared.clock.mono();
        match self
            .shared
            .sessions
            .renew(&held.lease, self.shared.ttl)
            .await
        {
            Ok(lease) => {
                self.shared.set(
                    index,
                    Some(Held {
                        lease: lease.clone(),
                        confirmed: asked,
                    }),
                );
                Ok(Some(lease))
            }
            Err(error) => {
                self.shared.set(index, None);
                self.shared.lost.cancel();
                Err(error)
            }
        }
    }

    /// Completes once a lease has been given up (by the renewal or a
    /// failed [`confirm`](Self::confirm)).
    pub async fn lost(&self) {
        self.shared.lost.cancelled().await;
    }

    /// Stops the renewal and waits until it has (so no renewal races the
    /// release), then releases every lease still held, so the next process
    /// starts those shards at once. A failed release is logged; the lease
    /// then expires after its TTL. Call it once, after the sessions are
    /// saved; leases pushed later are neither renewed nor released.
    pub async fn release(&self) {
        self.stop.cancel();
        let ending = self
            .ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(ending) = ending {
            // An error means the renewal was dropped without running.
            let _ = ending.await;
        }
        let held: Vec<Held> = self.shared.slots().drain(..).flatten().collect();
        for held in held {
            if let Err(error) = self.shared.sessions.release(&held.lease).await {
                tracing::warn!(
                    lease = held.lease.key.as_ref(),
                    %error,
                    "cannot release the session lease"
                );
            }
        }
    }
}

impl Drop for LeaseKeeper {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

/// Renews the leases in `shared` every third of the TTL until `stop`
/// fires, then signals `ended`. A renewal the store cannot answer is
/// retried after a tenth of the TTL; a lease the store reports lost, or
/// one without a confirmed renewal for 0.6 of the TTL, is given up.
///
/// The leases of a round are renewed at the same time and each has a time
/// limit of its own (see [`renew`]), so a store that is slow or hangs for
/// one lease cannot carry another past its limit.
async fn renewal(shared: Arc<Shared>, stop: Cancellation, ended: oneshot::Sender<()>) {
    let ttl = shared.ttl;
    let every = ttl / 3;
    let retry = (ttl / 10).max(Duration::from_millis(100));
    let mut wait = every;
    while stop
        .run_until_cancelled(shared.clock.sleep(wait))
        .await
        .is_some()
    {
        let started = shared.clock.mono();
        let count = shared.slots().len();
        let failed = renew_all((0..count).map(|index| renew(&shared, index)).collect()).await;
        // From the start of the round: the leases it renewed at once must
        // not wait longer because another one's answer took its time.
        let took = shared.clock.mono().saturating_duration_since(started);
        wait = every.saturating_sub(took);
        if failed {
            wait = wait.min(retry);
        }
    }
    let _ = ended.send(());
}

/// Runs the renewals of one round at the same time; whether any is to be
/// retried soon.
async fn renew_all(renewals: Vec<impl Future<Output = bool>>) -> bool {
    let mut pending: Vec<_> = renewals.into_iter().map(Box::pin).collect();
    let mut failed = false;
    poll_fn(|cx| {
        pending.retain_mut(|renewal| match renewal.as_mut().poll(cx) {
            Poll::Ready(retry) => {
                failed |= retry;
                false
            }
            Poll::Pending => true,
        });
        if pending.is_empty() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    failed
}

/// Renews the lease at `index`, giving it up when it is lost or its time
/// runs out; `true` when the renewal failed and is to be retried soon.
///
/// The store has until the lease must be given up to answer, and at most a
/// third of the TTL. A call that hangs (a stalled connection) so counts as
/// a failed renewal in time: it neither holds the decision back until this
/// lease has expired nor delays the next round of the others.
async fn renew(shared: &Shared, index: usize) -> bool {
    let Some(current) = shared.held(index) else {
        return false;
    };
    let give_up = shared.ttl * GIVE_UP_NUMERATOR / GIVE_UP_DENOMINATOR;
    let asked = shared.clock.mono();
    let deadline = current
        .confirmed
        .saturating_add(give_up)
        .min(asked.saturating_add(shared.ttl / 3));
    // Biased towards the store, so an answer that is there when the time
    // is up still counts.
    let result = tokio::select! {
        biased;
        result = shared.sessions.renew(&current.lease, shared.ttl) => result,
        () = shared.clock.sleep_until(deadline) => Err(StoreError::unavailable(
            "the store did not answer a lease renewal in time",
        )),
    };
    match result {
        Ok(lease) => shared.set(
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
                "lost a shard's session lease: it expired or another process took it; \
                 the shard stops so that it does not run twice"
            );
            shared.give_up(index, LeaseLoss::Conflict);
        }
        Err(error) => {
            let unconfirmed = shared
                .clock
                .mono()
                .saturating_duration_since(current.confirmed);
            if unconfirmed >= give_up {
                tracing::error!(
                    lease = current.lease.key.as_ref(),
                    %error,
                    unconfirmed_ms = u64::try_from(unconfirmed.as_millis()).unwrap_or(u64::MAX),
                    "cannot renew a shard's session lease in time; giving it up so the \
                     shard stops before another process can take it over"
                );
                shared.give_up(index, LeaseLoss::Unconfirmed);
            } else {
                tracing::warn!(
                    lease = current.lease.key.as_ref(),
                    %error,
                    "cannot renew a shard's session lease; retrying"
                );
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU8, Ordering};

    use rda_base::rt::BoxFuture;
    use rda_base::time::Wall;
    use rda_rt::test::TestClock;
    use rda_store::{LeaseStore, Memory};

    use super::*;

    const TTL: Duration = Duration::from_secs(30);
    const RENEW: u8 = 0;
    const UNAVAILABLE: u8 = 1;
    const CONFLICT: u8 = 2;
    const HANGS: u8 = 3;
    /// Only for the lease of shard 0.
    const HANGS_FOR_FIRST: u8 = 4;

    /// Leases in memory whose renewals fail on demand.
    struct Unreliable {
        inner: Memory,
        renew: AtomicU8,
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
                HANGS => Box::pin(std::future::pending()),
                HANGS_FOR_FIRST if lease.key.ends_with('0') => Box::pin(std::future::pending()),
                _ => self.inner.renew(lease, ttl),
            }
        }

        fn release<'a>(&'a self, lease: &'a Lease) -> BoxFuture<'a, Result<(), StoreError>> {
            self.inner.release(lease)
        }

        fn current<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
            self.inner.current(key)
        }
    }

    struct Setup {
        clock: TestClock,
        sessions: SessionStore,
        store: Arc<Unreliable>,
        keeper: LeaseKeeper,
        losses: Arc<Mutex<Vec<(usize, LeaseLoss)>>>,
    }

    /// A keeper of the leases of shards 0 and 1, recording its losses.
    async fn setup() -> Setup {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let store = Arc::new(Unreliable {
            inner: Memory::new(Arc::new(clock.clone())),
            renew: AtomicU8::new(RENEW),
        });
        let kv = Arc::new(Memory::new(Arc::new(clock.clone())));
        let sessions = SessionStore::new(kv, store.clone());
        let losses = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&losses);
        let (keeper, renewal) = LeaseKeeper::new(
            sessions.clone(),
            TTL,
            Arc::new(clock.clone()),
            Box::new(move |index, loss| {
                recorded
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push((index, loss));
            }),
        );
        tokio::spawn(renewal);
        for shard in 0..2 {
            let stop = Cancellation::new();
            let (lease, asked) = acquire(&sessions, shard, "me", TTL, &clock, &stop)
                .await
                .unwrap();
            assert_eq!(keeper.push(lease, asked), shard as usize);
        }
        Setup {
            clock,
            sessions,
            store,
            keeper,
            losses,
        }
    }

    /// Lets `duration` pass a second at a time, so the renewal runs in
    /// between as it would in real time.
    async fn pass(clock: &TestClock, duration: Duration) {
        let mut left = duration;
        while !left.is_zero() {
            let step = left.min(Duration::from_secs(1));
            clock.advance(step).await;
            tokio::task::yield_now().await;
            left -= step;
        }
    }

    fn losses(setup: &Setup) -> Vec<(usize, LeaseLoss)> {
        setup
            .losses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    #[tokio::test(start_paused = true)]
    async fn leases_are_renewed_past_their_ttl_and_released() {
        let setup = setup().await;
        pass(&setup.clock, TTL * 3).await;
        assert!(setup.keeper.get(0).is_some() && setup.keeper.get(1).is_some());
        let stop = Cancellation::new();
        stop.cancel();
        assert!(
            acquire(&setup.sessions, 0, "other", TTL, &setup.clock, &stop)
                .await
                .is_none(),
            "still held"
        );
        setup.keeper.release().await;
        assert!(
            setup
                .sessions
                .acquire(0, "other", TTL)
                .await
                .unwrap()
                .is_some(),
            "released"
        );
        assert!(losses(&setup).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_lease_is_reported_with_its_reason() {
        let setup = setup().await;
        pass(&setup.clock, Duration::from_secs(5)).await;
        setup.store.renew.store(CONFLICT, Ordering::SeqCst);
        pass(&setup.clock, Duration::from_secs(6)).await;
        setup.keeper.lost().await;
        assert_eq!(
            losses(&setup),
            [(0, LeaseLoss::Conflict), (1, LeaseLoss::Conflict)]
        );
        assert!(setup.keeper.get(0).is_none());
        assert!(setup.keeper.confirm(0).await.unwrap().is_none());
        setup.keeper.release().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_unconfirmed_for_most_of_its_ttl_is_given_up_and_can_be_restored() {
        let setup = setup().await;
        setup.store.renew.store(UNAVAILABLE, Ordering::SeqCst);
        pass(&setup.clock, TTL * 3 / 5 + Duration::from_secs(4)).await;
        assert_eq!(
            losses(&setup),
            [(0, LeaseLoss::Unconfirmed), (1, LeaseLoss::Unconfirmed)]
        );
        assert_eq!(LeaseLoss::Unconfirmed.label(), "unconfirmed");
        setup.store.renew.store(RENEW, Ordering::SeqCst);
        // Taken again once it expired: renewed like before.
        pass(&setup.clock, TTL).await;
        let stop = Cancellation::new();
        let (lease, asked) = acquire(&setup.sessions, 1, "me", TTL, &setup.clock, &stop)
            .await
            .unwrap();
        setup.keeper.restore(1, lease, asked);
        pass(&setup.clock, TTL * 2).await;
        assert!(setup.keeper.confirm(1).await.unwrap().is_some());
        assert_eq!(losses(&setup).len(), 2, "no further loss");
        setup.keeper.release().await;
    }
    #[tokio::test(start_paused = true)]
    async fn a_store_that_never_answers_does_not_hold_the_leases_past_their_time() {
        let setup = setup().await;
        setup.store.renew.store(HANGS, Ordering::SeqCst);
        pass(&setup.clock, TTL * 3 / 5 + Duration::from_secs(1)).await;
        assert_eq!(
            losses(&setup),
            [(0, LeaseLoss::Unconfirmed), (1, LeaseLoss::Unconfirmed)]
        );
        setup.keeper.release().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_lease_that_hangs_does_not_cost_the_others_their_renewals() {
        let setup = setup().await;
        // Shard 0 stops answering after a first renewal of both.
        pass(&setup.clock, TTL / 3).await;
        setup.store.renew.store(HANGS_FOR_FIRST, Ordering::SeqCst);
        pass(&setup.clock, TTL * 3).await;
        assert_eq!(losses(&setup), [(0, LeaseLoss::Unconfirmed)]);
        assert!(setup.keeper.get(1).is_some());
        setup.keeper.release().await;
    }
}
