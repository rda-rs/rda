//! Runs file work on the runtime's blocking pool and hands the result back
//! to the awaiting task.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};

use rda_base::rt::{BoxFuture, Runtime};

use crate::StoreError;

/// Runs `work` on `runtime`'s blocking pool and resolves to its result.
///
/// The work starts at once and always runs to its end: dropping the future
/// does not cancel it, only its result is dropped then (on the blocking
/// pool, once the work is done).
pub(crate) fn run<T, F>(
    runtime: &Arc<dyn Runtime>,
    work: F,
) -> BoxFuture<'static, Result<T, StoreError>>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, StoreError> + Send + 'static,
{
    let (sender, receiver) = oneshot();
    // The handle is dropped: the work runs to completion detached.
    drop(runtime.spawn_blocking(Box::new(move || sender.send(work()))));
    Box::pin(receiver)
}

struct Slot<T> {
    value: Option<Result<T, StoreError>>,
    closed: bool,
    waker: Option<Waker>,
}

/// The sending half of [`oneshot`].
struct Sender<T>(Arc<Mutex<Slot<T>>>);
struct Receiver<T>(Arc<Mutex<Slot<T>>>);

fn oneshot<T>() -> (Sender<T>, Receiver<T>) {
    let slot = Arc::new(Mutex::new(Slot {
        value: None,
        closed: false,
        waker: None,
    }));
    (Sender(Arc::clone(&slot)), Receiver(slot))
}

impl<T> Sender<T> {
    fn send(self, value: Result<T, StoreError>) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).value = Some(value);
        // Dropping `self` closes the slot and wakes the receiver.
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        slot.closed = true;
        if let Some(waker) = slot.waker.take() {
            waker.wake();
        }
    }
}

impl<T> Future for Receiver<T> {
    type Output = Result<T, StoreError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(value) = slot.value.take() {
            return Poll::Ready(value);
        }
        if slot.closed {
            // The work was dropped without sending: it panicked, or the
            // runtime shut down before running it.
            return Poll::Ready(Err(StoreError::unavailable(
                "the storage operation stopped before it finished (it panicked or the \
                 runtime shut down)",
            )));
        }
        slot.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}
