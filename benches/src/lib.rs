//! Benchmarks and large-scale simulations for RDA. Internal crate, never
//! published.
//!
//! - [`shards`]: thousands of shards against a fake Discord on a paused
//!   clock, through reconnect storms, zombies, invalid sessions and an
//!   outage, with the invariants checked.
//! - [`timers`]: a million coarse timers: heap per timer, cost per
//!   operation and lateness against their budgets.
//! - [`jobs`]: millions of jobs through a queue store (in memory, a local
//!   file, Redis or Postgres): throughput, latency, heap per job and
//!   exactly-once completion.
//!
//! The instruction-count benchmarks `micro-gateway`, `micro-cache`,
//! `micro-http` and `micro-store` (`benches/micro/`) are separate bench targets run under
//! Valgrind, and `micro-alloc` counts allocations with [`measure::heap`];
//! the payloads they use are checked by this crate's tests.
//!
//! Run them with the `rda-bench` binary (`cargo run --release -p
//! rda-bench -- help`); `benches/README.md` explains the method and lists
//! the current numbers.

pub mod jobs;
pub mod measure;
pub mod shards;
pub mod stats;
pub mod timers;

// The synthetic payloads of the instruction-count benchmarks, compiled
// here so `cargo test` checks that they parse on every platform.
#[cfg(test)]
#[allow(dead_code)]
#[path = "../micro/fixtures.rs"]
mod micro_fixtures;
#[cfg(test)]
mod micro_fixtures_tests;
