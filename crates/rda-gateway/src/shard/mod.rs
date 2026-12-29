//! Shard connections: the IO task, the session state machine and the
//! pieces it is built from.

pub mod close;
pub mod command;
#[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
pub mod compress;
mod connect;
pub mod control;
#[doc(hidden)]
pub mod governor;
mod heartbeat;
pub mod identify;
pub mod interaction;
pub mod outbound;
mod outbox;
#[doc(hidden)]
pub mod overlap;
#[doc(hidden)]
pub mod peek;
pub mod session;
mod socks;
pub mod task;
