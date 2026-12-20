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
//! Without `GET /gateway/bot` (`--gateway-url`), the proxy cannot read
//! the new count, so 4011 stays fatal there.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use rda_base::metrics::{GATEWAY_RESHARDS_TOTAL, GATEWAY_SHARD_GENERATION, MetricsSink as _};
use rda_base::time::Clock;
use rda_gateway::persist::generation::{
    DEFAULT_CUTOVER_GRACE, GenerationStep, GenerationSteps, next_total, preparation_lead, rescale,
};
use rda_gateway::shard::identify::SessionStartGate;
use rda_gateway::shard::overlap::{DEFAULT_OVERLAP_WINDOW, Overlap};
use rda_http::client::Http;
use rda_rt::tokio::{Cancellation, TaskTracker};
use rda_store::generation::{GenerationRecord, GenerationStore};

use super::Stopped;
use super::config::Shards;
use super::health::GatewayStats;

/// How long a failed request for a new generation waits before trying
/// again.
const RETRY_AFTER: Duration = Duration::from_secs(10);

/// The part of a generation of `total` shards a proxy configured with
/// `configured` runs: its range scaled to `total`. `None` when it runs
/// none.
pub(super) fn scaled(configured: Shards, total: u32) -> Option<Shards> {
    if total == configured.total {
        return Some(configured);
    }
    // Not rounded to identify buckets: the proxies share the identify
    // queue in Redis, which paces each bucket whatever the ranges are.
    let (start, end) = rescale(configured.start, configured.end, configured.total, total, 1)?;
    Some(Shards { start, end, total })
}

/// The generation (number and shard count) a proxy serving generation
/// `current` should prepare: the one waiting for its cut-over, else the
/// one the record `last` says is being prepared.
pub(super) fn wanted(
    last: Option<&GenerationRecord>,
    pending_cutover: Option<(u64, u32)>,
    current: u64,
) -> Option<(u64, u32)> {
    pending_cutover
        .or_else(|| {
            let next = last?.next.as_ref()?;
            Some((next.generation, next.total))
        })
        .filter(|(generation, _)| *generation == current + 1)
}

/// A request for a new generation under way: done once it is written, or
/// another proxy's request or cut-over made it unnecessary; an error stops
/// the proxy.
pub(super) type Requesting = Pin<Box<dyn Future<Output = Result<(), Stopped>> + Send>>;

/// Asks for the generation after `seen`, with the shard count Discord
/// recommends now, retrying while Discord or Redis cannot be reached.
/// Fails only when the new shards of `configured` would use the reserve of
/// the daily session starts.
pub(super) fn request(
    store: GenerationStore,
    http: Http,
    seen: GenerationRecord,
    configured: Shards,
    starts: Option<Arc<SessionStartGate>>,
    clock: Arc<dyn Clock>,
    stats: Arc<GatewayStats>,
) -> Requesting {
    Box::pin(async move {
        loop {
            match try_request(&store, &http, &seen, configured, starts.as_deref()).await {
                Ok(written) => {
                    if written {
                        count(&stats, "requested");
                    }
                    return Ok(());
                }
                Err(Attempt::Fatal(stopped)) => return Err(stopped),
                Err(Attempt::Retry(message)) => {
                    tracing::warn!(
                        "cannot ask for a new shard generation yet: {message}; trying again"
                    );
                    clock.sleep(RETRY_AFTER).await;
                }
            }
        }
    })
}

/// Why one request did not go through.
enum Attempt {
    Retry(String),
    Fatal(Stopped),
}

async fn try_request(
    store: &GenerationStore,
    http: &Http,
    seen: &GenerationRecord,
    configured: Shards,
    starts: Option<&SessionStartGate>,
) -> Result<bool, Attempt> {
    let gateway = http
        .api()
        .get_bot_gateway()
        .await
        .map_err(|error| Attempt::Retry(format!("cannot read GET /gateway/bot: {error}")))?;
    // discord: discord-api-docs developers/events/gateway.mdx, "Sharding":
    // the recommended count.
    let recommended = u32::try_from(gateway.shards.max(1)).unwrap_or(1);
    let total = next_total(seen.total, recommended, None);
    let max_concurrency =
        u16::try_from(gateway.session_start_limit.max_concurrency.max(1)).unwrap_or(u16::MAX);
    if let Some(starts) = starts {
        // discord: discord-api-docs developers/events/gateway.mdx,
        // "Session Start Limit Object": every new shard identifies.
        starts.update(&gateway.session_start_limit);
        starts.publish(&gateway.session_start_limit).await;
        starts.set_shard_total(total);
        let own = scaled(configured, total).map_or(0, |shards| shards.end - shards.start);
        starts.check_mass(own).map_err(|reason| {
            Attempt::Fatal(Stopped::RetryLater(format!(
                "{own} new shards would each use a session start, and only {} are left: {reason}",
                starts.remaining()
            )))
        })?;
    }
    let change = store
        .request(seen, total, preparation_lead(total, max_concurrency))
        .await
        .map_err(|error| Attempt::Retry(error.to_string()))?;
    if change.changed {
        tracing::warn!(
            old = seen.total,
            new = total,
            "Discord requires more shards (close code 4011): asked every gateway process of the \
             bot to start a new generation of shards"
        );
    }
    Ok(change.changed)
}

/// Follows the generation record for the proxy: the steps it acts on, and
/// the record as last seen.
pub(super) struct Coordination {
    pub(super) store: GenerationStore,
    pub(super) steps: GenerationSteps,
    /// The shard range the proxy was configured with.
    pub(super) configured: Shards,
    /// The REST client that reads the recommended shard count.
    pub(super) http: Http,
}

impl Coordination {
    /// The next step the proxy acts on.
    pub(super) async fn next(&mut self) -> GenerationStep {
        self.steps.next().await
    }
}

/// Counts a reshard outcome (`requested`, `cut_over`, `aborted`).
pub(super) fn count(stats: &GatewayStats, outcome: &'static str) {
    stats
        .shard_metrics
        .increment(GATEWAY_RESHARDS_TOTAL, &[outcome]);
}

/// Reports the generation the proxy serves.
pub(super) fn count_generation(stats: &GatewayStats, generation: u64) {
    stats
        .shard_metrics
        .set(GATEWAY_SHARD_GENERATION, &[], generation as f64);
}

/// Gives up the preparation of `generation` in the background.
pub(super) fn abandon(store: GenerationStore, generation: u64, tracker: &TaskTracker) {
    let _ = tracker.spawn(async move {
        if let Err(error) = store.abort(generation).await {
            tracing::warn!(%error, generation, "cannot give up the new shard generation");
        }
    });
}

/// After the cut-over: keeps the replaced generation running for the grace
/// period, so the other processes have switched before its shards close,
/// then runs `stop` (which closes its shards with 1000 and releases its
/// leases), and closes `overlap` once its window has passed.
pub(super) fn retire(
    stop: impl Future<Output = ()> + Send + 'static,
    overlap: Overlap,
    clock: Arc<dyn Clock>,
    shutdown: &Cancellation,
    tracker: &TaskTracker,
) {
    let shutdown = shutdown.clone();
    let _ = tracker.spawn(async move {
        tokio::select! {
            () = clock.sleep(DEFAULT_CUTOVER_GRACE) => {}
            () = shutdown.cancelled() => {}
        }
        stop.await;
        tokio::select! {
            () = clock.sleep(DEFAULT_OVERLAP_WINDOW) => {}
            () = shutdown.cancelled() => {}
        }
        overlap.close();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_runs_its_scaled_share() {
        let configured = Shards {
            start: 2,
            end: 4,
            total: 4,
        };
        assert_eq!(scaled(configured, 4), Some(configured));
        assert_eq!(
            scaled(configured, 6),
            Some(Shards {
                start: 3,
                end: 6,
                total: 6
            })
        );
    }
}
