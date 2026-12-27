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

/// How many items [`Mailbox::push_later`] leaves for a consumer that does
/// not wait for them. Past it the consumer is woken to take them.
const LEFT_WAITING: usize = 32;

struct Queue<T> {
    items: VecDeque<T>,
    waker: Option<Waker>,
    /// Whether the consumer wants to be woken for every item, also for one
    /// that can wait.
    eager: bool,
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

/// Wakes the consumer when only its own handle is left, so it can notice
/// that ([`Mailbox::is_finished`]).
impl<T> Drop for Mailbox<T> {
    fn drop(&mut self) {
        let waker = {
            let mut queue = lock(&self.0);
            queue.handles -= 1;
            if queue.handles == 1 {
                queue.waker.take()
            } else {
                None
            }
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
            eager: true,
            closed: false,
            handles: 1,
        })))
    }

    /// Queues `item`; gives it back when the mailbox is closed.
    pub(crate) fn push(&self, item: T) -> Result<(), T> {
        self.queue(item, true)
    }

    /// Like [`push`](Self::push), for an item that matters only to the items
    /// after it: a consumer that said so ([`poll_recv`](Self::poll_recv))
    /// is not woken and takes it together with the next [`push`](Self::push).
    pub(crate) fn push_later(&self, item: T) -> Result<(), T> {
        self.queue(item, false)
    }

    fn queue(&self, item: T, urgent: bool) -> Result<(), T> {
        let mut queue = lock(&self.0);
        if queue.closed {
            return Err(item);
        }
        queue.items.push_back(item);
        if (urgent || queue.eager || queue.items.len() > LEFT_WAITING)
            && let Some(waker) = queue.waker.take()
        {
            waker.wake();
        }
        Ok(())
    }

    /// Takes the next item, or registers the consumer's waker. `eager` is
    /// whether the consumer also wants to be woken for an item that can
    /// wait ([`push_later`](Self::push_later)).
    pub(crate) fn poll_recv(&self, cx: &mut Context<'_>, eager: bool) -> Poll<T> {
        let mut queue = lock(&self.0);
        match queue.items.pop_front() {
            Some(item) => Poll::Ready(item),
            None => {
                queue.eager = eager;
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::Wake;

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
        assert!(mailbox.poll_recv(cx, true).is_pending());
        mailbox.clone().push(1).unwrap();
        mailbox.push(2).unwrap();
        assert_eq!(mailbox.poll_recv(cx, true), Poll::Ready(1));
        assert_eq!(mailbox.close(), vec![2]);
        assert_eq!(mailbox.push(3), Err(3));
        assert_eq!(mailbox.push_later(3), Err(3));
    }

    /// Counts how often it was woken.
    struct Woken(AtomicUsize);

    impl Wake for Woken {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn an_item_that_can_wait_wakes_only_an_eager_consumer() {
        let woken = Arc::new(Woken(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&woken));
        let cx = &mut Context::from_waker(&waker);
        let count = || woken.0.load(Ordering::Relaxed);
        let mailbox = Mailbox::new();

        assert!(mailbox.poll_recv(cx, true).is_pending());
        mailbox.push_later(1).unwrap();
        assert_eq!(count(), 1);
        assert_eq!(mailbox.poll_recv(cx, true), Poll::Ready(1));

        assert!(mailbox.poll_recv(cx, false).is_pending());
        mailbox.push_later(2).unwrap();
        assert_eq!(count(), 1, "taken with the next item");
        mailbox.push(3).unwrap();
        assert_eq!(count(), 2);
        assert_eq!(mailbox.poll_recv(cx, false), Poll::Ready(2));
        assert_eq!(mailbox.poll_recv(cx, false), Poll::Ready(3));
    }

    #[test]
    fn items_that_can_wait_do_not_pile_up() {
        let woken = Arc::new(Woken(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&woken));
        let cx = &mut Context::from_waker(&waker);
        let mailbox = Mailbox::new();
        assert!(mailbox.poll_recv(cx, false).is_pending());
        for item in 0..LEFT_WAITING {
            mailbox.push_later(item).unwrap();
        }
        assert_eq!(woken.0.load(Ordering::Relaxed), 0);
        mailbox.push_later(LEFT_WAITING).unwrap();
        assert_eq!(woken.0.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn the_consumer_is_woken_when_only_its_own_handle_is_left() {
        let woken = Arc::new(Woken(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&woken));
        let cx = &mut Context::from_waker(&waker);
        let mailbox = Mailbox::<u8>::new();
        let (first, second) = (mailbox.clone(), mailbox.clone());
        assert!(mailbox.poll_recv(cx, false).is_pending());
        drop(first);
        assert_eq!(woken.0.load(Ordering::Relaxed), 0);
        assert!(!mailbox.is_finished());
        drop(second);
        assert_eq!(woken.0.load(Ordering::Relaxed), 1);
        assert!(mailbox.is_finished());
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
    async fn drain(mailbox: Mailbox<u8>, eager: bool) -> Vec<u8> {
        let mut got = Vec::new();
        loop {
            let item = poll_fn(|cx| {
                if let Poll::Ready(item) = mailbox.poll_recv(cx, eager) {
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
            let mut got = block_on(drain(mailbox, true));
            got.sort_unstable();
            assert_eq!(got, [1, 2]);
            for producer in producers {
                producer.join().unwrap();
            }
        });
    }

    #[test]
    fn an_item_that_can_wait_is_taken_with_the_next_or_at_the_end() {
        loom::model(|| {
            let mailbox = Mailbox::new();
            let producers: Vec<_> = [false, true]
                .into_iter()
                .map(|urgent| {
                    let mailbox = mailbox.clone();
                    thread::spawn(move || {
                        if urgent {
                            mailbox.push(2).unwrap();
                        } else {
                            mailbox.push_later(1).unwrap();
                        }
                    })
                })
                .collect();
            let mut got = block_on(drain(mailbox, false));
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
