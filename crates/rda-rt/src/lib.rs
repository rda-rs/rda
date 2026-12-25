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
//! - [`crypto`](mod@crate::crypto) (feature `crypto`, every target):
//!   Ed25519 verification of Discord's signed HTTP requests and HMAC-SHA256.
//!
//! - `wasm` (on `wasm32` only): the JavaScript clock, the event loop runtime
//!   and a task tracker with cancellation.
//!
//! - [`tls`](mod@crate::tls) (feature `tls`, native targets): the rustls
//!   configuration of every connection RDA opens, with the crypto
//!   provider picked by the features `tls-aws-lc` and `tls-ring`.
//!
//! - [`proxy`](mod@crate::proxy) (native targets): the outbound HTTP
//!   proxy of connections to Discord, from the environment or the bot's
//!   settings.
//!
//! The health endpoint follows. Bot authors normally use these
//! through the `rda` crate.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod jumps;

#[cfg(feature = "crypto")]
pub mod crypto;

#[cfg(not(target_arch = "wasm32"))]
pub mod proxy;
#[cfg(not(target_arch = "wasm32"))]
pub mod timer;
#[cfg(all(feature = "tls", not(target_arch = "wasm32")))]
pub mod tls;
#[cfg(not(target_arch = "wasm32"))]
pub mod tokio;

#[cfg(all(feature = "test-util", not(target_arch = "wasm32")))]
pub mod test;

#[cfg(target_arch = "wasm32")]
pub mod wasm;

// The delays of wasm timers and the wasm task tracker's bookkeeping are plain
// Rust: their tests run on native targets too.
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "wasm/delay.rs"]
mod wasm_delay;
#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "wasm/task.rs"]
#[allow(unreachable_pub, dead_code, reason = "the wasm32 API, tested natively")]
mod wasm_task;
