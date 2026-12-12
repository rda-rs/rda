//! A REST and gateway proxy for running RDA bots across multiple processes.
//!
//! This crate is part of RDA and is in early development: it has no public API yet.

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda_cache as _;
use rda_gateway as _;
use rda_http as _;
use rda_redis as _;
use rda_rt as _;
use rda_store as _;

fn main() {}
