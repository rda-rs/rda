//! Rate limiting: the [`RateLimiter`] task, Discord's headers and 429
//! classification. The invalid request brakes and 401 verification follow.

mod actor;
mod headers;
mod state;

pub use actor::{AcquireError, DEFAULT_GLOBAL_PER_SECOND, Permit, RateLimiter};
pub use headers::{RateLimitHeaders, Scope, TooMany, TooManyKind, classify_429};
