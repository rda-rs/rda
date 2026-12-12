//! The two classification axes every RDA error carries.
//!
//! Every error type in RDA can say whether retrying makes sense
//! ([`RetryClass`]) and who is responsible for it ([`Culprit`]). The library uses
//! these to decide on retries, circuit breakers and degraded mode, and to choose the
//! text shown to the Discord user. They live in this crate so that every RDA crate
//! classifies its errors the same way, and your own code can read them too.
//!
//! | Error | `RetryClass` | `Culprit` |
//! |---|---|---|
//! | 5xx, connection error, timeout | [`OnlyIfIdempotent`](RetryClass::OnlyIfIdempotent) | [`Discord`](Culprit::Discord) / [`Network`](Culprit::Network) |
//! | 429 Too Many Requests | [`After`](RetryClass::After)`(retry_after)` | — |
//! | invalid bot token | [`Never`](RetryClass::Never) | [`Config`](Culprit::Config) |
//! | 403 Missing Permissions | [`Never`](RetryClass::Never) | [`Permissions`](Culprit::Permissions) |
//! | invalid request body | [`Never`](RetryClass::Never) | [`Developer`](Culprit::Developer) |
//! | storage backend error | [`Backoff`](RetryClass::Backoff) | [`Infra`](Culprit::Infra) |

use std::time::Duration;

/// Whether, and when, an operation that failed with an error may be retried.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RetryClass {
    /// Retrying cannot help: the request is invalid, forbidden or the
    /// configuration is wrong.
    Never,
    /// Retry after the given delay, typically from a `Retry-After` value.
    After(Duration),
    /// Retry with exponential backoff and jitter; the cause is transient but its
    /// duration is unknown.
    Backoff,
    /// Retry only if the operation is idempotent: the request may or may not have
    /// taken effect (for example a timeout after the request was sent), so
    /// repeating a non-idempotent request such as sending a message could
    /// duplicate it.
    OnlyIfIdempotent,
}

impl RetryClass {
    /// Whether a retry may be attempted at all for an operation that is
    /// `idempotent` or not.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_base::error::RetryClass;
    ///
    /// assert!(RetryClass::OnlyIfIdempotent.allows_retry(true));
    /// assert!(!RetryClass::OnlyIfIdempotent.allows_retry(false));
    /// assert!(!RetryClass::Never.allows_retry(true));
    /// ```
    pub const fn allows_retry(self, idempotent: bool) -> bool {
        match self {
            Self::Never => false,
            Self::After(_) | Self::Backoff => true,
            Self::OnlyIfIdempotent => idempotent,
        }
    }
}

/// Who is responsible for an error, which decides how it is reported.
///
/// The culprit selects the message template a Discord user sees and the log
/// level. Internal details (database messages, paths, URLs) are never shown to
/// users regardless of the culprit.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Culprit {
    /// The Discord user did something invalid (bad input, on cooldown). The
    /// message is shown to them.
    User,
    /// The bot or the user lacks a Discord permission.
    Permissions,
    /// Discord failed (5xx responses, outages).
    Discord,
    /// The network between the bot and Discord failed (DNS, TLS, connection reset).
    Network,
    /// A bug in the bot's code: an invalid request, a panic, a missing response.
    Developer,
    /// The bot is configured wrongly (invalid token, missing privileged intent).
    Config,
    /// A storage or other infrastructure dependency failed.
    Infra,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_rules() {
        assert!(RetryClass::After(Duration::from_secs(1)).allows_retry(false));
        assert!(RetryClass::Backoff.allows_retry(false));
        assert!(!RetryClass::Never.allows_retry(false));
    }
}
