//! Runtime implementations of the `rda-base` traits: tokio and wasm clocks and spawners, task supervision, timers, TLS configuration, crypto and the health endpoint server.
//!
//! This crate is part of RDA and is in early development: it has no public API yet.

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda_base as _;
