//! RDA (Rust Discord API): an easy, reliable Discord library for Rust. This is the main crate: client, commands, components, events and the re-exports of the lower-level RDA crates.
//!
//! This crate is part of RDA and is in early development. So far it has the
//! keyed [`executor`] (with the `gateway` feature, native targets), which runs
//! event handlers in parallel across entities and in order within one, and
//! [`helpers`] (with the `cache` feature).

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda_base as _;
use rda_macros as _;
use rda_rt as _;
use rda_store as _;
#[cfg(all(feature = "gateway", target_arch = "wasm32"))]
use {rda_gateway as _, tokio as _};

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub mod executor;
#[cfg(feature = "cache")]
pub mod helpers;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub mod interaction;
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
mod unwind;
#[cfg(not(any(
    feature = "cache",
    all(feature = "gateway", not(target_arch = "wasm32"))
)))]
use rda_http as _;
#[cfg(not(any(
    feature = "cache",
    all(feature = "gateway", not(target_arch = "wasm32"))
)))]
use rda_model as _;
