//! Work a handler leaves for a little later, such as deleting a message.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::MaybeSend;

use super::typing::race;
use crate::context::Context;
use crate::error::Result;

/// Runs `work` after `after` in a task of `via`'s client, or as soon as
/// the client begins to shut down, which waits for it. A failure is logged.
///
/// # Errors
///
/// An internal error when `via` belongs to no client.
pub(crate) fn later(
    via: &impl Context,
    after: Duration,
    work: impl Future<Output = Result> + MaybeSend + 'static,
) -> Result {
    let clock = Arc::clone(via.http().clock());
    let stop = via.cancelled();
    // Dropping the handle lets the task go on.
    let _ = via.spawn(async move {
        race(async { clock.sleep(after).await }, stop).await;
        if let Err(error) = work.await {
            tracing::debug!(%error, "a message could not be deleted later");
        }
    })?;
    Ok(())
}
