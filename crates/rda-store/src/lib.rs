//! Storage capability traits (key-value, lease, queue), the domain stores built on them, an in-memory backend and a conformance test suite for backend authors.
//!
//! # Capabilities
//!
//! A storage backend implements up to three capability traits, and RDA builds
//! its persistent features on them:
//!
//! | Trait | Operations | Used for |
//! |---|---|---|
//! | [`Kv`] | get, compare-and-set, delete, expiry | View and Flow state, guild configuration, deduplication |
//! | [`LeaseStore`] | acquire, renew, release, fence token | shard sessions, singletons, partitions |
//! | [`QueueStore`] | enqueue, claim, heartbeat, checkpoint, complete, release, wake-up signals | durable jobs, cluster cron, the outbox |
//!
//! # Backends
//!
//! - [`Memory`]: in-process, nothing survives a restart. For tests and bots
//!   that need no persistence.
//! - `LocalStore` (`local` feature, not on wasm32): a single file on disk,
//!   for one process on one machine; survives restarts and crashes.
//! - [`tables::TableStore`]: the semantics of `Memory` on any synchronous,
//!   transactional ordered key-value storage you plug in (such as the
//!   SQLite storage of a Cloudflare Durable Object).
//!
//! Every backend, including third-party ones, must pass the shared
//! [`conformance`] suite.
//!
//! # Domain stores
//!
//! - [`identify`]: the identify queue that paces new gateway sessions.
//! - [`generation`]: the shard generation record through which the
//!   processes of a bot agree on its shard count and reshard together.
//! - [`session`]: gateway session records and cache snapshots, so a
//!   restarted bot resumes its sessions instead of identifying.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod conformance;
mod engine;
mod error;
pub mod generation;
pub mod identify;
pub mod kv;
pub mod lease;
#[cfg(all(feature = "local", not(target_arch = "wasm32")))]
mod local;
mod memory;
pub mod queue;
pub mod session;
mod signal;
pub mod tables;

pub use error::{StoreError, StoreErrorKind};
pub use kv::{Expect, Kv, KvEntry};
pub use lease::{Lease, LeaseStore};
#[cfg(all(feature = "local", not(target_arch = "wasm32")))]
pub use local::LocalStore;
pub use memory::Memory;
pub use queue::QueueStore;
