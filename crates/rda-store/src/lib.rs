//! Storage capability traits (key-value, lease, queue, blob), the domain stores built on them, an in-memory backend and a conformance test suite for backend authors.
//!
//! This crate is part of RDA and is in early development: it has no public API yet.

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda_base as _;
