//! Shard connections: the IO task, the session state machine and the
//! pieces it is built from.

pub mod close;
#[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
pub mod compress;
pub mod governor;
pub mod heartbeat;
pub mod identify;
pub mod outbound;
pub mod peek;
pub mod session;
pub mod task;
