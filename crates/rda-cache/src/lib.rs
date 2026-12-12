//! An in-memory Discord cache with per-resource policies, sweepers and snapshots. It is synchronous and has no runtime dependency.
//!
//! This crate is part of RDA and is in early development: it has no public API yet.

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda_base as _;
use rda_model as _;
