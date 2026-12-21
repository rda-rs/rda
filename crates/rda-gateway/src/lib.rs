//! The Discord gateway client: shard connections and sessions, identify pacing, compression, the event processing pipeline and the internal waiter registry.
//!
//! Most bots use it through the `rda` crate's client. It has the IO-free
//! building blocks of a shard in [`shard`]: the envelope scanner,
//! transport decompression, heartbeat, the session state machine, the
//! reconnect governor and the outgoing command limit; the shard IO task
//! ([`shard::task`]); the processing task ([`pipeline::process`]) with the
//! byte budget, the watermark and the parse pool for large payloads
//! ([`pipeline::parse_pool`]); and the boundary traits [`dispatch`] and
//! [`rest`]; [`persist`], which carries a session across a process
//! restart; and, with the feature `unstable-event-source`, `source`: events
//! from a broker instead of the process's own shards.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod dispatch;
pub mod persist;
pub mod pipeline;
pub mod rest;
pub mod shard;
#[cfg(feature = "unstable-event-source")]
pub mod source;
pub mod waiter;
