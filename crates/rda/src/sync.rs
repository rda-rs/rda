//! Async primitives that work on every runtime.
//!
//! The command framework runs on tokio in a gateway bot and on the
//! JavaScript event loop on wasm32, where tokio is not part of the build.
//! Its locks, permits and one-shot channels therefore come from here:
//! `async-lock` for the mutex and the semaphore, `event-listener` for
//! notifications, and a small one-shot channel of our own. None of them
//! needs a runtime to wake its waiters.

use std::future::Future;
use std::pin::pin;
use std::task::Poll;

use rda_base::rt::{MaybeSend, MaybeSync};

pub(crate) use async_lock::{
    Mutex, MutexGuardArc as OwnedMutexGuard, Semaphore, SemaphoreGuardArc as OwnedSemaphorePermit,
};
pub(crate) use event_listener::Event;

/// The task tracker of the target: tokio's on native targets, the
/// JavaScript event loop's on wasm32.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use rda_rt::tokio::TaskTracker;
#[cfg(target_arch = "wasm32")]
pub(crate) use rda_rt::wasm::TaskTracker;

/// The cancellation token of the target's task tracker.
#[cfg(all(feature = "framework", not(target_arch = "wasm32")))]
pub(crate) use rda_rt::tokio::Cancellation;
#[cfg(all(feature = "framework", target_arch = "wasm32"))]
pub(crate) use rda_rt::wasm::Cancellation;

/// The system clock of the target.
#[cfg(all(feature = "http-mode", not(target_arch = "wasm32")))]
pub(crate) use rda_rt::tokio::RealClock as SystemClock;
#[cfg(all(feature = "http-mode", target_arch = "wasm32"))]
pub(crate) use rda_rt::wasm::WasmClock as SystemClock;

/// A value of any type shared between tasks: `Send + Sync` on native
/// targets, where tasks move between threads; unbounded on wasm32.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type SharedAny = dyn std::any::Any + Send + Sync;
/// A value of any type shared between tasks: `Send + Sync` on native
/// targets, where tasks move between threads; unbounded on wasm32.
#[cfg(target_arch = "wasm32")]
pub(crate) type SharedAny = dyn std::any::Any;

/// A closure stored behind `dyn` and called from several tasks: `Send +
/// Sync` on native targets only, like [`MaybeSend`]. As a supertrait
/// those bounds carry over to `dyn SharedFn<..>`.
pub(crate) trait SharedFn<A, R>: Fn(A) -> R + MaybeSend + MaybeSync {}

impl<A, R, F: Fn(A) -> R + MaybeSend + MaybeSync> SharedFn<A, R> for F {}

/// [`SharedFn`] for closures of two arguments.
pub(crate) trait SharedFn2<A, B, R>: Fn(A, B) -> R + MaybeSend + MaybeSync {}

impl<A, B, R, F: Fn(A, B) -> R + MaybeSend + MaybeSync> SharedFn2<A, B, R> for F {}

/// A closure stored behind `dyn` and called once, maybe on another
/// thread: `Send` on native targets only.
pub(crate) trait SendFnOnce<A, R>: FnOnce(A) -> R + MaybeSend {}

impl<A, R, F: FnOnce(A) -> R + MaybeSend> SendFnOnce<A, R> for F {}

/// Which of two futures finished first; see [`first`].
#[derive(Debug)]
pub(crate) enum Either<A, B> {
    /// The first future.
    Left(A),
    /// The second future.
    Right(B),
}

/// Runs `left` and `right` together until one finishes, then drops the
/// other. `left` is polled first, so it wins when both are ready.
pub(crate) async fn first<A: Future, B: Future>(left: A, right: B) -> Either<A::Output, B::Output> {
    let mut left = pin!(left);
    let mut right = pin!(right);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(value) = left.as_mut().poll(cx) {
            return Poll::Ready(Either::Left(value));
        }
        right.as_mut().poll(cx).map(Either::Right)
    })
    .await
}

/// A channel for exactly one value.
pub(crate) mod oneshot {
    use std::fmt;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::task::{Context, Poll, Waker};

    /// The sender was dropped without sending.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct Closed;

    struct State<T> {
        value: Option<T>,
        sender_gone: bool,
        receiver_gone: bool,
        waker: Option<Waker>,
    }

    type Shared<T> = Arc<Mutex<State<T>>>;

    fn lock<T>(shared: &Shared<T>) -> MutexGuard<'_, State<T>> {
        shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A connected sender and receiver.
    pub(crate) fn channel<T>() -> (Sender<T>, Receiver<T>) {
        let shared = Arc::new(Mutex::new(State {
            value: None,
            sender_gone: false,
            receiver_gone: false,
            waker: None,
        }));
        (
            Sender(Arc::clone(&shared)),
            Receiver {
                shared,
                terminated: false,
            },
        )
    }

    /// Sends the one value.
    pub(crate) struct Sender<T>(Shared<T>);

    impl<T> Sender<T> {
        /// Sends `value`, or gives it back when the receiver is gone.
        pub(crate) fn send(self, value: T) -> Result<(), T> {
            let waker = {
                let mut state = lock(&self.0);
                if state.receiver_gone {
                    return Err(value);
                }
                state.value = Some(value);
                state.waker.take()
            };
            if let Some(waker) = waker {
                waker.wake();
            }
            Ok(())
        }
    }

    impl<T> Drop for Sender<T> {
        fn drop(&mut self) {
            let waker = {
                let mut state = lock(&self.0);
                state.sender_gone = true;
                state.waker.take()
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        }
    }

    impl<T> fmt::Debug for Sender<T> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("Sender").finish_non_exhaustive()
        }
    }

    /// Receives the one value: await it, or take it with
    /// [`try_recv`](Self::try_recv).
    pub(crate) struct Receiver<T> {
        shared: Shared<T>,
        terminated: bool,
    }

    // Only the HTTP endpoint looks into a receiver it stopped awaiting.
    #[cfg_attr(not(feature = "http-mode"), allow(dead_code))]
    impl<T> Receiver<T> {
        /// The value if it was sent; [`Closed`] when it was not (yet).
        pub(crate) fn try_recv(&mut self) -> Result<T, Closed> {
            let value = lock(&self.shared).value.take();
            if value.is_some() {
                self.terminated = true;
            }
            value.ok_or(Closed)
        }

        /// Whether awaiting the receiver has completed, with the value or
        /// with [`Closed`]: it must not be awaited again.
        #[cfg(test)]
        pub(crate) fn is_terminated(&self) -> bool {
            self.terminated
        }
    }

    impl<T> Future for Receiver<T> {
        type Output = Result<T, Closed>;

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            let this = self.get_mut();
            let mut state = lock(&this.shared);
            if let Some(value) = state.value.take() {
                this.terminated = true;
                return Poll::Ready(Ok(value));
            }
            if state.sender_gone {
                this.terminated = true;
                return Poll::Ready(Err(Closed));
            }
            state.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }

    impl<T> Drop for Receiver<T> {
        fn drop(&mut self) {
            let mut state = lock(&self.shared);
            state.receiver_gone = true;
            state.waker = None;
        }
    }

    impl<T> fmt::Debug for Receiver<T> {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("Receiver")
                .field("terminated", &self.terminated)
                .finish_non_exhaustive()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_sent_value_arrives_once() {
        let (sender, mut receiver) = oneshot::channel();
        assert_eq!(
            receiver.try_recv(),
            Err(oneshot::Closed),
            "nothing sent yet"
        );
        let waiting = tokio::spawn(async move {
            let value = (&mut receiver).await;
            (value, receiver.is_terminated())
        });
        tokio::task::yield_now().await;
        assert_eq!(sender.send(7), Ok(()));
        assert_eq!(waiting.await.unwrap(), (Ok(7), true));
    }

    #[tokio::test]
    async fn a_dropped_sender_closes_and_a_dropped_receiver_refuses() {
        let (sender, receiver) = oneshot::channel::<u8>();
        drop(sender);
        assert_eq!(receiver.await, Err(oneshot::Closed));

        let (sender, receiver) = oneshot::channel();
        drop(receiver);
        assert_eq!(sender.send(1), Err(1));
    }

    #[test]
    fn try_recv_takes_a_value_sent_before() {
        let (sender, mut receiver) = oneshot::channel();
        sender.send("a").unwrap();
        assert!(!receiver.is_terminated());
        assert_eq!(receiver.try_recv(), Ok("a"));
        assert!(receiver.is_terminated());
    }

    #[tokio::test]
    async fn first_prefers_the_left_future_and_drops_the_loser() {
        let both = first(async { 1 }, async { 2 }).await;
        assert!(matches!(both, Either::Left(1)));
        let right = first(std::future::pending::<()>(), async { 2 }).await;
        assert!(matches!(right, Either::Right(2)));
    }
}
