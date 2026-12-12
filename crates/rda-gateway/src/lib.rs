//! The Discord gateway client: shard connections and sessions, identify pacing, compression, the event processing pipeline and the internal waiter registry.
//!
//! This crate is part of RDA and is in early development: it has no public API yet.

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda_base as _;
#[cfg(feature = "cache")]
use rda_cache as _;
#[cfg(feature = "http")]
use rda_http as _;
use rda_model as _;
use rda_rt as _;
use rda_store as _;
