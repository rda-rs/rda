//! Rate limiting: the [`RateLimiter`] task, Discord's headers and 429
//! classification, and the invalid request brakes.

mod actor;
mod brakes;
mod forbidden;
mod headers;
#[cfg(test)]
mod properties;
mod state;
mod stats;
mod sublimit;
mod waiting;

pub use actor::{AcquireError, DEFAULT_GLOBAL_PER_SECOND, Permit, RateLimiter};
pub use brakes::{
    BrakeLevel, INVALID_REQUEST_LIMIT, InvalidRequests, SharedCounters, SharedCountersError,
};
pub(crate) use forbidden::ForbiddenGuilds;
pub use headers::{RateLimitHeaders, Scope, TooMany, TooManyKind, classify_429};
pub(crate) use headers::{asked_wait, seconds};
pub(crate) use state::limiter_holds_retry;
pub use stats::RateLimitStats;
pub(crate) use sublimit::{SublimitKey, Sublimits};
