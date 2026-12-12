//! Shard connections: the IO task, the session state machine and the
//! pieces it is built from.

#[cfg(any(feature = "compress-zlib", feature = "compress-zstd"))]
pub mod compress;
pub mod peek;
