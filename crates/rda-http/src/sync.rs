//! Minimal executor-independent channels for the rate limiter actor.
//!
//! `rda-http` must not depend on a particular runtime, so it cannot use
//! tokio's channels. These two are all the actor needs: a one-shot reply and an
//! unbounded mailbox with a single receiver.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::PoisonError;
#[cfg(not(all(test, rda_loom)))]
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

#[cfg(all(test, rda_loom))]
use loom::sync::{Arc, Mutex, MutexGuard};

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
    /// How many [`Mailbox`]es share the queue. Counted here and not by the
    /// `Arc`, whose count goes down only after the last code of a handle
    /// ran: a consumer woken by that code could still see the handle, and
    /// nothing would wake it again.
    handles: usize,
}

/// An unbounded multi-producer, single-consumer queue. Cloning gives another
/// producer handle; the consumer is whoever calls [`poll_recv`](Self::poll_recv).
pub(crate) struct Mailbox<T>(Arc<Mutex<Queue<T>>>);

impl<T> Clone for Mailbox<T> {
    fn clone(&self) -> Self {
        lock(&self.0).handles += 1;
        Self(Arc::clone(&self.0))
    }
}

/// Wakes the consumer when a handle goes away, so it can notice that it holds
/// the last one ([`Mailbox::is_finished`]).
impl<T> Drop for Mailbox<T> {
    fn drop(&mut self) {
        let waker = {
            let mut queue = lock(&self.0);
            queue.handles -= 1;
            queue.waker.take()
        };
        if let Some(waker) = waker {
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
            handles: 1,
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

    /// Whether nothing is queued and nobody else can push: this is the only
    /// handle left. Both at once, as the last other handle may push after
    /// the consumer found the queue empty.
    pub(crate) fn is_finished(&self) -> bool {
        let queue = lock(&self.0);
        queue.handles == 1 && queue.items.is_empty()
    }

    /// Closes the mailbox and returns what was still queued. Later pushes fail.
    pub(crate) fn close(&self) -> Vec<T> {
        let mut queue = lock(&self.0);
        queue.closed = true;
        queue.items.drain(..).collect()
    }
}

#[cfg(all(test, not(rda_loom)))]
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

/// Tries every order in which the threads can run.
#[cfg(all(test, rda_loom))]
mod loom_tests {
    use std::future::poll_fn;

    use loom::future::block_on;
    use loom::thread;

    use super::*;

    /// Receives like the rate limiter task: until no other handle is left.
    async fn drain(mailbox: Mailbox<u8>) -> Vec<u8> {
        let mut got = Vec::new();
        loop {
            let item = poll_fn(|cx| {
                if let Poll::Ready(item) = mailbox.poll_recv(cx) {
                    return Poll::Ready(Some(item));
                }
                if mailbox.is_finished() {
                    return Poll::Ready(None);
                }
                Poll::Pending
            })
            .await;
            match item {
                Some(item) => got.push(item),
                None => return got,
            }
        }
    }

    #[test]
    fn the_consumer_ends_after_the_last_handle_and_misses_nothing() {
        loom::model(|| {
            let mailbox = Mailbox::new();
            let producers: Vec<_> = [1, 2]
                .into_iter()
                .map(|item| {
                    let mailbox = mailbox.clone();
                    thread::spawn(move || mailbox.push(item).unwrap())
                })
                .collect();
            let mut got = block_on(drain(mailbox));
            got.sort_unstable();
            assert_eq!(got, [1, 2]);
            for producer in producers {
                producer.join().unwrap();
            }
        });
    }

    #[test]
    fn an_item_is_handled_or_given_back_when_the_mailbox_closes() {
        loom::model(|| {
            let mailbox = Mailbox::new();
            let producer = {
                let mailbox = mailbox.clone();
                thread::spawn(move || mailbox.push(1).is_ok())
            };
            let left = mailbox.close();
            let queued = producer.join().unwrap();
            assert_eq!(left.len(), usize::from(queued));
        });
    }

    #[test]
    fn a_reply_arrives_or_comes_back_to_the_sender() {
        loom::model(|| {
            let (sender, receiver) = oneshot();
            let answering = thread::spawn(move || sender.send(5));
            assert_eq!(block_on(receiver), Some(5));
            assert_eq!(answering.join().unwrap(), Ok(()));
        });
        loom::model(|| {
            // The value is dropped exactly once, whoever holds it last.
            let value = Arc::new(());
            let (sender, receiver) = oneshot();
            let sent = Arc::clone(&value);
            let answering = thread::spawn(move || drop(sender.send(sent)));
            drop(receiver);
            answering.join().unwrap();
            assert_eq!(Arc::strong_count(&value), 1);
        });
    }

    #[test]
    fn a_receiver_learns_that_nobody_will_answer() {
        loom::model(|| {
            let (sender, receiver) = oneshot::<u8>();
            let gone = thread::spawn(move || drop(sender));
            assert_eq!(block_on(receiver), None);
            gone.join().unwrap();
        });
    }
}
