//! Repeating what a client reads from Discord when it starts, so a start
//! during an outage waits for its end instead of failing.

use std::future::Future;
use std::hash::BuildHasher;
use std::time::Duration;

use rda_base::error::RetryClass;
use rda_base::time::{Clock, Mono};
use rda_http::commands::SyncError;

/// How long a start goes on without an answer from Discord by default.
pub(super) const DEFAULT_START_RETRY_LIMIT: Duration = Duration::from_secs(10 * 60);

/// The wait after the first failed round; it doubles with every round.
const FIRST_WAIT: Duration = Duration::from_secs(1);

/// The longest wait between two rounds, unless Discord asks for more.
const LONGEST_WAIT: Duration = Duration::from_secs(60);

/// The start-up of one run: how long failed requests may be repeated.
pub(super) struct StartUp<'a> {
    clock: &'a dyn Clock,
    began: Mono,
    limit: Duration,
}

impl<'a> StartUp<'a> {
    pub(super) fn new(clock: &'a dyn Clock, limit: Duration) -> Self {
        Self {
            clock,
            began: clock.mono(),
            limit,
        }
    }

    /// Calls `request` until it succeeds, fails for a reason that a repeat
    /// does not change (by `class`), or the start-up has taken as long as
    /// it may. `what` names the request in the log.
    ///
    /// Only for requests that may be repeated whatever became of them.
    /// Dropping it ends the wait.
    pub(super) async fn repeat<T, E, F>(
        &self,
        what: &'static str,
        class: impl Fn(&E) -> RetryClass,
        request: impl Fn() -> F,
    ) -> Result<T, E>
    where
        E: std::fmt::Display,
        F: Future<Output = Result<T, E>>,
    {
        let mut wait = FIRST_WAIT;
        loop {
            let error = match request().await {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            let asked = match class(&error) {
                RetryClass::Never => return Err(error),
                RetryClass::After(asked) => asked,
                _ => Duration::ZERO,
            };
            let now = self.clock.mono();
            let left = self
                .limit
                .saturating_sub(now.saturating_duration_since(self.began));
            // Half of the wait is random, so the processes of a bot do not
            // all come back in the same moment.
            let half = u64::try_from(wait.as_millis() / 2).unwrap_or(0);
            let random = std::hash::RandomState::new().hash_one(now.as_nanos());
            let retry_in = Duration::from_millis(half.saturating_add(random % (half + 1)));
            let retry_in = retry_in.max(asked);
            if retry_in >= left {
                return Err(error);
            }
            tracing::warn!(
                %error,
                ?retry_in,
                giving_up_in = ?left,
                "{what} failed while the bot starts; trying again"
            );
            self.clock.sleep(retry_in).await;
            wait = wait.saturating_mul(2).min(LONGEST_WAIT);
        }
    }
}

/// Whether a failed command sync is worth repeating: only when its request
/// failed, not when a guard refused it.
pub(super) fn sync_class(error: &SyncError) -> RetryClass {
    match error {
        SyncError::Http(error) => error.retry_class(),
        _ => RetryClass::Never,
    }
}
