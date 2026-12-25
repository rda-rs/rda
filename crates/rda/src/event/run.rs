//! Running one event handler: apart from the others, within its time
//! limit, and off its key while it waits.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Mono};
use rda_rt::tokio::{Cancellation, TaskTracker};

use crate::Result;
use crate::unwind::CatchUnwind;
use crate::waiting::Waits;

/// What the handlers of one run share.
#[derive(Clone)]
pub(crate) struct Limits {
    pub(crate) clock: Arc<dyn Clock>,
    /// Runs handlers that wait, off their key.
    pub(crate) tracker: TaskTracker,
    /// How long a handler may work.
    pub(crate) limit: Duration,
}

/// How a handler ended.
#[derive(Debug)]
pub(crate) enum Ended {
    /// It returned.
    Returned(Result),
    /// It panicked.
    Panicked,
    /// It worked longer than its limit and was dropped.
    TimedOut,
    /// The client stopped while the handler waited, and it was dropped:
    /// what it waited for cannot arrive any more, and going on as if the
    /// time were up would be wrong.
    Stopped,
}

/// One event handler while it runs.
pub(crate) struct Run {
    handler: CatchUnwind<Result>,
    waits: Arc<Waits>,
    clock: Arc<dyn Clock>,
    limit: Duration,
    deadline: Mono,
}

impl Run {
    /// Starts the time of `handler`.
    pub(crate) fn new(handler: BoxFuture<'static, Result>, limits: &Limits) -> Self {
        Self {
            handler: CatchUnwind(handler),
            waits: Arc::new(Waits::default()),
            clock: Arc::clone(&limits.clock),
            limit: limits.limit,
            deadline: limits.clock.mono().saturating_add(limits.limit),
        }
    }

    /// Runs the handler until it ends, or until it waits: then `None`, and
    /// [`finish`](Self::finish) runs the rest.
    pub(crate) async fn until_wait(&mut self) -> Option<Ended> {
        loop {
            if self.waits.is_open() {
                return None;
            }
            if let Some(ended) = self.step(None).await {
                return Some(ended);
            }
        }
    }

    /// Runs the handler to its end. The time it waits does not count, and
    /// after a wait it gets its whole limit again. Ends with a wait that is
    /// open when `cancel` is cancelled.
    pub(crate) async fn finish(mut self, cancel: &Cancellation) -> Ended {
        loop {
            if let Some(ended) = self.step(Some(cancel)).await {
                return ended;
            }
        }
    }

    /// Runs the handler until it ends, or until a wait of it began or
    /// ended.
    async fn step(&mut self, cancel: Option<&Cancellation>) -> Option<Ended> {
        let waited = self.waits.is_open();
        let ended_waits = self.waits.ended();
        let (handler, waits) = (&mut self.handler, &self.waits);
        let progress =
            std::future::poll_fn(|cx| match waits.poll(|| Pin::new(&mut *handler).poll(cx)) {
                Poll::Ready(Ok(result)) => Poll::Ready(Some(Ended::Returned(result))),
                Poll::Ready(Err(())) => Poll::Ready(Some(Ended::Panicked)),
                Poll::Pending if waits.is_open() != waited || waits.ended() != ended_waits => {
                    Poll::Ready(None)
                }
                Poll::Pending => Poll::Pending,
            });
        let stopped = async {
            match cancel {
                Some(cancel) if waited => cancel.cancelled().await,
                _ => std::future::pending().await,
            }
        };
        // Made when it is first polled: a handler that ends at once needs no
        // timer.
        let (clock, deadline) = (&self.clock, self.deadline);
        let timer = async move { clock.sleep_until(deadline).await };
        let ended = tokio::select! {
            biased;
            ended = progress => ended,
            () = timer, if !waited => Some(Ended::TimedOut),
            () = stopped => Some(Ended::Stopped),
        };
        if ended.is_none() {
            self.deadline = self.clock.mono().saturating_add(self.limit);
        }
        ended
    }
}

#[cfg(test)]
mod tests {
    use rda_base::time::secs;
    use rda_rt::tokio::RealClock;

    use super::*;
    use crate::waiting::waiting;

    fn limits() -> Limits {
        Limits {
            clock: Arc::new(RealClock::new()),
            tracker: TaskTracker::new(),
            limit: secs(60),
        }
    }

    async fn sleep(seconds: u64) {
        RealClock::new().sleep(secs(seconds)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_time_a_handler_works_counts() {
        let limits = limits();
        let mut run = Run::new(
            Box::pin(async {
                sleep(50).await;
                waiting(sleep(300)).await;
                sleep(50).await;
                Ok(())
            }),
            &limits,
        );
        assert!(run.until_wait().await.is_none(), "it waits");
        let ended = run.finish(limits.tracker.cancellation()).await;
        assert!(matches!(ended, Ended::Returned(Ok(()))), "{ended:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn work_over_the_limit_ends_the_handler_before_and_after_a_wait() {
        let limits = limits();
        let mut run = Run::new(
            Box::pin(async {
                sleep(61).await;
                Ok(())
            }),
            &limits,
        );
        assert!(matches!(run.until_wait().await, Some(Ended::TimedOut)));
        let mut run = Run::new(
            Box::pin(async {
                waiting(sleep(1)).await;
                sleep(61).await;
                Ok(())
            }),
            &limits,
        );
        assert!(run.until_wait().await.is_none());
        let ended = run.finish(limits.tracker.cancellation()).await;
        assert!(matches!(ended, Ended::TimedOut), "{ended:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_wait_that_is_open_at_shutdown_ends_the_handler() {
        let limits = limits();
        let mut run = Run::new(
            Box::pin(async {
                waiting(sleep(300)).await;
                panic!("the handler must not go on as if the time were up");
            }),
            &limits,
        );
        assert!(run.until_wait().await.is_none());
        limits.tracker.cancellation().cancel();
        let ended = run.finish(limits.tracker.cancellation()).await;
        assert!(matches!(ended, Ended::Stopped), "{ended:?}");
    }
}
