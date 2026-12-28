//! The processing side of the gateway: what happens to frames after a shard
//! received them.

pub mod budget;
#[doc(hidden)]
pub mod lost_guilds;
pub mod parse_pool;
pub mod process;
pub mod quarantine;
pub mod watermark;
