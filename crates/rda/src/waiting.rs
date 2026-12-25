//! Knowing when a handler does nothing but wait for a user or an event.
//!
//! Whoever runs a handler gives it a [`Waits`] and polls it through
//! [`Waits::poll`]. The framework's own waits (`wait_for`, `collect`,
//! component and modal waits, and the prompts built on them) run inside
//! [`waiting`], which notes the wait on the handler it is polled in. The
//! runner can then take back what a handler should not hold while it
//! waits: its place among the running handlers, its key, its time limit.

use std::cell::RefCell;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rda_base::time::{Clock, Mono};

use crate::sync::{OwnedSemaphorePermit, Semaphore};

thread_local! {
    /// The waits of the handler being polled on this thread.
    static CURRENT: RefCell<Option<Arc<Waits>>> = const { RefCell::new(None) };
}

/// When the waits of a handler have to end, because its time is limited and
/// goes on while it waits.
#[derive(Clone)]
pub(crate) struct LastCall {
    pub(crate) at: Mono,
    pub(crate) clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for LastCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("LastCall").field(&self.at).finish()
    }
}

/// The waits of the handler this is called in, if it has any.
pub(crate) fn current() -> Option<Arc<Waits>> {
    CURRENT.with(|current| current.borrow().clone())
}

/// The waits of one handler.
#[derive(Debug, Default)]
pub(crate) struct Waits {
    /// How many waits are open now.
    open: AtomicU64,
    /// How many waits have ended.
    ended: AtomicU64,
    /// `None` when waiting costs the handler no time.
    last_call: Option<LastCall>,
}

impl Waits {
    /// Whether the handler waits now.
    pub(crate) fn is_open(&self) -> bool {
        self.open.load(Ordering::Relaxed) > 0
    }

    /// How many waits of the handler have ended so far.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn ended(&self) -> u64 {
        self.ended.load(Ordering::Relaxed)
    }

    /// Runs `work`, which polls the handler, with these waits current.
    pub(crate) fn poll<R>(self: &Arc<Self>, work: impl FnOnce() -> R) -> R {
        let previous = CURRENT.with(|current| current.replace(Some(Arc::clone(self))));
        let _restore = Restore(previous);
        work()
    }
}

/// Puts the previous waits back when dropped, also after a panic.
struct Restore(Option<Arc<Waits>>);

impl Drop for Restore {
    fn drop(&mut self) {
        let previous = self.0.take();
        drop(CURRENT.with(|current| current.replace(previous)));
    }
}

/// An open wait; dropping it ends the wait.
struct Open(Arc<Waits>);

impl Drop for Open {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::Relaxed);
        self.0.ended.fetch_add(1, Ordering::Relaxed);
    }
}

/// Runs `future`, a wait for a user or an event, noting it on the handler
/// it runs in. Outside a handler (a task of its own) it only runs.
pub(crate) async fn waiting<F: Future>(future: F) -> F::Output {
    let _open = current().map(|waits| {
        waits.open.fetch_add(1, Ordering::Relaxed);
        Open(waits)
    });
    future.await
}

/// `wanted`, shortened if the time of the handler it is called in would be
/// over before: a wait that ends by itself lets the handler go on, while one
/// that lasts to the end of the handler's time is dropped with it. Outside a
/// handler, `wanted`.
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
pub(crate) fn capped(wanted: Duration) -> Duration {
    let last_call = CURRENT.with(|current| {
        let current = current.borrow();
        current.as_ref()?.last_call.clone()
    });
    last_call.map_or(wanted, |LastCall { at, clock }| {
        wanted.min(at.saturating_duration_since(clock.mono()))
    })
}

/// Runs `handler`, which holds `permit` of `permits`, and gives the permit
/// back while the handler waits.
///
/// A handler that goes on takes a permit again if one is free and runs
/// without one otherwise: it was admitted before, the user it waited for is
/// there now, and other handlers may be waiting for a lock it holds.
///
/// Its waits end at `last_call` (see [`capped`]).
pub(crate) async fn without_permit_while_waiting<F: Future>(
    handler: F,
    permit: OwnedSemaphorePermit,
    permits: Arc<Semaphore>,
    last_call: Option<LastCall>,
) -> F::Output {
    let waits = Arc::new(Waits {
        last_call,
        ..Waits::default()
    });
    let mut permit = Some(permit);
    let mut handler = std::pin::pin!(handler);
    std::future::poll_fn(move |cx| {
        let polled = waits.poll(|| handler.as_mut().poll(cx));
        if polled.is_pending() {
            if waits.is_open() {
                permit = None;
            } else if permit.is_none() {
                permit = permits.try_acquire_arc();
            }
        }
        polled
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_counts_only_for_the_handler_it_is_polled_in() {
        let waits = Arc::new(Waits::default());
        let mut wait = Box::pin(waiting(std::future::pending::<()>()));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(waits.poll(|| wait.as_mut().poll(&mut cx)).is_pending());
        assert!(waits.is_open());
        drop(wait);
        assert!(!waits.is_open());
        assert_eq!(waits.ended(), 1);
        // Outside a handler nothing is noted.
        let mut wait = Box::pin(waiting(std::future::pending::<()>()));
        assert!(wait.as_mut().poll(&mut cx).is_pending());
        assert!(!waits.is_open());
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_is_no_longer_than_the_rest_of_its_handler() {
        let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
        let start = clock.mono();
        let waits = Arc::new(Waits {
            last_call: Some(LastCall {
                at: start.saturating_add(Duration::from_secs(60)),
                clock: Arc::new(clock),
            }),
            ..Waits::default()
        });
        let (short, long) = (Duration::from_secs(5), Duration::from_secs(300));
        assert_eq!(waits.poll(|| capped(short)), short);
        assert_eq!(waits.poll(|| capped(long)), Duration::from_secs(60));
        assert_eq!(capped(long), long, "nothing limits a task of its own");
    }

    #[test]
    fn a_permit_is_free_while_its_handler_waits() {
        let permits = Arc::new(Semaphore::new(1));
        let permit = permits.try_acquire_arc().unwrap();
        let (go, gone) = crate::sync::oneshot::channel::<()>();
        let handler = async move {
            let _ = waiting(gone).await;
            std::future::pending::<()>().await;
        };
        let mut running = Box::pin(without_permit_while_waiting(
            handler,
            permit,
            Arc::clone(&permits),
            None,
        ));
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(running.as_mut().poll(&mut cx).is_pending());
        drop(permits.try_acquire_arc().expect("the handler only waits"));
        go.send(()).unwrap();
        assert!(running.as_mut().poll(&mut cx).is_pending());
        assert!(permits.try_acquire_arc().is_none(), "it works again");
    }
}
