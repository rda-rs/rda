//! Work a handler leaves for a little later, such as deleting a message.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::MaybeSend;
use rda_base::time::Clock;
use rda_http::client::Http;

use super::typing::race;
use crate::context::Context;
use crate::error::Result;
use crate::sync::TaskTracker;

/// Runs `work` after `after` in a task of `via`'s client, or as soon as
/// the client begins to shut down, which waits for it. A failure is logged.
pub(crate) fn later(
    via: &impl Context,
    after: Duration,
    work: impl Future<Output = Result> + MaybeSend + 'static,
) {
    let clock = Arc::clone(via.http().clock());
    // Dropping the handle lets the task go on.
    drop(via.spawn(wait_and_run(clock, after, via.bot_stops(), work)));
}

/// [`later`] without a context: in a task of `tracker`.
pub(crate) fn later_in(
    tracker: &TaskTracker,
    http: &Http,
    after: Duration,
    work: impl Future<Output = Result> + MaybeSend + 'static,
) {
    let clock = Arc::clone(http.clock());
    let stop = tracker.cancellation().child();
    drop(tracker.spawn(async move {
        wait_and_run(clock, after, stop.cancelled(), work).await;
    }));
}

async fn wait_and_run(
    clock: Arc<dyn Clock>,
    after: Duration,
    stop: impl Future<Output = ()>,
    work: impl Future<Output = Result>,
) {
    race(async { clock.sleep(after).await }, stop).await;
    if let Err(error) = work.await {
        tracing::debug!(%error, "work left for later failed");
    }
}
