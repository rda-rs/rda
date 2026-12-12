//! [`IdentifyQueue`]: who may open a new gateway session next.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::{Clock, Mono, Sleep};

/// How often one identify bucket may start a session.
// discord: discord-api-docs developers/events/gateway.mdx, "Session Start
// Limit" / max_concurrency: one IDENTIFY per bucket every 5 seconds.
pub const IDENTIFY_INTERVAL: Duration = Duration::from_secs(5);

/// Paces IDENTIFY: grants each shard permission to start a new gateway
/// session, at most one per identify bucket every [`IDENTIFY_INTERVAL`].
///
/// Discord groups shards into `max_concurrency` buckets by
/// `shard_id % max_concurrency` and lets each bucket identify once every five
/// seconds; identifying faster closes the connection. All shards that share a
/// bot token must use one queue: in a single process, one
/// [`MemoryIdentifyQueue`]; across processes, a shared backend.
///
/// Resuming a session does not go through the queue.
pub trait IdentifyQueue: MaybeSend + MaybeSync + 'static {
    /// Waits until `shard` may identify. Requests in one bucket are granted
    /// in the order they were made.
    ///
    /// Dropping the returned future gives up the place in line, so cancelling
    /// a shard (for example at shutdown) never blocks the shards behind it.
    ///
    /// # Errors
    ///
    /// [`IdentifyError`] when a shared backend cannot be reached; the
    /// in-memory queue never fails.
    fn acquire(&self, shard: u32) -> BoxFuture<'_, Result<(), IdentifyError>>;
}

/// An [`IdentifyQueue`] backend could not grant a permit.
#[derive(Debug)]
pub struct IdentifyError {
    message: String,
}

impl IdentifyError {
    /// An error with a message saying what went wrong.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for IdentifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the identify queue is unavailable: {}", self.message)
    }
}

impl std::error::Error for IdentifyError {}

/// The in-process [`IdentifyQueue`], for bots whose shards all run in one
/// process.
///
/// It keeps one line per bucket and a time per bucket before which the next
/// shard may not go. It runs no task of its own: waiting shards are woken by
/// the shard ahead of them or by the clock.
///
/// # Examples
///
/// ```no_run
/// # async fn run(clock: std::sync::Arc<dyn rda_base::time::Clock>) {
/// use rda_store::identify::{IdentifyQueue, MemoryIdentifyQueue};
///
/// // `max_concurrency` comes from `GET /gateway/bot`.
/// let queue = MemoryIdentifyQueue::new(clock, 1);
/// queue.acquire(0).await.unwrap(); // now
/// queue.acquire(1).await.unwrap(); // five seconds later
/// # }
/// ```
pub struct MemoryIdentifyQueue {
    clock: Arc<dyn Clock>,
    buckets: Mutex<Vec<Bucket>>,
}

struct Bucket {
    /// The ticket the next request gets.
    next_ticket: u64,
    /// The ticket whose turn it is.
    head: u64,
    /// Tickets given up before their turn.
    cancelled: BTreeSet<u64>,
    /// Wakers of tickets waiting for their turn.
    wakers: BTreeMap<u64, Waker>,
    /// The earliest time the head may go.
    open_at: Mono,
}

impl Bucket {
    /// Moves past the head and any cancelled tickets, waking the new head.
    fn advance(&mut self) {
        self.head += 1;
        while self.cancelled.remove(&self.head) {
            self.head += 1;
        }
        if let Some(waker) = self.wakers.remove(&self.head) {
            waker.wake();
        }
    }
}

impl MemoryIdentifyQueue {
    /// A queue with `max_concurrency` buckets (from `GET /gateway/bot`; a
    /// value of 0 is treated as 1), timed by `clock`.
    pub fn new(clock: Arc<dyn Clock>, max_concurrency: u16) -> Self {
        let start = Mono::from_nanos(0);
        let buckets = (0..max_concurrency.max(1))
            .map(|_| Bucket {
                next_ticket: 0,
                head: 0,
                cancelled: BTreeSet::new(),
                wakers: BTreeMap::new(),
                open_at: start,
            })
            .collect();
        Self {
            clock,
            buckets: Mutex::new(buckets),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Bucket>> {
        self.buckets.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl IdentifyQueue for MemoryIdentifyQueue {
    fn acquire(&self, shard: u32) -> BoxFuture<'_, Result<(), IdentifyError>> {
        let mut buckets = self.lock();
        let count = u32::try_from(buckets.len()).unwrap_or(u32::MAX);
        let index = usize::try_from(shard % count).unwrap_or(0);
        let bucket = &mut buckets[index];
        let ticket = bucket.next_ticket;
        bucket.next_ticket += 1;
        drop(buckets);
        Box::pin(Acquire {
            queue: self,
            index,
            ticket,
            sleep: None,
            done: false,
        })
    }
}

impl fmt::Debug for MemoryIdentifyQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MemoryIdentifyQueue")
            .field("buckets", &self.lock().len())
            .finish_non_exhaustive()
    }
}

/// One shard's wait for its turn.
struct Acquire<'a> {
    queue: &'a MemoryIdentifyQueue,
    index: usize,
    ticket: u64,
    sleep: Option<Sleep>,
    done: bool,
}

impl Future for Acquire<'_> {
    type Output = Result<(), IdentifyError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        loop {
            let deadline = {
                let mut buckets = self.queue.lock();
                let bucket = &mut buckets[self.index];
                if bucket.head != self.ticket {
                    bucket.wakers.insert(self.ticket, cx.waker().clone());
                    return Poll::Pending;
                }
                let now = self.queue.clock.mono();
                if now >= bucket.open_at {
                    bucket.open_at = now.saturating_add(IDENTIFY_INTERVAL);
                    bucket.advance();
                    drop(buckets);
                    self.done = true;
                    return Poll::Ready(Ok(()));
                }
                bucket.open_at
            };
            let this = &mut *self;
            let sleep = match &mut this.sleep {
                Some(sleep) => {
                    sleep.reset(deadline);
                    sleep
                }
                None => this.sleep.insert(this.queue.clock.sleep_until(deadline)),
            };
            if Pin::new(sleep).poll(cx).is_pending() {
                return Poll::Pending;
            }
        }
    }
}

impl Drop for Acquire<'_> {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let mut buckets = self.queue.lock();
        let bucket = &mut buckets[self.index];
        bucket.wakers.remove(&self.ticket);
        if bucket.head == self.ticket {
            // Our turn passes to the next in line without using the slot.
            bucket.advance();
        } else {
            bucket.cancelled.insert(self.ticket);
        }
    }
}
