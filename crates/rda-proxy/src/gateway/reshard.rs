//! Resharding together with the bot's other gateway processes.
//!
//! The proxies of a bot share Redis, and with it the shard generation
//! record (`rda_store::generation`). When Discord closes a shard with
//! 4011 (sharding required), the proxy does not stop: it asks for the next
//! generation with the shard count Discord now recommends, and every proxy
//! (and every client of the bot running a shard range on the same store)
//! starts its part of it:
//!
//! 1. Its configured shard range, scaled to the new count, takes its
//!    session leases in the new generation and connects *held*: the new
//!    shards' events are neither published nor applied to the cache, and
//!    their interactions are dropped, while the old shards keep
//!    publishing.
//! 2. Once each of its new shards received `READY`, the proxy reports them
//!    ready; the report that completes the generation cuts over.
//! 3. Each proxy that sees the cut-over publishes from its new shards,
//!    announces the new shard count to the workers, moves the worker
//!    command streams to the new shards, and closes the old shards with
//!    code 1000 after a grace period of 5 seconds. Within the proxy an
//!    event both generations deliver around the cut-over is published
//!    once (the overlap); across proxies it may be published twice during
//!    the grace period.
//!
//! Each generation's shards have their own sessions, leases and session
//! epochs (`GENERATION_EPOCHS`), so the sequence positions workers see
//! never repeat across generations, and every generation's watermark is
//! the publish acknowledgement of its own shards. At shutdown the sessions
//! of the serving and of a prepared generation are saved; a restart reads
//! the record and resumes the sessions of the generation the bot runs.
//!
//! What to do when is decided by `rda_gateway::persist::coordination`, which
//! the client shares; `super::run` carries it out.
//!
//! Without `GET /gateway/bot` (`--gateway-url`), the proxy cannot read
//! the new count, so 4011 stays fatal there.

use rda_base::metrics::{GATEWAY_RESHARDS_TOTAL, GATEWAY_SHARD_GENERATION, MetricsSink as _};

use super::health::GatewayStats;

/// Counts a reshard outcome (`requested`, `cut_over`, `aborted`).
pub(super) fn count(stats: &GatewayStats, outcome: &'static str) {
    stats.metrics.increment(GATEWAY_RESHARDS_TOTAL, &[outcome]);
}

/// Reports the generation the proxy serves.
pub(super) fn count_generation(stats: &GatewayStats, generation: u64) {
    stats
        .metrics
        .set(GATEWAY_SHARD_GENERATION, &[], generation as f64);
}
