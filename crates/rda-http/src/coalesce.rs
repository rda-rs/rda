//! In-flight `GET` coalescing (single-flight).
//!
//! When many tasks ask for the same resource at once (300 event handlers in a
//! raid all fetching the same member), only the first request goes to Discord;
//! the others wait for its outcome and receive a clone of it.
//!
//! # Cancellation
//!
//! The request is not owned by the caller that started it. It is a shared
//! future stored in a [`Flight`], and whichever waiter is polled next drives
//! it. When the first caller is dropped mid-request, the next waiter that is
//! woken continues the same request where it stopped, so no request is sent
//! twice and no waiter is left without an answer. Only when every waiter is
//! gone is the flight dropped, which cancels the request: nobody wants its
//! result any more.
//!
//! This design needs no task spawning, so it works on any executor and does
//! not require the client to keep a runtime handle.
//!
//! # Priority
//!
//! A flight goes with the most urgent [`Priority`] of the callers that
//! joined it: a `Realtime` handler that joins a `Background` job's lookup
//! raises the shared request to `Realtime`. The request reads its
//! [`SharedPriority`] whenever it next passes the rate limiter, so a raise
//! takes effect on its next attempt, not while it already waits in line.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll, Wake, Waker};

use rda_base::rt::BoxFuture;

use crate::client::{Priority, RawResponse};
use crate::error::HttpError;
use crate::route::RouteKind;

/// The outcome every waiter of one flight receives.
pub(crate) type Outcome = Result<RawResponse, HttpError>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Every update under these locks is a single assignment, insert or
    // removal, so a panic cannot leave the state half-written.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What makes two `GET` requests identical: route kind, real path and query.
///
/// The method is not part of the key because only `GET` requests are
/// coalesced. The auth identity is covered twice over: the map lives in one
/// client, which holds one bot token, and the [`RouteKind`] separates
/// requests sent with that token (`Standard`) from requests authorized by a
/// token in the path (`Webhook`, `Interaction`), whose path then differs per
/// token.
///
/// `path` is the real path and may contain a webhook or interaction token,
/// so the key has no `Debug` impl and is never logged.
#[derive(PartialEq, Eq, Hash)]
pub(crate) struct FlightKey {
    pub(crate) kind: RouteKind,
    pub(crate) path: String,
    pub(crate) query: String,
}

type Map = HashMap<FlightKey, Weak<Flight>>;

/// The priority of a request that may be raised while it is under way: the
/// most urgent priority any caller of a flight asked for.
#[derive(Debug)]
pub(crate) struct SharedPriority(AtomicU8);

impl SharedPriority {
    pub(crate) fn new(priority: Priority) -> Self {
        Self(AtomicU8::new(rank(priority)))
    }

    /// The most urgent priority asked for so far.
    pub(crate) fn get(&self) -> Priority {
        match self.0.load(Ordering::Relaxed) {
            0 => Priority::Interaction,
            1 => Priority::Realtime,
            2 => Priority::Background,
            _ => Priority::Bulk,
        }
    }

    /// Raises the priority to `priority` if that is more urgent.
    pub(crate) fn raise(&self, priority: Priority) {
        self.0.fetch_min(rank(priority), Ordering::Relaxed);
    }
}

/// Lower is more urgent, in the order of [`Priority`]'s variants.
fn rank(priority: Priority) -> u8 {
    match priority {
        Priority::Interaction => 0,
        Priority::Realtime => 1,
        Priority::Background => 2,
        Priority::Bulk => 3,
    }
}

/// The in-flight `GET` requests of one client.
///
/// The map holds weak references: a flight lives exactly as long as some
/// caller is waiting on it.
#[derive(Default)]
pub(crate) struct Flights {
    map: Arc<Mutex<Map>>,
}

impl Flights {
    /// Joins the flight for `key` with `priority`, starting one with the
    /// future `start` returns if no live flight exists. `start` gets the
    /// flight's priority, which later callers may raise. Also tells whether
    /// the caller joined a flight already under way.
    pub(crate) fn join(
        &self,
        key: FlightKey,
        priority: Priority,
        start: impl FnOnce(Arc<SharedPriority>) -> BoxFuture<'static, Outcome>,
    ) -> (Waiter, bool) {
        let mut map = lock(&self.map);
        let existing = map.get(&key).and_then(Weak::upgrade);
        let joined = existing.is_some();
        let flight = match existing {
            Some(flight) => {
                flight.priority.raise(priority);
                flight
            }
            None => Arc::new_cyclic(|weak: &Weak<Flight>| {
                map.insert(
                    FlightKey {
                        kind: key.kind,
                        path: key.path.clone(),
                        query: key.query.clone(),
                    },
                    weak.clone(),
                );
                let shared = Arc::new(SharedPriority::new(priority));
                Flight {
                    key,
                    map: Arc::clone(&self.map),
                    state: Mutex::new(State::Idle(start(Arc::clone(&shared)))),
                    wakers: Arc::new(Wakers::default()),
                    next_id: AtomicUsize::new(0),
                    priority: shared,
                }
            }),
        };
        drop(map);
        let id = flight.next_id.fetch_add(1, Ordering::Relaxed);
        (Waiter { flight, id }, joined)
    }

    /// How many flights are tracked (live or not yet cleaned), for tests.
    #[cfg(test)]
    fn len(&self) -> usize {
        lock(&self.map).len()
    }
}

/// Where a flight's request stands.
enum State {
    /// Started and not finished; no waiter is polling it right now.
    Idle(BoxFuture<'static, Outcome>),
    /// A waiter has taken the future out and is polling it.
    Polling,
    /// Finished; every waiter gets a clone.
    Done(Outcome),
    /// The future panicked while being polled; waiters send their own
    /// request instead.
    Abandoned,
}

/// One coalesced request, shared by its waiters.
pub(crate) struct Flight {
    key: FlightKey,
    map: Arc<Mutex<Map>>,
    state: Mutex<State>,
    wakers: Arc<Wakers>,
    next_id: AtomicUsize,
    /// The priority the request goes with, shared with its future.
    priority: Arc<SharedPriority>,
}

impl Flight {
    /// Stops new callers from joining this flight. Only removes the map entry
    /// if it still points here: a newer flight for the same key may have
    /// replaced it.
    fn unlist(&self) {
        let mut map = lock(&self.map);
        if map
            .get(&self.key)
            .is_some_and(|entry| std::ptr::eq(entry.as_ptr(), self))
        {
            map.remove(&self.key);
        }
    }

    /// Records the outcome (or the abandonment) and wakes every waiter.
    fn finish(&self, state: State) {
        self.unlist();
        *lock(&self.state) = state;
        self.wakers.wake_all();
    }
}

impl Drop for Flight {
    /// The last waiter is gone: forget the flight so the next caller starts a
    /// new request. Dropping the state cancels an unfinished request.
    fn drop(&mut self) {
        self.unlist();
    }
}

/// The wakers of every waiter of one flight, keyed by waiter.
///
/// The shared future is polled with a waker that wakes them all, so whatever
/// waiter is still alive gets to drive the request on.
#[derive(Default)]
struct Wakers(Mutex<HashMap<usize, Waker>>);

impl Wakers {
    fn wake_all(&self) {
        let wakers: Vec<Waker> = lock(&self.0).drain().map(|(_, waker)| waker).collect();
        for waker in wakers {
            waker.wake();
        }
    }
}

impl Wake for Wakers {
    fn wake(self: Arc<Self>) {
        self.wake_all();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.wake_all();
    }
}

/// Marks the flight abandoned if polling its future panics, so the other
/// waiters do not wait forever on a future that no longer exists.
struct PanicGuard<'a>(Option<&'a Flight>);

impl Drop for PanicGuard<'_> {
    fn drop(&mut self) {
        if let Some(flight) = self.0 {
            flight.finish(State::Abandoned);
        }
    }
}

/// One caller's share of a flight. Resolves to the flight's outcome, or to
/// `None` when the flight was abandoned and the caller must send the request
/// itself.
pub(crate) struct Waiter {
    flight: Arc<Flight>,
    id: usize,
}

impl Future for Waiter {
    type Output = Option<Outcome>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let flight = &*self.flight;
        let mut future = {
            let mut state = lock(&flight.state);
            match &*state {
                State::Done(outcome) => return Poll::Ready(Some(outcome.clone())),
                State::Abandoned => return Poll::Ready(None),
                State::Polling => {
                    // Registered under the state lock, so the poller's
                    // `finish` cannot slip in between and miss this waker.
                    lock(&flight.wakers.0).insert(self.id, cx.waker().clone());
                    return Poll::Pending;
                }
                State::Idle(_) => {}
            }
            match std::mem::replace(&mut *state, State::Polling) {
                State::Idle(future) => future,
                _ => unreachable!("the state was checked to be idle under the same lock"),
            }
        };
        // Registered before polling: a wake from inside the poll then reaches
        // this waiter too and it polls again.
        lock(&flight.wakers.0).insert(self.id, cx.waker().clone());
        let shared = Waker::from(Arc::clone(&flight.wakers));
        let mut guard = PanicGuard(Some(flight));
        let poll = future.as_mut().poll(&mut Context::from_waker(&shared));
        guard.0 = None;
        match poll {
            Poll::Ready(outcome) => {
                flight.finish(State::Done(outcome.clone()));
                Poll::Ready(Some(outcome))
            }
            Poll::Pending => {
                *lock(&flight.state) = State::Idle(future);
                Poll::Pending
            }
        }
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        lock(&self.flight.wakers.0).remove(&self.id);
        // This waiter may have been woken to drive the request on and be
        // dropped instead of polling: that wake would be lost and the others
        // would wait forever. Pass it on; a spurious poll is harmless.
        let unfinished = matches!(*lock(&self.flight.state), State::Idle(_));
        if unfinished {
            self.flight.wakers.wake_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future::{pending, ready};
    use std::panic::{AssertUnwindSafe, catch_unwind};

    use super::*;

    fn key(path: &str) -> FlightKey {
        FlightKey {
            kind: RouteKind::Standard,
            path: path.to_owned(),
            query: String::new(),
        }
    }

    fn poll(waiter: &mut Waiter) -> Poll<Option<Outcome>> {
        Pin::new(waiter).poll(&mut Context::from_waker(Waker::noop()))
    }

    /// Joins at `Realtime`, dropping whether the flight existed.
    fn join(
        flights: &Flights,
        path: &str,
        start: impl FnOnce() -> BoxFuture<'static, Outcome>,
    ) -> Waiter {
        flights.join(key(path), Priority::Realtime, |_| start()).0
    }

    #[test]
    fn a_flight_goes_with_the_most_urgent_priority_of_its_callers() {
        let flights = Flights::default();
        let mut shared = None;
        let (first, joined) = flights.join(key("/a"), Priority::Background, |priority| {
            shared = Some(priority);
            Box::pin(pending())
        });
        assert!(!joined);
        let shared = shared.unwrap();
        assert_eq!(shared.get(), Priority::Background);
        let (bulk, joined) = flights.join(key("/a"), Priority::Bulk, |_| unreachable!());
        assert!(joined);
        assert_eq!(shared.get(), Priority::Background, "never lowered");
        let (realtime, _) = flights.join(key("/a"), Priority::Realtime, |_| unreachable!());
        assert_eq!(shared.get(), Priority::Realtime);
        let (_, joined) = flights.join(key("/b"), Priority::Bulk, |_| Box::pin(pending()));
        assert!(!joined, "another path is another flight");
        assert_eq!(shared.get(), Priority::Realtime);
        drop((first, bulk, realtime));
    }

    #[test]
    fn a_flight_is_forgotten_once_every_waiter_is_gone() {
        let flights = Flights::default();
        let mut first = join(&flights, "/a", || Box::pin(pending()));
        let mut second = join(&flights, "/a", || unreachable!("the flight exists"));
        assert!(poll(&mut first).is_pending());
        assert_eq!(flights.len(), 1);
        drop(first);
        assert!(poll(&mut second).is_pending(), "the second drives it on");
        drop(second);
        assert_eq!(flights.len(), 0);
        let mut fresh = join(&flights, "/a", || {
            Box::pin(ready(Err(HttpError::__unauthorized("GET /a"))))
        });
        assert!(matches!(poll(&mut fresh), Poll::Ready(Some(Err(_)))));
        assert_eq!(flights.len(), 0, "a finished flight is unlisted");
    }

    #[test]
    fn a_panicking_request_releases_the_other_waiters() {
        let flights = Flights::default();
        let mut first = join(&flights, "/a", || {
            Box::pin(async { panic!("a bug in the request") })
        });
        let mut second = join(&flights, "/a", || unreachable!("the flight exists"));
        let result = catch_unwind(AssertUnwindSafe(|| poll(&mut first)));
        assert!(result.is_err());
        assert!(matches!(poll(&mut second), Poll::Ready(None)));
        assert_eq!(flights.len(), 0);
    }
}
