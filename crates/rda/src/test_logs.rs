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

/// Runs `body` with `subscriber` on this thread.
pub(crate) fn with_default<T>(
    subscriber: impl Subscriber + Send + Sync + 'static,
    body: impl FnOnce() -> T,
) -> T {
    LazyLock::force(&SECOND);
    tracing::subscriber::with_default(subscriber, body)
}
