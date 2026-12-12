//! The Discord REST client: rate limiter, retries and circuit breakers, generated
//! endpoints, message builders, OAuth2 protocol support and pagination.
//!
//! This crate is in early development. Available so far:
//!
//! - [`client`]: [`Http`](client::Http), the bot's REST client.
//! - [`error`](mod@error): the [`HttpError`](error::HttpError) type.
//! - [`route`]: [`Route`](route::Route), the method, template, major parameter
//!   and secret path of one request.
//! - [`ratelimit`]: the [`RateLimiter`](ratelimit::RateLimiter), rate limit
//!   headers and 429 classification.
//! - [`transport`]: [`Transport`](transport::Transport), the layer that sends
//!   one request, and the default `ReqwestTransport`.

pub mod client;
pub mod error;
pub mod ratelimit;
pub mod route;
mod sync;
pub mod transport;

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda_rt as _;
