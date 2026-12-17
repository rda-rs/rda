//! The tokio implementation: the real clock, tracked tasks and cancellation.
//!
//! - [`RealClock`]: the [`Clock`](rda_base::time::Clock) for production, with a
//!   jump detector.
//! - [`TaskTracker`] and [`Cancellation`]: every task of a client and the tree
//!   that stops them.
//! - [`Supervised`]: long-running tasks restarted after a panic.
//! - [`TokioRuntime`]: the [`Runtime`](rda_base::rt::Runtime) that spawns into
//!   a tracker.
//!
//! Available on every target except `wasm32`.

mod boot;
pub(crate) mod clock;
mod supervise;
mod task;

pub use clock::{RealClock, Stalls};
pub use supervise::{PanicReport, Supervised};
pub use task::{Cancellation, ShutdownTimeout, TaskTracker, TokioRuntime};
