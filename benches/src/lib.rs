//! Benchmarks and large-scale simulations for RDA. Internal crate, never
//! published.
//!
//! - [`shards`]: thousands of shards against a fake Discord on a paused
//!   clock, through reconnect storms, zombies, invalid sessions and an
//!   outage, with the invariants checked.
//! - [`timers`]: a million coarse timers: heap per timer, cost per
//!   operation and lateness against their budgets.
//!
//! Run them with the `rda-bench` binary (`cargo run --release -p
//! rda-bench -- help`); `benches/README.md` explains the method and lists
//! the current numbers.

pub mod measure;
pub mod shards;
pub mod stats;
pub mod timers;
