//! The tokio implementation: the real clock, tracked tasks and cancellation.
//!
//! - [`RealClock`]: the [`Clock`](rda_base::time::Clock) for production, with a
//!   jump detector.
//! - [`TaskTracker`] and [`Cancellation`]: every task of a client and the tree
//!   that stops them.
//! - [`TokioRuntime`]: the [`Runtime`](rda_base::rt::Runtime) that spawns into
//!   a tracker.
//!
//! Available on every target except `wasm32`.

pub(crate) mod clock;
mod task;

pub use clock::RealClock;
pub use task::{Cancellation, ShutdownTimeout, TaskTracker, TokioRuntime};
