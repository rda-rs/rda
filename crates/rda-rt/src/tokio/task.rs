//! Tracked tasks and cooperative cancellation on tokio.
//!
//! Every task RDA starts belongs to one [`TaskTracker`] and receives a
//! [`Cancellation`] from one tree. Shutdown cancels the tree and then waits for
//! the tracker to empty, with a deadline, so no task is cut off in the middle of
//! an HTTP request and none is forgotten.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use rda_base::rt::{BlockingWork, BoxFuture, Runtime, TaskControl, TaskHandle};
use rda_base::time::Clock;
use tokio_util::sync::CancellationToken;

/// A node in a cancellation tree.
///
/// Cancelling a node cancels all of its children (created with
/// [`child`](Self::child)), but not its parent. Tasks check it at their
/// suspension points with [`cancelled`](Self::cancelled) and stop on their own:
/// cancellation is cooperative, nothing is aborted.
///
/// Cloning gives another handle to the same node.
///
/// # Examples
///
/// ```
/// use rda_rt::tokio::Cancellation;
///
/// let root = Cancellation::new();
/// let shard = root.child();
/// root.cancel();
/// assert!(shard.is_cancelled());
/// ```
#[derive(Clone, Default)]
pub struct Cancellation(CancellationToken);

impl Cancellation {
    /// A new root node, not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// A child node: cancelled when `self` is, and cancellable on its own without
    /// affecting `self`.
    #[must_use]
    pub fn child(&self) -> Self {
        Self(self.0.child_token())
    }

    /// Cancels this node and all of its descendants. Calling it again does nothing.
    pub fn cancel(&self) {
        self.0.cancel();
    }

    /// Whether this node has been cancelled, directly or through an ancestor.
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// Completes when this node is cancelled; immediately if it already is.
    pub async fn cancelled(&self) {
        self.0.cancelled().await;
    }

    /// Runs `future` until it completes or this node is cancelled, whichever comes
    /// first. Returns `None` when cancelled; `future` is then dropped.
    pub async fn run_until_cancelled<F: Future>(&self, future: F) -> Option<F::Output> {
        self.0.run_until_cancelled(future).await
    }
}

impl fmt::Debug for Cancellation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Cancellation")
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

/// [`TaskControl`] for a tokio task.
struct Abort(tokio::task::AbortHandle);

impl TaskControl for Abort {
    fn abort(&self) {
        self.0.abort();
    }

    fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
}

/// The shutdown deadline passed while tasks were still running.
///
/// Returned by [`TaskTracker::shutdown`]. The tasks were asked to stop but did
/// not finish in time; they keep running until the runtime itself is dropped.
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

/// Owns every task of one RDA client and stops them together.
///
/// Tasks started with [`spawn`](Self::spawn) are counted until they finish.
/// [`shutdown`](Self::shutdown) cancels the tracker's [`Cancellation`] tree,
/// stops accepting new tasks and waits for the running ones, up to a deadline.
///
/// Cloning gives another handle to the same tracker.
///
/// Must be used inside a tokio runtime: [`spawn`](Self::spawn) panics outside
/// one, like `tokio::spawn`.
#[derive(Clone, Default)]
pub struct TaskTracker {
    tracker: tokio_util::task::TaskTracker,
    root: Cancellation,
}

impl TaskTracker {
    /// An empty tracker with a fresh cancellation tree.
    pub fn new() -> Self {
        Self::default()
    }

    /// The root of this tracker's cancellation tree. Give tasks a
    /// [`child`](Cancellation::child) of it.
    pub fn cancellation(&self) -> &Cancellation {
        &self.root
    }

    /// Starts `future` as a tracked task.
    ///
    /// After [`shutdown`](Self::shutdown) has begun the task still starts (it
    /// should see its cancellation at once) and is still waited for.
    ///
    /// # Panics
    ///
    /// Panics when called outside a tokio runtime.
    pub fn spawn<F>(&self, future: F) -> TaskHandle
    where
        F: Future<Output = ()> + Send + 'static,
    {
        TaskHandle::new(Abort(self.tracker.spawn(future).abort_handle()))
    }

    /// Starts `future` as a tracked task and returns tokio's own handle, for
    /// code in this crate that awaits the result.
    pub(crate) fn spawn_join<F>(&self, future: F) -> tokio::task::JoinHandle<()>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.tracker.spawn(future)
    }

    /// Runs blocking `work` on tokio's blocking thread pool as a tracked task.
    ///
    /// # Panics
    ///
    /// Panics when called outside a tokio runtime.
    pub fn spawn_blocking<W>(&self, work: W) -> TaskHandle
    where
        W: FnOnce() + Send + 'static,
    {
        TaskHandle::new(Abort(self.tracker.spawn_blocking(work).abort_handle()))
    }

    /// How many tracked tasks are still running.
    pub fn len(&self) -> usize {
        self.tracker.len()
    }

    /// Whether no tracked task is running.
    pub fn is_empty(&self) -> bool {
        self.tracker.is_empty()
    }

    /// Completes as soon as no tracked task is running; immediately when
    /// none is. Nothing is cancelled, and tasks may still be started while
    /// it waits: for a program that lets its work finish before it ends.
    /// See [`shutdown`](Self::shutdown) to stop the tasks.
    pub fn wait(&self) -> impl Future<Output = ()> + Send + 'static + use<> {
        // Closing only lets the wait end; it refuses no task.
        self.tracker.close();
        let tracker = self.tracker.clone();
        async move { tracker.wait().await }
    }

    /// Cancels every task, then waits until all of them have finished or
    /// `allowance` has passed on `clock`.
    ///
    /// Calling it again cancels nothing new and waits again.
    ///
    /// # Errors
    ///
    /// Returns [`ShutdownTimeout`] when tasks are still running at the deadline.
    pub async fn shutdown(
        &self,
        clock: &dyn Clock,
        allowance: Duration,
    ) -> Result<(), ShutdownTimeout> {
        self.root.cancel();
        self.tracker.close();
        let mut deadline = clock.sleep(allowance);
        let mut finished = std::pin::pin!(self.tracker.wait());
        std::future::poll_fn(|cx| {
            if finished.as_mut().poll(cx).is_ready() {
                Poll::Ready(Ok(()))
            } else if Pin::new(&mut deadline).poll(cx).is_ready() {
                Poll::Ready(Err(ShutdownTimeout {
                    remaining: self.tracker.len(),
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

/// The tokio implementation of [`Runtime`]: tasks go into a [`TaskTracker`].
///
/// Pass it as `Arc<dyn Runtime>` to RDA crates that spawn work.
#[derive(Clone, Debug, Default)]
pub struct TokioRuntime {
    tracker: TaskTracker,
}

impl TokioRuntime {
    /// A runtime whose tasks go into `tracker`.
    pub fn new(tracker: TaskTracker) -> Self {
        Self { tracker }
    }

    /// The tracker that owns this runtime's tasks.
    pub fn tracker(&self) -> &TaskTracker {
        &self.tracker
    }
}

impl Runtime for TokioRuntime {
    fn spawn(&self, task: BoxFuture<'static, ()>) -> TaskHandle {
        self.tracker.spawn(task)
    }

    fn spawn_blocking(&self, work: BlockingWork) -> TaskHandle {
        self.tracker.spawn_blocking(work)
    }
}
