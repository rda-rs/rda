//! Minimal executor-independent channels for the rate limiter actor.
//!
//! `rda-http` must not depend on a particular runtime, so it cannot use
//! tokio's channels. These two are all the actor needs: a one-shot reply and an
//! unbounded mailbox with a single receiver.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Every update under these locks is a single assignment or push, so a panic
    // cannot leave the state half-written.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Slot<T> {
    value: Option<T>,
    waker: Option<Waker>,
    sender_gone: bool,
    receiver_gone: bool,
}

/// Creates a one-shot channel.
pub(crate) fn oneshot<T>() -> (Sender<T>, Receiver<T>) {
    let slot = Arc::new(Mutex::new(Slot {
        value: None,
        waker: None,
        sender_gone: false,
        receiver_gone: false,
    }));
    (Sender(Arc::clone(&slot)), Receiver(slot))
}

/// The sending half of [`oneshot`].
pub(crate) struct Sender<T>(Arc<Mutex<Slot<T>>>);

impl<T> Sender<T> {
    /// Sends `value`; gives it back when the receiver is gone.
    pub(crate) fn send(self, value: T) -> Result<(), T> {
        let mut slot = lock(&self.0);
        if slot.receiver_gone {
            return Err(value);
        }
        slot.value = Some(value);
        if let Some(waker) = slot.waker.take() {
            waker.wake();
        }
        Ok(())
    }

    /// Whether the receiver has been dropped.
    pub(crate) fn is_closed(&self) -> bool {
        lock(&self.0).receiver_gone
    }
}

impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        let mut slot = lock(&self.0);
        slot.sender_gone = true;
        if let Some(waker) = slot.waker.take() {
            waker.wake();
        }
    }
}

/// The receiving half of [`oneshot`]: resolves to the value, or `None` when
/// the sender was dropped without sending.
pub(crate) struct Receiver<T>(Arc<Mutex<Slot<T>>>);

impl<T> Future for Receiver<T> {
    type Output = Option<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<T>> {
        let mut slot = lock(&self.0);
        if let Some(value) = slot.value.take() {
            return Poll::Ready(Some(value));
        }
        if slot.sender_gone {
            return Poll::Ready(None);
        }
        slot.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

impl<T> Drop for Receiver<T> {
    fn drop(&mut self) {
        lock(&self.0).receiver_gone = true;
    }
}

struct Queue<T> {
    items: VecDeque<T>,
    waker: Option<Waker>,
    closed: bool,
}

/// An unbounded multi-producer, single-consumer queue. Cloning gives another
/// producer handle; the consumer is whoever calls [`poll_recv`](Self::poll_recv).
pub(crate) struct Mailbox<T>(Arc<Mutex<Queue<T>>>);

impl<T> Clone for Mailbox<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// Wakes the consumer when a handle goes away, so it can notice that it holds
/// the last one ([`Mailbox::is_last`]).
impl<T> Drop for Mailbox<T> {
    fn drop(&mut self) {
        if let Some(waker) = lock(&self.0).waker.take() {
            waker.wake();
        }
    }
}

impl<T> Mailbox<T> {
    /// An empty, open mailbox.
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(Queue {
            items: VecDeque::new(),
            waker: None,
            closed: false,
        })))
    }

    /// Queues `item`; gives it back when the mailbox is closed.
    pub(crate) fn push(&self, item: T) -> Result<(), T> {
        let mut queue = lock(&self.0);
        if queue.closed {
            return Err(item);
        }
        queue.items.push_back(item);
        if let Some(waker) = queue.waker.take() {
            waker.wake();
        }
        Ok(())
    }

    /// Takes the next item, or registers the consumer's waker.
    pub(crate) fn poll_recv(&self, cx: &mut Context<'_>) -> Poll<T> {
        let mut queue = lock(&self.0);
        match queue.items.pop_front() {
            Some(item) => Poll::Ready(item),
            None => {
                queue.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }

    /// Whether this is the only handle left, so no one else can push.
    pub(crate) fn is_last(&self) -> bool {
        Arc::strong_count(&self.0) == 1
    }

    /// Closes the mailbox and returns what was still queued. Later pushes fail.
    pub(crate) fn close(&self) -> Vec<T> {
        let mut queue = lock(&self.0);
        queue.closed = true;
        queue.items.drain(..).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poll<F: Future + Unpin>(future: &mut F) -> Poll<F::Output> {
        Pin::new(future).poll(&mut Context::from_waker(Waker::noop()))
    }

    #[test]
    fn oneshot_delivers_or_reports_the_missing_side() {
        let (sender, mut receiver) = oneshot();
        assert!(poll(&mut receiver).is_pending());
        sender.send(5).unwrap();
        assert_eq!(poll(&mut receiver), Poll::Ready(Some(5)));

        let (sender, mut receiver) = oneshot::<u8>();
        drop(sender);
        assert_eq!(poll(&mut receiver), Poll::Ready(None));

        let (sender, receiver) = oneshot();
        drop(receiver);
        assert!(sender.is_closed());
        assert_eq!(sender.send(1), Err(1));
    }

    #[test]
    fn mailbox_is_fifo_until_closed() {
        let mailbox = Mailbox::new();
        let cx = &mut Context::from_waker(Waker::noop());
        assert!(mailbox.poll_recv(cx).is_pending());
        mailbox.clone().push(1).unwrap();
        mailbox.push(2).unwrap();
        assert_eq!(mailbox.poll_recv(cx), Poll::Ready(1));
        assert_eq!(mailbox.close(), vec![2]);
        assert_eq!(mailbox.push(3), Err(3));
    }
}
