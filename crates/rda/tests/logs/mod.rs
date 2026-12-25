//! Listening to log lines in a test while other tests run.
//!
//! `tracing` remembers for each log line whether anybody wants it. As long
//! as the process has a single subscriber, it asks only the thread that
//! reaches the line first, and if that is the thread of another test, which
//! listens to nothing, the line is off for everybody. With a second
//! subscriber it asks all of them.

use std::sync::LazyLock;

use tracing::subscriber::NoSubscriber;
use tracing::{Dispatch, Subscriber};

static SECOND: LazyLock<Dispatch> = LazyLock::new(|| Dispatch::new(NoSubscriber::default()));

/// Sends the log lines of this thread to `subscriber` until the guard goes.
pub(crate) fn set_default(
    subscriber: impl Subscriber + Send + Sync + 'static,
) -> tracing::subscriber::DefaultGuard {
    LazyLock::force(&SECOND);
    tracing::subscriber::set_default(subscriber)
}
