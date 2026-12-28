//! [`LeaseStore`]: exclusive, expiring ownership of a named resource, with a
//! fence token, and [`Hold`], how long its owner can rely on it.

use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::{Boot, Clock, Wall};

use crate::StoreError;

/// Ownership of a key in a [`LeaseStore`], valid until [`expires_at`].
///
/// Backends build one with [`Lease::new`].
///
/// [`expires_at`]: Self::expires_at
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Lease {
    /// The leased key.
    pub key: Box<str>,
    /// Who holds the lease, as given to [`LeaseStore::acquire`].
    pub owner: Box<str>,
    /// The fence token: increments every time the key gets a new owner and
    /// never goes back, not even across releases or restarts of a persistent
    /// backend. Writes guarded by a lease carry the fence, so a write from an
    /// owner that has since lost the lease can be recognised and rejected.
    pub fence: u64,
    /// When the lease ends unless it is renewed (store time).
    pub expires_at: Wall,
}

impl Lease {
    /// The lease of `key` held by `owner` with `fence`, ending at
    /// `expires_at` (store time). For backends: they return it from
    /// [`LeaseStore::acquire`] and [`LeaseStore::renew`].
    pub fn new(
        key: impl Into<Box<str>>,
        owner: impl Into<Box<str>>,
        fence: u64,
        expires_at: Wall,
    ) -> Self {
        Self {
            key: key.into(),
            owner: owner.into(),
            fence,
            expires_at,
        }
    }
}

/// A lease this process took, and how long it can rely on it without asking
/// the store again.
///
/// [`Lease::expires_at`] is the store's time, which this process cannot read
/// exactly. What it knows is when it *asked*: the store starts the time to
/// live no earlier than that, however long the answer took. So a hold counts
/// from the request of the last take or renewal that succeeded, and it counts
/// on the [boot clock](Clock::boot), which goes on while the computer is
/// suspended: the store's does too.
///
/// The owner renews at a third of the time to live
/// ([`renew_at`](Self::renew_at)) and stops its work at three fifths
/// ([`fence_at`](Self::fence_at)) when no renewal succeeded by then. The rest
/// is left for work that takes a moment to stop and for clocks that run at
/// different speeds. When and how to renew, and what to stop, is up to the
/// owner; a hold only does the arithmetic.
///
/// # Examples
///
/// ```
/// use rda_base::time::{Clock, Wall, secs};
/// use rda_rt::test::TestClock;
/// use rda_store::lease::{Hold, Renewal};
/// use rda_store::{LeaseStore, Memory};
///
/// # #[tokio::main(flavor = "current_thread", start_paused = true)]
/// # async fn main() -> Result<(), rda_store::StoreError> {
/// let clock = std::sync::Arc::new(TestClock::new(Wall::from_unix_millis(0)));
/// let store = Memory::new(clock.clone());
/// let ttl = secs(30);
///
/// // The time before the call, not after it.
/// let asked = clock.boot();
/// let lease = store.acquire("report", "me", ttl).await?.expect("free");
/// let mut hold = Hold::new(lease, asked, ttl);
///
/// clock.advance(secs(10)).await;
/// let asked = clock.boot();
/// let answer = store.renew(hold.lease(), ttl).await;
/// match hold.renewed(asked, ttl, answer) {
///     Renewal::Held => {}
///     Renewal::Failed(error) => eprintln!("trying again: {error}"),
///     Renewal::Lost(error) => panic!("stop the work: {error}"),
/// }
///
/// clock.advance(secs(17)).await;
/// assert!(hold.is_live(clock.boot()));
/// clock.advance(secs(1)).await;
/// assert!(!hold.is_live(clock.boot()), "not renewed for 18 of 30 s");
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Debug)]
pub struct Hold {
    lease: Lease,
    asked: Boot,
    ttl: Duration,
}

/// What the answer to a renewal means for a [`Hold`]; see
/// [`Hold::renewed`].
#[derive(Debug)]
#[must_use = "a lost lease means that the work under it must stop"]
pub enum Renewal {
    /// The lease was renewed.
    Held,
    /// The store could not tell. The hold is what it was before: try again,
    /// and stop the work when it is no longer [live](Hold::is_live).
    Failed(StoreError),
    /// The lease expired or another owner has it: stop the work at once. The
    /// hold is of no use any more; drop it without releasing the lease.
    Lost(StoreError),
}

impl Hold {
    /// The hold on `lease`, which a call sent at `asked` took for `ttl`. Read
    /// `asked` from [`Clock::boot`] before the call, not after it.
    pub fn new(lease: Lease, asked: Boot, ttl: Duration) -> Self {
        Self { lease, asked, ttl }
    }

    /// The lease as the store last returned it, to renew or release it and
    /// for writes fenced by it.
    pub fn lease(&self) -> &Lease {
        &self.lease
    }

    /// When the last take or renewal that succeeded was asked for.
    pub fn asked(&self) -> Boot {
        self.asked
    }

    /// When the next renewal is due: a third of the time to live after the
    /// last one was asked for. That leaves time for another try before
    /// [`fence_at`](Self::fence_at).
    pub fn renew_at(&self) -> Boot {
        self.asked + self.ttl / 3
    }

    /// When the owner has to have stopped unless a renewal succeeds before:
    /// three fifths of the time to live after the last one was asked for.
    pub fn fence_at(&self) -> Boot {
        self.asked + self.ttl / 5 * 3
    }

    /// Whether the lease can still be relied on at `now`: no other owner can
    /// have it before [`fence_at`](Self::fence_at).
    pub fn is_live(&self, now: Boot) -> bool {
        now < self.fence_at()
    }

    /// How long the lease can still be relied on at `now`; zero once it is no
    /// longer [live](Self::is_live).
    pub fn time_left(&self, now: Boot) -> Duration {
        self.fence_at().saturating_duration_since(now)
    }

    /// Takes the `answer` to a renewal for `ttl` that was sent at `asked`
    /// (from [`Clock::boot`], before the call), and says what it means.
    ///
    /// A renewal that succeeded counts from `asked`: when its answer took
    /// very long, the hold is not [live](Self::is_live) in spite of it, and
    /// the next renewal is due at once.
    pub fn renewed(
        &mut self,
        asked: Boot,
        ttl: Duration,
        answer: Result<Lease, StoreError>,
    ) -> Renewal {
        match answer {
            Ok(lease) => {
                *self = Self { lease, asked, ttl };
                Renewal::Held
            }
            Err(error) if error.is_conflict() => Renewal::Lost(error),
            Err(error) => Renewal::Failed(error),
        }
    }

    /// Completes once the lease can no longer be relied on (see
    /// [`is_live`](Self::is_live)), to bound a renewal with: a store call
    /// that never answers must not carry the work past that time.
    ///
    /// It counts the time the system was suspended, as far as `clock` reports
    /// its [jumps](Clock::subscribe_jumps): its timers alone may stand still
    /// meanwhile.
    pub async fn fenced(&self, clock: &dyn Clock) {
        let mut jumps = clock.subscribe_jumps();
        loop {
            let left = self.time_left(clock.boot());
            if left.is_zero() {
                return;
            }
            let mut timer = clock.sleep(left);
            poll_fn(|cx| {
                let jumped = matches!(jumps.poll_jump(cx), Poll::Ready(Some(_)));
                if jumped || Pin::new(&mut timer).poll(cx).is_ready() {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            })
            .await;
        }
    }
}

/// Exclusive, expiring ownership of named resources (shard sessions,
/// singletons, partitions), with a monotonic fence token.
///
/// A lease is held by an *owner*: a string that identifies one running
/// instance (for example host name plus process ID plus a random suffix). Two
/// instances must never use the same owner string, or they would share the
/// lease.
///
/// # Names
///
/// A fence never starts again, so a store remembers every name that was
/// ever leased, also after the lease was released or expired: a record of
/// some tens of bytes that nothing deletes. Use names from a fixed set (a
/// shard, a task, a partition). For a resource of an open set, such as one
/// per user or per message, hash its ID to one of, say, 1024 names; the
/// resources that share a name then wait for each other.
///
/// Renew a lease well before it expires (RDA renews at a third of the TTL)
/// and stop working on the resource as soon as renewal fails with a
/// [`Conflict`](crate::StoreErrorKind::Conflict), or when no renewal
/// succeeded for so long that the lease may be over: [`Hold`] keeps count.
///
/// # Contract
///
/// Every backend passes [`conformance::lease`](crate::conformance::lease).
pub trait LeaseStore: MaybeSend + MaybeSync + 'static {
    /// Tries to take `key` for `owner` for `ttl`.
    ///
    /// Returns the new lease when the key was free (never leased, released or
    /// expired); its fence is one higher than the previous owner's. Returns
    /// `None` when another owner holds a live lease. When `owner` already
    /// holds the key, the lease is extended like [`renew`](Self::renew) and
    /// keeps its fence.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn acquire<'a>(
        &'a self,
        key: &'a str,
        owner: &'a str,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Option<Lease>, StoreError>>;

    /// Extends `lease` to `ttl` from now and returns the updated lease (same
    /// fence, later expiry).
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Conflict`](crate::StoreErrorKind::Conflict) when
    /// the lease has expired or another owner (or a later fence) holds the
    /// key; the caller has lost the resource and must stop using it.
    fn renew<'a>(
        &'a self,
        lease: &'a Lease,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Lease, StoreError>>;

    /// Gives up `lease` so another owner can acquire the key at once. Releasing
    /// a lease that has already expired or been taken over does nothing.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn release<'a>(&'a self, lease: &'a Lease) -> BoxFuture<'a, Result<(), StoreError>>;

    /// The live lease on `key`, or `None` when nobody holds it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn current<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Lease>, StoreError>>;
}

#[cfg(test)]
mod tests {
    use rda_base::time::secs;
    use rda_rt::test::TestClock;

    use super::*;

    const TTL: Duration = Duration::from_secs(30);

    fn lease() -> Lease {
        Lease::new("a", "me", 1, Wall::UNIX_EPOCH)
    }

    fn at(seconds: u64) -> Boot {
        Boot::ZERO + secs(seconds)
    }

    #[test]
    fn a_hold_counts_from_the_request() {
        let mut hold = Hold::new(lease(), at(100), TTL);
        assert_eq!(hold.renew_at(), at(110));
        assert_eq!(hold.fence_at(), at(118));
        assert!(hold.is_live(at(117)));
        assert_eq!(hold.time_left(at(117)), secs(1));
        assert!(!hold.is_live(at(118)));
        assert_eq!(hold.time_left(at(200)), Duration::ZERO);

        // Sent at 110 s: whenever the answer came, that is what counts.
        let renewal = hold.renewed(at(110), TTL, Ok(lease()));
        assert!(matches!(renewal, Renewal::Held));
        assert_eq!(hold.asked(), at(110));
        assert_eq!(hold.fence_at(), at(128));
    }

    #[test]
    fn a_renewal_may_change_the_time_to_live() {
        let mut hold = Hold::new(lease(), at(0), TTL);
        let _ = hold.renewed(at(10), TTL * 10, Ok(lease()));
        assert_eq!(hold.renew_at(), at(110));
        assert_eq!(hold.fence_at(), at(190));
    }

    #[test]
    fn a_failed_renewal_leaves_the_hold_as_it_was() {
        let mut hold = Hold::new(lease(), at(0), TTL);
        let down = Err(StoreError::unavailable("down"));
        assert!(matches!(
            hold.renewed(at(10), TTL, down),
            Renewal::Failed(_)
        ));
        assert!(hold.is_live(at(17)) && !hold.is_live(at(18)));
        let taken = Err(StoreError::conflict("taken over"));
        assert!(matches!(hold.renewed(at(12), TTL, taken), Renewal::Lost(_)));
    }

    #[test]
    fn the_longest_time_to_live_does_not_overflow() {
        let hold = Hold::new(lease(), at(1), Duration::MAX);
        assert!(hold.is_live(at(1_000_000)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_suspend_uses_the_time_up() {
        let clock = TestClock::new(Wall::from_unix_millis(0));
        let hold = Hold::new(lease(), clock.boot(), TTL);
        let start = clock.mono();
        let suspended = clock.clone();
        let suspend = async move {
            suspended.sleep(secs(5)).await;
            suspended.suspend(secs(10));
        };
        tokio::join!(hold.fenced(&clock), suspend);
        // 5 s awake, 10 s suspended and 3 s awake again.
        assert_eq!(clock.mono().saturating_duration_since(start), secs(8));
        assert!(!hold.is_live(clock.boot()));
    }
}
