//! Redis implementations of the RDA store traits, shared REST rate-limit counters and a Redis Streams event broker.
//!
//! This crate is part of RDA and is in early development: it has no public API yet.

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda_base as _;
#[cfg(feature = "broker")]
use rda_gateway as _;
#[cfg(feature = "ratelimit")]
use rda_http as _;
use rda_rt as _;
use rda_store as _;
