//! Tracked tasks and cooperative cancellation on the JavaScript event loop.
//!
//! The same contract as the tokio module's tracker: every task belongs to
//! one [`TaskTracker`] and sees a [`Cancellation`] from one tree, and
//! shutdown cancels the tree, then waits for the tracker to empty with a
//! deadline. In addition, [`TaskTracker::wait`] completes once no task is
//! running without stopping anything: a serverless platform keeps the
//! request alive on it (Cloudflare Workers' `waitUntil`).
//!
//! The bookkeeping is plain Rust and runs on any executor; only
//! [`TaskTracker::spawn`] needs the JavaScript event loop.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

#[cfg(target_arch = "wasm32")]
use rda_base::rt::{MaybeSend, Runtime, TaskHandle};
use rda_base::time::Clock;

/// Locks `mutex`, recovering the data of a panicked holder: every state
/// here stays consistent between statements.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wakers of the futures waiting for one event, removable when a waiting
/// future is dropped first.
#[derive(Default)]
struct Waiters {
    next: u64,
    wakers: HashMap<u64, Waker>,
}

impl Waiters {
    /// Stores `waker` under `key`, allocating a key on the first call.
    fn register(&mut self, key: &mut Option<u64>, waker: &Waker) {
        let id = *key.get_or_insert_with(|| {
            self.next += 1;
            self.next
        });
        match self.wakers.get_mut(&id) {
            Some(stored) if stored.will_wake(waker) => {}
            _ => {
                self.wakers.insert(id, waker.clone());
            }
        }
    }

    fn remove(&mut self, key: Option<u64>) {
        if let Some(id) = key {
            self.wakers.remove(&id);
        }
    }

    fn take(&mut self) -> Vec<Waker> {
        self.wakers.drain().map(|(_, waker)| waker).collect()
    }
}

#[derive(Default)]
struct NodeState {
    cancelled: bool,
    children: Vec<Weak<Node>>,
    waiters: Waiters,
}

#[derive(Default)]
struct Node {
    state: Mutex<NodeState>,
}

/// A node in a cancellation tree.
///
/// Cancelling a node cancels all of its children (created with
/// [`child`](Self::child)), but not its parent. Tasks check it at their
/// suspension points with [`cancelled`](Self::cancelled) and stop on their
/// own: cancellation is cooperative, nothing is aborted.
///
/// Cloning gives another handle to the same node.
#[derive(Clone, Default)]
pub struct Cancellation(Arc<Node>);

impl Cancellation {
    /// A new root node, not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// A child node: cancelled when `self` is, and cancellable on its own
    /// without affecting `self`. The child of a cancelled node starts
    /// cancelled.
    #[must_use]
    pub fn child(&self) -> Self {
        let child = Arc::new(Node::default());
        let mut parent = lock(&self.0.state);
        if parent.cancelled {
            lock(&child.state).cancelled = true;
        } else {
            // Dropped children are pruned when the list doubles, so a
            // long-lived parent of short-lived children stays small.
            if parent.children.len() >= 16 && parent.children.len().is_power_of_two() {
                parent.children.retain(|child| child.strong_count() > 0);
            }
            parent.children.push(Arc::downgrade(&child));
        }
        Self(child)
    }

    /// Cancels this node and all of its descendants. Calling it again does
    /// nothing.
    pub fn cancel(&self) {
        let mut pending = vec![Arc::clone(&self.0)];
        while let Some(node) = pending.pop() {
            let (wakers, children) = {
                let mut state = lock(&node.state);
                if state.cancelled {
                    continue;
                }
                state.cancelled = true;
                (state.waiters.take(), std::mem::take(&mut state.children))
            };
            // Woken outside the lock: a woken future may poll at once.
            wakers.into_iter().for_each(Waker::wake);
            pending.extend(children.iter().filter_map(Weak::upgrade));
        }
    }

    /// Whether this node has been cancelled, directly or through an
    /// ancestor.
    pub fn is_cancelled(&self) -> bool {
        lock(&self.0.state).cancelled
    }

    /// Completes when this node is cancelled; immediately if it already is.
    pub fn cancelled(&self) -> impl Future<Output = ()> + use<> {
        Cancelled {
            node: Arc::clone(&self.0),
            key: None,
        }
    }

    /// Runs `future` until it completes or this node is cancelled,
    /// whichever comes first. Returns `None` when cancelled; `future` is
    /// then dropped.
    pub async fn run_until_cancelled<F: Future>(&self, future: F) -> Option<F::Output> {
        let mut cancelled = std::pin::pin!(self.cancelled());
        let mut future = std::pin::pin!(future);
        std::future::poll_fn(|cx| {
            if cancelled.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            future.as_mut().poll(cx).map(Some)
        })
        .await
    }
}

impl fmt::Debug for Cancellation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cancellation")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// The future of [`Cancellation::cancelled`].
struct Cancelled {
    node: Arc<Node>,
    key: Option<u64>,
}

impl Future for Cancelled {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        let mut state = lock(&this.node.state);
        if state.cancelled {
            return Poll::Ready(());
        }
        state.waiters.register(&mut this.key, cx.waker());
        Poll::Pending
    }
}

impl Drop for Cancelled {
    fn drop(&mut self) {
        lock(&self.node.state).waiters.remove(self.key);
    }
}

/// The shutdown deadline passed while tasks were still running.
///
/// Returned by [`TaskTracker::shutdown`]. The tasks were asked to stop but
/// did not finish in time; they keep running on the event loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ShutdownTimeout {
    /// How many tasks were still running at the deadline.
    pub remaining: usize,
}

impl fmt::Display for ShutdownTimeout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} task(s) did not stop before the shutdown deadline; \
             a task is probably not checking its cancellation",
            self.remaining
        )
    }
}

impl std::error::Error for ShutdownTimeout {}

#[derive(Default)]
struct Count {
    running: usize,
    /// Waiting for `running` to reach zero.
    idle: Waiters,
}

/// Owns a group of tasks and stops them together.
///
/// Tasks started with [`spawn`](Self::spawn) are counted until they finish
/// or are aborted. [`shutdown`](Self::shutdown) cancels the tracker's
/// [`Cancellation`] tree and waits for the running tasks, up to a deadline;
/// [`wait`](Self::wait) waits for them without cancelling anything.
///
/// Cloning gives another handle to the same tracker.
#[derive(Clone)]
pub struct TaskTracker {
    /// The counts its tasks are part of: its own first, then those of the
    /// trackers it is a [`child`](Self::child) of.
    counts: Vec<Arc<Mutex<Count>>>,
    root: Cancellation,
}

impl Default for TaskTracker {
    fn default() -> Self {
        Self {
            counts: vec![Arc::default()],
            root: Cancellation::new(),
        }
    }
}

impl TaskTracker {
    /// An empty tracker with a fresh cancellation tree.
    pub fn new() -> Self {
        Self::default()
    }

    /// A tracker for a part of this one's tasks, such as those of one
    /// request: its tasks count in both, and shutting this one down stops
    /// them too, but [`shutdown`](Self::shutdown) and [`wait`](Self::wait)
    /// of the child concern only its own.
    #[must_use]
    pub fn child(&self) -> Self {
        let mut counts = vec![Arc::default()];
        counts.extend(self.counts.iter().cloned());
        Self {
            counts,
            root: self.root.child(),
        }
    }

    /// The root of this tracker's cancellation tree. Give tasks a
    /// [`child`](Cancellation::child) of it.
    pub fn cancellation(&self) -> &Cancellation {
        &self.root
    }

    /// Starts `future` as a tracked task on the JavaScript event loop.
    ///
    /// After [`shutdown`](Self::shutdown) has begun the task still starts
    /// (it should see its cancellation at once) and is still waited for.
    /// Aborting it through the returned handle counts it as finished.
    #[cfg(target_arch = "wasm32")]
    pub fn spawn<F>(&self, future: F) -> TaskHandle
    where
        F: Future<Output = ()> + MaybeSend + 'static,
    {
        super::WasmRuntime.spawn(Box::pin(self.track(future)))
    }

    /// Runs `work` as a tracked task on the next turn of the event loop;
    /// there are no threads on wasm32, so keep it short.
    #[cfg(target_arch = "wasm32")]
    pub fn spawn_blocking<W>(&self, work: W) -> TaskHandle
    where
        W: FnOnce() + MaybeSend + 'static,
    {
        self.spawn(async move { work() })
    }

    /// Wraps `future` so it counts as running from now until it completes
    /// or is dropped.
    pub(crate) fn track<F: Future>(&self, future: F) -> Tracked<F> {
        for count in &self.counts {
            lock(count).running += 1;
        }
        Tracked {
            future,
            _guard: Running(self.counts.clone()),
        }
    }

    /// How many tracked tasks are still running.
    pub fn len(&self) -> usize {
        lock(&self.counts[0]).running
    }

    /// Whether no tracked task is running.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Completes as soon as no tracked task is running; immediately when
    /// none is. Nothing is cancelled: hand it to the platform's "keep
    /// alive until" hook (Cloudflare Workers' `waitUntil`) so work that
    /// continues after a response can finish.
    pub fn wait(&self) -> impl Future<Output = ()> + use<> {
        Idle {
            count: Arc::clone(&self.counts[0]),
            key: None,
        }
    }

    /// Cancels every task, then waits until all of them have finished or
    /// `allowance` has passed on `clock`.
    ///
    /// Calling it again cancels nothing new and waits again.
    ///
    /// # Errors
    ///
    /// Returns [`ShutdownTimeout`] when tasks are still running at the
    /// deadline.
    pub async fn shutdown(
        &self,
        clock: &dyn Clock,
        allowance: Duration,
    ) -> Result<(), ShutdownTimeout> {
        self.root.cancel();
        let mut deadline = clock.sleep(allowance);
        let mut finished = std::pin::pin!(self.wait());
        std::future::poll_fn(|cx| {
            if finished.as_mut().poll(cx).is_ready() {
                Poll::Ready(Ok(()))
            } else if Pin::new(&mut deadline).poll(cx).is_ready() {
                Poll::Ready(Err(ShutdownTimeout {
                    remaining: self.len(),
                }))
            } else {
                Poll::Pending
            }
        })
        .await
    }
}

impl fmt::Debug for TaskTracker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TaskTracker")
            .field("running", &self.len())
            .field("cancelled", &self.root.is_cancelled())
            .finish()
    }
}

/// Counts one task as running while it lives.
struct Running(Vec<Arc<Mutex<Count>>>);

impl Drop for Running {
    fn drop(&mut self) {
        for count in &self.0 {
            let wakers = {
                let mut count = lock(count);
                count.running -= 1;
                if count.running == 0 {
                    count.idle.take()
                } else {
                    Vec::new()
                }
            };
            wakers.into_iter().for_each(Waker::wake);
        }
    }
}

pin_project_lite::pin_project! {
    /// A future counted by a [`TaskTracker`]; see [`TaskTracker::track`].
    pub(crate) struct Tracked<F> {
        #[pin]
        future: F,
        _guard: Running,
    }
}

impl<F: Future> Future for Tracked<F> {
    type Output = F::Output;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        self.project().future.poll(cx)
    }
}

/// The future of [`TaskTracker::wait`].
struct Idle {
    count: Arc<Mutex<Count>>,
    key: Option<u64>,
}

impl Future for Idle {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        let mut count = lock(&this.count);
        if count.running == 0 {
            return Poll::Ready(());
        }
        count.idle.register(&mut this.key, cx.waker());
        Poll::Pending
    }
}

impl Drop for Idle {
    fn drop(&mut self) {
        lock(&self.count).idle.remove(self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicBool, Ordering};

    /// Polls `future` once with a waker that records whether it was woken.
    fn poll_once<F: Future + Unpin>(future: &mut F, woken: &Arc<AtomicBool>) -> Poll<F::Output> {
        struct Flag(Arc<AtomicBool>);
        impl std::task::Wake for Flag {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let waker = Waker::from(Arc::new(Flag(Arc::clone(woken))));
        Pin::new(future).poll(&mut Context::from_waker(&waker))
    }

    #[test]
    fn cancelling_a_node_cancels_its_descendants_only() {
        let root = Cancellation::new();
        let child = root.child();
        let grandchild = child.child();
        let sibling = root.child();
        child.cancel();
        assert!(child.is_cancelled());
        assert!(grandchild.is_cancelled());
        assert!(!root.is_cancelled());
        assert!(!sibling.is_cancelled());
        root.cancel();
        assert!(sibling.is_cancelled());
        assert!(root.child().is_cancelled(), "born cancelled");
    }

    #[test]
    fn cancelled_wakes_its_waiter_and_forgets_dropped_ones() {
        let root = Cancellation::new();
        let woken = Arc::new(AtomicBool::new(false));
        let mut waiting = Box::pin(root.child().cancelled());
        assert!(poll_once(&mut waiting, &woken).is_pending());
        let mut dropped = Box::pin(root.cancelled());
        assert!(poll_once(&mut dropped, &Arc::default()).is_pending());
        drop(dropped);
        assert_eq!(lock(&root.0.state).waiters.wakers.len(), 0);
        root.cancel();
        assert!(woken.load(Ordering::SeqCst));
        assert!(poll_once(&mut waiting, &woken).is_ready());
    }

    #[test]
    fn dropped_children_are_pruned() {
        let root = Cancellation::new();
        for _ in 0..1000 {
            drop(root.child());
        }
        assert!(lock(&root.0.state).children.len() <= 32);
    }

    #[test]
    fn a_child_tracker_stops_alone_and_counts_in_its_parent() {
        let parent = TaskTracker::new();
        let (child, other) = (parent.child(), parent.child());
        let task = child.track(std::future::pending::<()>());
        assert_eq!((parent.len(), child.len(), other.len()), (1, 1, 0));
        child.cancellation().cancel();
        assert!(!parent.cancellation().is_cancelled());
        assert!(!other.cancellation().is_cancelled());
        assert!(!parent.child().cancellation().is_cancelled());
        let woken = Arc::new(AtomicBool::new(false));
        let mut idle = Box::pin(parent.wait());
        assert!(poll_once(&mut idle, &woken).is_pending());
        drop(task);
        assert!(woken.load(Ordering::SeqCst));
        assert!(parent.is_empty() && child.is_empty());
        parent.cancellation().cancel();
        assert!(other.cancellation().is_cancelled());
    }

    #[tokio::test]
    async fn run_until_cancelled_returns_none_once_cancelled() {
        let cancel = Cancellation::new();
        assert_eq!(cancel.run_until_cancelled(async { 7 }).await, Some(7));
        cancel.cancel();
        assert_eq!(
            cancel
                .run_until_cancelled(std::future::pending::<()>())
                .await,
            None
        );
    }

    #[test]
    fn a_tracked_future_counts_until_it_ends_or_is_dropped() {
        let tracker = TaskTracker::new();
        let woken = Arc::new(AtomicBool::new(false));
        let mut idle = Box::pin(tracker.wait());
        assert!(poll_once(&mut idle, &woken).is_ready(), "nothing runs");

        let mut done = Box::pin(tracker.track(async {}));
        let pending = tracker.track(std::future::pending::<()>());
        assert_eq!(tracker.len(), 2);
        let mut idle = Box::pin(tracker.wait());
        assert!(poll_once(&mut idle, &woken).is_pending());
        assert!(poll_once(&mut done, &Arc::default()).is_ready());
        drop(done);
        assert_eq!(tracker.len(), 1);
        assert!(!woken.load(Ordering::SeqCst));
        drop(pending);
        assert!(tracker.is_empty());
        assert!(woken.load(Ordering::SeqCst));
        assert!(poll_once(&mut idle, &woken).is_ready());
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_cancels_and_waits_until_the_deadline() {
        let clock = crate::tokio::RealClock::new();
        let tracker = TaskTracker::new();
        let cancel = tracker.cancellation().child();
        let polite = tokio::spawn(tracker.track(async move { cancel.cancelled().await }));
        tokio::task::yield_now().await;
        assert_eq!(
            tracker.shutdown(&clock, Duration::from_secs(1)).await,
            Ok(())
        );
        polite.await.unwrap();

        let stubborn = tokio::spawn(tracker.track(std::future::pending::<()>()));
        tokio::task::yield_now().await;
        assert_eq!(
            tracker.shutdown(&clock, Duration::from_secs(1)).await,
            Err(ShutdownTimeout { remaining: 1 })
        );
        stubborn.abort();
    }
}
