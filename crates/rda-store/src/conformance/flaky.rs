//! [`FlakyLeases`]: leases that fail on demand.

use std::fmt;
use std::future::{pending, ready};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend};
use rda_base::time::Clock;

use crate::StoreError;
use crate::lease::{Lease, LeaseStore};

/// A call of [`LeaseStore`], to say which one [`FlakyLeases`] answers
/// differently.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LeaseCall {
    /// [`LeaseStore::acquire`].
    Acquire,
    /// [`LeaseStore::renew`].
    Renew,
    /// [`LeaseStore::release`].
    Release,
    /// [`LeaseStore::current`], which fenced writes check their lease with.
    Current,
}

/// How [`FlakyLeases`] answers a call.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum LeaseAnswer {
    /// Like the store behind it.
    #[default]
    Normal,
    /// Like the store behind it, which does its work at once, but the answer
    /// arrives this much later: a slow network, or a store under load. A
    /// lease then has less time left than its TTL when the caller learns of
    /// it.
    Late(Duration),
    /// With an [unavailable](crate::StoreErrorKind::Unavailable) error; the
    /// call does not reach the store. The caller may try again.
    Unavailable,
    /// With a [conflict](crate::StoreErrorKind::Conflict); the call does not
    /// reach the store. For a renewal it says that the lease is lost.
    Conflict,
    /// Not at all, as over a connection that broke without either side
    /// noticing; the call does not reach the store. The future never
    /// completes.
    Never,
}

/// A [`LeaseStore`] that passes its calls on to another one, and fails, is
/// late or stays silent when a test tells it to.
///
/// Code that works under a lease has to stop before the lease can run out,
/// whatever the store does meanwhile. Run it on this store to see that it
/// does: make the renewals fail for a while, or not come back at all.
///
/// Every call is answered [normally](LeaseAnswer::Normal) until
/// [`answer`](Self::answer) or [`answer_for`](Self::answer_for) says
/// otherwise. The answer is chosen when the call is made: a call that waits
/// already keeps waiting after a change.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
///
/// use rda_base::time::{Wall, secs};
/// use rda_rt::test::TestClock;
/// use rda_store::conformance::{FlakyLeases, LeaseAnswer, LeaseCall};
/// use rda_store::{LeaseStore, Memory};
///
/// # #[tokio::main(flavor = "current_thread", start_paused = true)]
/// # async fn main() -> Result<(), rda_store::StoreError> {
/// let clock = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
/// let leases = FlakyLeases::new(Arc::new(Memory::new(clock.clone())), clock);
/// let lease = leases.acquire("report", "me", secs(30)).await?.unwrap();
///
/// leases.answer(LeaseCall::Renew, LeaseAnswer::Unavailable);
/// assert!(leases.renew(&lease, secs(30)).await.is_err());
///
/// leases.answer(LeaseCall::Renew, LeaseAnswer::Normal);
/// assert!(leases.renew(&lease, secs(30)).await.is_ok());
/// # Ok(())
/// # }
/// ```
pub struct FlakyLeases {
    inner: Arc<dyn LeaseStore>,
    clock: Arc<dyn Clock>,
    plan: Mutex<Vec<Planned>>,
}

/// The answer to one call, for one key or for all.
struct Planned {
    call: LeaseCall,
    key: Option<Box<str>>,
    answer: LeaseAnswer,
}

impl FlakyLeases {
    /// The leases of `inner`. [Late](LeaseAnswer::Late) answers wait on
    /// `clock`, which is usually the clock of `inner` too.
    pub fn new(inner: Arc<dyn LeaseStore>, clock: Arc<dyn Clock>) -> Self {
        Self {
            inner,
            clock,
            plan: Mutex::default(),
        }
    }

    /// Answers `call` with `answer` from now on, except for the keys that
    /// have an answer of their own (see [`answer_for`](Self::answer_for)).
    pub fn answer(&self, call: LeaseCall, answer: LeaseAnswer) {
        self.plan(call, None, answer);
    }

    /// Answers `call` for the lease `key` with `answer` from now on,
    /// whatever [`answer`](Self::answer) says about the other leases.
    pub fn answer_for(&self, key: &str, call: LeaseCall, answer: LeaseAnswer) {
        self.plan(call, Some(key), answer);
    }

    fn plan(&self, call: LeaseCall, key: Option<&str>, answer: LeaseAnswer) {
        let mut plan = self.plan.lock().unwrap_or_else(PoisonError::into_inner);
        plan.retain(|planned| planned.call != call || planned.key.as_deref() != key);
        plan.push(Planned {
            call,
            key: key.map(Into::into),
            answer,
        });
    }

    /// The answer to `call` for `key`: its own, or else the one for all.
    fn planned(&self, call: LeaseCall, key: &str) -> LeaseAnswer {
        let plan = self.plan.lock().unwrap_or_else(PoisonError::into_inner);
        let of = |key: Option<&str>| {
            plan.iter()
                .find(|planned| planned.call == call && planned.key.as_deref() == key)
                .map(|planned| planned.answer)
        };
        of(Some(key)).or_else(|| of(None)).unwrap_or_default()
    }

    /// Answers `call` for `key` as planned; `pass` makes the call.
    fn call<'a, T: MaybeSend + 'a>(
        &'a self,
        call: LeaseCall,
        key: &str,
        pass: impl FnOnce() -> BoxFuture<'a, Result<T, StoreError>>,
    ) -> BoxFuture<'a, Result<T, StoreError>> {
        match self.planned(call, key) {
            LeaseAnswer::Normal => pass(),
            LeaseAnswer::Late(by) => {
                let passed = pass();
                Box::pin(async move {
                    let result = passed.await;
                    self.clock.sleep(by).await;
                    result
                })
            }
            LeaseAnswer::Unavailable => Box::pin(ready(Err(StoreError::unavailable(
                "the test made the store unavailable",
            )))),
            LeaseAnswer::Conflict => Box::pin(ready(Err(StoreError::conflict(
                "the test made the lease a lost one",
            )))),
            LeaseAnswer::Never => Box::pin(pending()),
        }
    }
}

impl fmt::Debug for FlakyLeases {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FlakyLeases").finish_non_exhaustive()
    }
}

impl LeaseStore for FlakyLeases {
    fn acquire<'a>(
        &'a self,
        key: &'a str,
        owner: &'a str,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
        self.call(LeaseCall::Acquire, key, || {
            self.inner.acquire(key, owner, ttl)
        })
    }

    fn renew<'a>(
        &'a self,
        lease: &'a Lease,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Lease, StoreError>> {
        self.call(LeaseCall::Renew, &lease.key, || {
            self.inner.renew(lease, ttl)
        })
    }

    fn release<'a>(&'a self, lease: &'a Lease) -> BoxFuture<'a, Result<(), StoreError>> {
        self.call(LeaseCall::Release, &lease.key, || self.inner.release(lease))
    }

    fn current<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
        self.call(LeaseCall::Current, key, || self.inner.current(key))
    }
}

#[cfg(test)]
mod tests {
    use rda_base::time::{Wall, secs};
    use rda_rt::test::TestClock;

    use super::*;
    use crate::Memory;

    const TTL: Duration = Duration::from_secs(30);

    fn leases() -> (TestClock, FlakyLeases) {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let memory = Arc::new(Memory::new(Arc::new(clock.clone())));
        let leases = FlakyLeases::new(memory, Arc::new(clock.clone()));
        (clock, leases)
    }

    #[tokio::test(start_paused = true)]
    async fn it_is_a_lease_store_until_told_otherwise() {
        let (clock, leases) = leases();
        crate::conformance::lease(&leases, |by| {
            let clock = clock.clone();
            async move { clock.advance(by).await }
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_lease_runs_from_the_request() {
        let (clock, leases) = leases();
        leases.answer(LeaseCall::Acquire, LeaseAnswer::Late(secs(20)));
        let start = clock.mono();
        let lease = leases.acquire("a", "me", TTL).await.unwrap().unwrap();
        assert_eq!(clock.mono().saturating_duration_since(start), secs(20));
        let left = lease.expires_at.as_unix_millis() - clock.wall().as_unix_millis();
        assert_eq!(left, 10_000);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_for_one_key_leaves_the_others_alone() {
        let (clock, leases) = leases();
        let a = leases.acquire("a", "me", TTL).await.unwrap().unwrap();
        let b = leases.acquire("b", "me", TTL).await.unwrap().unwrap();
        leases.answer_for("a", LeaseCall::Renew, LeaseAnswer::Never);
        tokio::select! {
            answer = leases.renew(&a, TTL) => panic!("answered: {answer:?}"),
            () = clock.sleep(TTL / 2) => {}
        }
        leases.renew(&b, TTL).await.unwrap();
        leases.answer(LeaseCall::Renew, LeaseAnswer::Conflict);
        assert!(leases.renew(&b, TTL).await.unwrap_err().is_conflict());
        leases.answer_for("a", LeaseCall::Renew, LeaseAnswer::Normal);
        leases.renew(&a, TTL).await.unwrap();
    }
}
