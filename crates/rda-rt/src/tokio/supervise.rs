//! [`Supervised`]: long-running tasks that are restarted after a panic.

use std::any::Any;
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rda_base::metrics::{self, MetricsSink};
use rda_base::rt::TaskHandle;
use rda_base::time::{Clock, Mono};

use super::task::{Cancellation, TaskTracker};

/// The longest panic message kept in a [`PanicReport`], in bytes.
const MESSAGE_LIMIT: usize = 512;

/// A panic of a supervised task, given to the [`on_panic`](Supervised::on_panic)
/// callback before the restart.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct PanicReport {
    /// The task's name.
    pub task: &'static str,
    /// How many times the task has panicked so far, this one included.
    pub panics: u32,
    /// The panic message, cut to 512 bytes; empty when the payload was not text.
    pub message: String,
    /// How long the supervisor waits before the restart.
    pub restart_in: Duration,
}

type PanicHook = Arc<dyn Fn(&PanicReport) + Send + Sync>;

/// Runs a long-running task and restarts it when it panics.
///
/// The gateway's IO and processing tasks and the rate limiter run like this: a
/// bug that panics in one of them costs a restart, not the whole bot. Each run
/// gets a fresh future from the factory, so the task's state must live outside
/// the future (in shared structures) to survive a restart.
///
/// - A run that returns normally ends supervision.
/// - Cancelling the [`Cancellation`] passed to the factory, or the tracker's
///   tree, ends supervision without a restart.
/// - After a panic the supervisor waits, doubling the wait from
///   [`backoff`](Self::backoff)'s minimum up to its maximum; a run that lasted
///   longer than the maximum resets the wait.
///
/// # Examples
///
/// ```
/// use std::sync::Arc;
/// use rda_rt::tokio::{RealClock, Supervised, TaskTracker};
///
/// # #[tokio::main(flavor = "current_thread", start_paused = true)]
/// # async fn main() {
/// let tracker = TaskTracker::new();
/// let clock = Arc::new(RealClock::new());
/// let handle = Supervised::new("heartbeat")
///     .on_panic(|report| eprintln!("{} panicked: {}", report.task, report.message))
///     .spawn(&tracker, clock, |cancellation| async move {
///         cancellation.cancelled().await;
///     });
/// # drop(handle);
/// # }
/// ```
pub struct Supervised {
    name: &'static str,
    min_backoff: Duration,
    max_backoff: Duration,
    on_panic: Option<PanicHook>,
    metrics: Option<Arc<dyn MetricsSink>>,
}

impl Supervised {
    /// A supervisor for the task called `name`, waiting 100 ms to 30 s between
    /// restarts.
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            min_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_secs(30),
            on_panic: None,
            metrics: None,
        }
    }

    /// Sets the wait before a restart: `min` after the first panic, doubling up
    /// to `max`. A `max` below `min` is raised to `min`.
    #[must_use]
    pub fn backoff(mut self, min: Duration, max: Duration) -> Self {
        self.min_backoff = min;
        self.max_backoff = max.max(min);
        self
    }

    /// Calls `hook` for every panic, before the wait and the restart.
    ///
    /// The hook runs on the supervisor's task: keep it short and do not panic
    /// in it.
    #[must_use]
    pub fn on_panic(mut self, hook: impl Fn(&PanicReport) + Send + Sync + 'static) -> Self {
        self.on_panic = Some(Arc::new(hook));
        self
    }

    /// Counts every restart in `sink`, as
    /// `rda_task_restarts_total{task}`
    /// ([`TASK_RESTARTS_TOTAL`](rda_base::metrics::TASK_RESTARTS_TOTAL))
    /// with the name given to [`new`](Self::new).
    ///
    /// A panic is counted when the task starts again, after the wait; one
    /// that is followed by a shutdown during the wait is not, as nothing was
    /// restarted. Without a sink (the default) nothing is counted.
    #[must_use]
    pub fn metrics(mut self, sink: Arc<dyn MetricsSink>) -> Self {
        self.metrics = Some(sink);
        self
    }

    /// Starts supervising in `tracker`. `task` is called for each run with a
    /// child of the tracker's cancellation tree.
    ///
    /// The returned handle controls the supervisor; aborting it stops the
    /// current run too.
    ///
    /// # Panics
    ///
    /// Panics when called outside a tokio runtime.
    pub fn spawn<C, F, Fut>(self, tracker: &TaskTracker, clock: Arc<C>, mut task: F) -> TaskHandle
    where
        C: Clock + ?Sized,
        F: FnMut(Cancellation) -> Fut + Send + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let cancellation = tracker.cancellation().child();
        let runs = tracker.clone();
        tracker.spawn(async move {
            let mut panics = 0_u32;
            let mut backoff = self.min_backoff;
            loop {
                let started = clock.mono();
                let run = runs.spawn_join(task(cancellation.child()));
                // Aborting the supervisor drops this future, and with it `guard`,
                // which aborts the current run.
                let guard = AbortOnDrop(run.abort_handle());
                let result = run.await;
                drop(guard);
                let Err(error) = result else { return };
                if cancellation.is_cancelled() || !error.is_panic() {
                    return;
                }
                panics = panics.saturating_add(1);
                if ran_longer_than(&*clock, started, self.max_backoff) {
                    backoff = self.min_backoff;
                }
                let report = PanicReport {
                    task: self.name,
                    panics,
                    message: panic_message(error.into_panic()),
                    restart_in: backoff,
                };
                if let Some(hook) = &self.on_panic {
                    hook(&report);
                }
                if cancellation
                    .run_until_cancelled(clock.sleep(backoff))
                    .await
                    .is_none()
                {
                    return;
                }
                if let Some(sink) = &self.metrics {
                    sink.increment(metrics::TASK_RESTARTS_TOTAL, &[self.name]);
                }
                backoff = backoff.saturating_mul(2).min(self.max_backoff);
            }
        })
    }
}

impl fmt::Debug for Supervised {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Supervised")
            .field("name", &self.name)
            .field("min_backoff", &self.min_backoff)
            .field("max_backoff", &self.max_backoff)
            .finish_non_exhaustive()
    }
}

/// Aborts a run when the supervisor is dropped.
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn ran_longer_than<C: Clock + ?Sized>(clock: &C, started: Mono, limit: Duration) -> bool {
    clock.mono() - started > limit
}

/// The text of a panic payload, cut to [`MESSAGE_LIMIT`] bytes at a character
/// boundary.
fn panic_message(payload: Box<dyn Any + Send>) -> String {
    let mut message = match payload.downcast::<String>() {
        Ok(text) => *text,
        Err(payload) => payload
            .downcast_ref::<&str>()
            .map_or_else(String::new, |text| (*text).to_owned()),
    };
    if message.len() > MESSAGE_LIMIT {
        let mut end = MESSAGE_LIMIT;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_messages_are_text_and_bounded() {
        assert_eq!(panic_message(Box::new("boom")), "boom");
        assert_eq!(panic_message(Box::new(String::from("bang"))), "bang");
        assert_eq!(panic_message(Box::new(7_u8)), "");
        let long = "é".repeat(400);
        let cut = panic_message(Box::new(long));
        assert!(cut.len() <= MESSAGE_LIMIT && cut.chars().all(|c| c == 'é'));
    }
}
