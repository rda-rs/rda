//! Runtime implementations of the `rda-base` traits.
//!
//! `rda-base` defines what RDA needs from an executor and a clock
//! ([`Runtime`](rda_base::rt::Runtime), [`Clock`](rda_base::time::Clock)); this
//! crate provides them:
//!
//! - [`tokio`](mod@crate::tokio): the real clock with a jump detector, tracked
//!   tasks with a cancellation tree, and the tokio runtime (native targets).
//!
//! The wasm implementation, the test clock, task supervision, timers, TLS
//! configuration and the health endpoint follow. Bot authors normally use these
//! through the `rda` crate.

#[cfg(not(target_arch = "wasm32"))]
mod jumps;

#[cfg(not(target_arch = "wasm32"))]
pub mod tokio;
