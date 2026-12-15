//! The Discord gateway client: shard connections and sessions, identify pacing, compression, the event processing pipeline and the internal waiter registry.
//!
//! This crate is part of RDA and is in early development. So far it has the
//! IO-free building blocks of a shard in [`shard`]: the envelope scanner,
//! transport decompression, heartbeat, the session state machine, the
//! reconnect governor and the outgoing command limit; the shard IO task
//! ([`shard::task`]); the processing task ([`pipeline::process`]) with the
//! byte budget, the watermark and the parse pool for large payloads
//! ([`pipeline::parse_pool`]); and the boundary traits [`dispatch`] and
//! [`rest`]; [`persist`], which carries a session across a process
//! restart; and, with the feature `unstable-event-source`, `source`: events
//! from a broker instead of the process's own shards.
#![cfg_attr(docsrs, feature(doc_cfg))]

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda_base as _;
use rda_model as _;
use rda_rt as _;
use rda_store as _;
// Linked for its crypto provider feature only.
use rustls as _;

pub mod dispatch;
pub mod persist;
pub mod pipeline;
pub mod rest;
pub mod shard;
#[cfg(feature = "unstable-event-source")]
pub mod source;
pub mod waiter;
