//! Runtime implementations of the `rda-base` traits.
//!
//! `rda-base` defines what RDA needs from an executor and a clock
//! ([`Runtime`](rda_base::rt::Runtime), [`Clock`](rda_base::time::Clock)); this
//! crate provides them:
//!
//! - [`tokio`](mod@crate::tokio): the real clock with a jump detector, tracked
//!   tasks with a cancellation tree, and the tokio runtime (native targets).
//! - [`timer`](mod@crate::timer): [`TimerService`](crate::timer::TimerService),
//!   coarse timers for very many deadlines (native targets).
//! - [`test`](mod@crate::test) (feature `test-util`): [`TestClock`](crate::test::TestClock),
//!   a clock tests move by hand.
//!
//! - [`crypto`](mod@crate::crypto) (feature `crypto`, native targets):
//!   Ed25519 verification of Discord's signed HTTP requests and HMAC-SHA256.
//!
//! - `wasm` (on `wasm32` only): the JavaScript clock and event loop runtime.
//!
//! TLS
//! configuration and the health endpoint follow. Bot authors normally use these
//! through the `rda` crate.

mod jumps;

#[cfg(all(feature = "crypto", not(target_arch = "wasm32")))]
pub mod crypto;

#[cfg(not(target_arch = "wasm32"))]
pub mod timer;
#[cfg(not(target_arch = "wasm32"))]
pub mod tokio;

#[cfg(all(feature = "test-util", not(target_arch = "wasm32")))]
pub mod test;

#[cfg(target_arch = "wasm32")]
pub mod wasm;
