//! Rate limiting: Discord's headers, 429 classification and (soon) the limiter
//! actor with bucket learning, the global gate and the invalid request brakes.

mod headers;

pub use headers::{RateLimitHeaders, Scope, TooMany, TooManyKind, classify_429};
