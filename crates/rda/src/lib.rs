//! RDA (Rust Discord API): an easy, reliable Discord library for Rust. This is the main crate: client, commands, components, events and the re-exports of the lower-level RDA crates.
//!
//! This crate is part of RDA and is in early development: it has no public API yet.

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda_base as _;
#[cfg(feature = "cache")]
use rda_cache as _;
#[cfg(feature = "gateway")]
use rda_gateway as _;
use rda_http as _;
use rda_macros as _;
use rda_model as _;
use rda_rt as _;
use rda_store as _;
