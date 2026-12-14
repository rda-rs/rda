//! [`QueueSignals`] and [`QueueListener`]: the wake-up signal of
//! [`QueueStore::listen`](crate::queue::QueueStore::listen).

use std::collections::HashMap;
use std::fmt;
use std::future::poll_fn;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Poll, Waker};

/// The wake-up signals of a backend's queues: the backend calls
/// [`notify`](Self::notify) when jobs were added to a queue, and workers
/// wait on the [`QueueListener`]s it hands out from
/// [`QueueStore::listen`](crate::queue::QueueStore::listen).
///
/// A signal is a hint, not a message: it carries no job, several signals
/// before a listener looks are seen as one, and a signal to a queue
/// nobody listens to is dropped. It needs no runtime; the listener's
/// future is woken by whichever task sends the signal.
///
/// Cloning gives another handle to the same signals.
///
/// # Examples
///
/// ```
/// use rda_store::queue::QueueSignals;
///
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() {
/// let signals = QueueSignals::new();
/// let mut listener = signals.listen("emails");
/// signals.notify("emails");
/// // The signal was sent after `listen`, so this completes at once.
/// listener.notified().await;
/// # }
/// ```
#[derive(Clone, Default)]
pub struct QueueSignals {
    inner: Arc<Mutex<Channels>>,
}

#[derive(Default)]
struct Channels {
    /// The channels of the queues that have listeners.
    queues: HashMap<Box<str>, Channel>,
    /// The ID of the next listener.
    next_id: u64,
}

#[derive(Default)]
struct Channel {
    /// How many signals were sent; a listener has missed one while this
    /// differs from the count it saw last.
    sent: u64,
    /// How many listeners the queue has; the channel goes with the last.
    listeners: usize,
    /// The wakers of listeners waiting now, by listener ID.
    waiting: Vec<(u64, Waker)>,
}

impl Channel {
    fn signal(&mut self) {
        self.sent = self.sent.wrapping_add(1);
        for (_, waker) in self.waiting.drain(..) {
            waker.wake();
        }
    }
}

impl QueueSignals {
    /// Signals without listeners.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Channels> {
        // Every update leaves the map consistent, so a panic elsewhere
        // while it was held does not matter.
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Wakes the listeners of `queue`: jobs were added to it, or became
    /// due earlier than before.
    pub fn notify(&self, queue: &str) {
        if let Some(channel) = self.lock().queues.get_mut(queue) {
            channel.signal();
        }
    }

    /// Wakes every listener of every queue, for a backend that may have
    /// missed signals (its notification connection was lost and is back):
    /// the workers look at their queues once more.
    pub fn notify_all(&self) {
        for channel in self.lock().queues.values_mut() {
            channel.signal();
        }
    }

    /// A listener for the signals of `queue` sent from now on.
    pub fn listen(&self, queue: &str) -> QueueListener {
        let mut channels = self.lock();
        let id = channels.next_id;
        channels.next_id += 1;
        let channel = channels.queues.entry(queue.into()).or_default();
        channel.listeners += 1;
        QueueListener {
            seen: channel.sent,
            signals: self.clone(),
            queue: queue.into(),
            id,
        }
    }
}

impl fmt::Debug for QueueSignals {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let channels = self.lock();
        f.debug_struct("QueueSignals")
            .field("queues", &channels.queues.len())
            .finish()
    }
}

/// Wakes a worker when jobs may have been added to a queue, from
/// [`QueueStore::listen`](crate::queue::QueueStore::listen) (or
/// [`QueueSignals::listen`] in a backend).
///
/// A worker sleeps until the queue's next due job
/// ([`next_due`](crate::queue::QueueStore::next_due)) *or* until
/// [`notified`](Self::notified) completes, whichever comes first, and then
/// claims again. It still bounds its sleep by a poll interval: signals can
/// be lost (a broken connection), and a backend need not signal every
/// change.
pub struct QueueListener {
    signals: QueueSignals,
    queue: Box<str>,
    id: u64,
    /// The signal count this listener has seen.
    seen: u64,
}

impl QueueListener {
    /// The queue this listener waits on.
    pub fn queue(&self) -> &str {
        &self.queue
    }

    /// Completes once a signal was sent for the queue since the listener
    /// was made or since `notified` last completed. Signals in between
    /// count as one. Cancel-safe: dropping the future loses no signal.
    pub async fn notified(&mut self) {
        poll_fn(|cx| {
            let mut channels = self.signals.lock();
            let Some(channel) = channels.queues.get_mut(&*self.queue) else {
                return Poll::Pending;
            };
            if channel.sent != self.seen {
                self.seen = channel.sent;
                channel.waiting.retain(|(id, _)| *id != self.id);
                return Poll::Ready(());
            }
            match channel.waiting.iter_mut().find(|(id, _)| *id == self.id) {
                Some((_, waker)) => waker.clone_from(cx.waker()),
                None => channel.waiting.push((self.id, cx.waker().clone())),
            }
            Poll::Pending
        })
        .await;
    }
}

impl Drop for QueueListener {
    fn drop(&mut self) {
        let mut channels = self.signals.lock();
        if let Some(channel) = channels.queues.get_mut(&*self.queue) {
            channel.listeners -= 1;
            channel.waiting.retain(|(id, _)| *id != self.id);
            if channel.listeners == 0 {
                channels.queues.remove(&*self.queue);
            }
        }
    }
}

impl fmt::Debug for QueueListener {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueueListener")
            .field("queue", &self.queue)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::future::Future;
    use std::pin::pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Wake};

    use super::*;

    struct Count(AtomicUsize);

    impl Wake for Count {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn poll(future: &mut std::pin::Pin<&mut impl Future<Output = ()>>, waker: &Waker) -> bool {
        future
            .as_mut()
            .poll(&mut Context::from_waker(waker))
            .is_ready()
    }

    #[test]
    fn listeners_see_signals_sent_after_they_listen() {
        let signals = QueueSignals::new();
        signals.notify("a"); // nobody listens: dropped
        let mut a = signals.listen("a");
        let mut b = signals.listen("b");
        let count = Arc::new(Count(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&count));
        {
            let mut waiting = pin!(a.notified());
            assert!(!poll(&mut waiting, &waker));
            assert!(!poll(&mut waiting, &waker), "polling twice registers once");
            signals.notify("b");
            assert_eq!(count.0.load(Ordering::SeqCst), 0, "another queue");
            signals.notify("a");
            signals.notify("a");
            assert_eq!(count.0.load(Ordering::SeqCst), 1);
            assert!(poll(&mut waiting, &waker));
        }
        // Two signals count as one.
        assert!(!poll(&mut pin!(a.notified()), &waker));
        // A signal sent while nobody polled is kept until the next wait.
        signals.notify_all();
        assert!(poll(&mut pin!(a.notified()), &waker));
        assert!(poll(&mut pin!(b.notified()), &waker));
        assert_eq!(a.queue(), "a");
    }

    #[test]
    fn the_last_listener_removes_its_channel() {
        let signals = QueueSignals::new();
        let one = signals.listen("q");
        let two = signals.listen("q");
        drop(one);
        assert_eq!(signals.lock().queues.len(), 1);
        drop(two);
        assert!(signals.lock().queues.is_empty());
        assert!(format!("{signals:?}").contains("queues: 0"));
    }
}
