//! Gateway commands from workers: read from the shards' command streams
//! and sent on the shards.
//!
//! Each shard's commands go through its handle in order, so they count
//! against the shard's outgoing limit (120 per 60 seconds, with room kept
//! for heartbeats) like the proxy's own. A member request that names a
//! reply partition registers its nonce in [`Routes`], and the publisher
//! sends the request's chunks to that partition, where the requesting
//! worker reads them.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::metrics::{MetricsSink as _, PROXY_GATEWAY_COMMANDS_TOTAL, Registry};
use rda_base::time::{Clock, Mono};
use rda_gateway::shard::control::ShardHandle;
use rda_gateway::source::command::{self, CommandKind, ShardCommand};
use rda_rt::tokio::{Cancellation, TaskTracker};
use tokio::sync::mpsc;

use super::bus::Reader;
use super::health::GatewayStats;

/// How old a member request or voice state may be when it is read; older
/// ones are dropped, as their sender stopped waiting. Presence updates are
/// always applied.
const MAX_AGE: Duration = Duration::from_secs(60);
/// How long a member request's nonce routes its chunks: the longest a
/// worker waits for the whole answer.
const ROUTE_TTL: Duration = Duration::from_secs(120);
/// The most nonces routed at once; the oldest is dropped beyond.
const MAX_ROUTES: usize = 4096;
/// How long to wait after Redis failed.
const RETRY: Duration = Duration::from_secs(1);

/// The outcomes counted in `rda_proxy_gateway_commands_total{outcome}`:
/// sent (the shard took it), failed (the shard refused it: not
/// connected, queue full, ...), stale (a member request or voice state
/// that waited too long) and rejected (did not decode: wrong MAC, not a
/// command a shard may send).
const OUTCOMES: [&str; 4] = ["sent", "failed", "stale", "rejected"];

/// Counters of the command forwarding, in the proxy's registry.
#[derive(Debug)]
pub(crate) struct CommandStats {
    metrics: Arc<Registry>,
    /// The reader's rejected entries counted so far; the reader keeps a
    /// running total.
    rejected: AtomicU64,
}

impl CommandStats {
    /// Counters in `metrics`, every outcome starting at `0`.
    pub(crate) fn new(metrics: Arc<Registry>) -> Self {
        for outcome in OUTCOMES {
            metrics.add(PROXY_GATEWAY_COMMANDS_TOTAL, &[outcome], 0);
        }
        Self {
            metrics,
            rejected: AtomicU64::new(0),
        }
    }

    /// Counts one command with `outcome` (`sent`, `failed` or `stale`).
    pub(crate) fn count(&self, outcome: &'static str) {
        debug_assert!(OUTCOMES.contains(&outcome), "{outcome}");
        self.metrics
            .increment(PROXY_GATEWAY_COMMANDS_TOTAL, &[outcome]);
    }

    /// How many commands had `outcome`.
    #[cfg(test)]
    pub(crate) fn get(&self, outcome: &str) -> u64 {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        self.metrics
            .value(PROXY_GATEWAY_COMMANDS_TOTAL, &[outcome])
            .map_or(0, |value| value as u64)
    }

    /// Brings the `rejected` count up to `total`, the reader's running
    /// total of entries that did not decode.
    pub(super) fn rejected(&self, total: u64) {
        let before = self.rejected.swap(total, Ordering::Relaxed);
        if total > before {
            self.metrics
                .add(PROXY_GATEWAY_COMMANDS_TOTAL, &["rejected"], total - before);
        }
    }
}

/// Where the chunks of member requests from workers go, by shard and
/// nonce.
#[derive(Debug, Default)]
pub(crate) struct Routes {
    routes: Mutex<HashMap<(u32, String), (u32, Mono)>>,
}

impl Routes {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<(u32, String), (u32, Mono)>> {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends the chunks with `nonce` on `shard` to `partition` until
    /// `expires`.
    fn insert(&self, shard: u32, nonce: String, partition: u32, expires: Mono) {
        let mut routes = self.lock();
        if routes.len() >= MAX_ROUTES {
            let oldest = routes
                .iter()
                .min_by_key(|(_, (_, expires))| *expires)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                routes.remove(&oldest);
            }
        }
        routes.insert((shard, nonce), (partition, expires));
    }

    /// Whether no route is registered; the publisher then skips looking.
    pub(crate) fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// The partition for the reply with `nonce` on `shard`; `last` removes
    /// the route (the last chunk, or a rate limit that ends the request).
    pub(crate) fn route(&self, shard: u32, nonce: &str, last: bool, now: Mono) -> Option<u32> {
        let mut routes = self.lock();
        routes.retain(|_, (_, expires)| *expires > now);
        let key = (shard, nonce.to_owned());
        let partition = routes.get(&key).map(|(partition, _)| *partition);
        if last {
            routes.remove(&key);
        }
        partition
    }
}

/// Reads the commands for the shards in `handles` (by shard number) and
/// sends them, until `cancel` fires. `first` is sent before anything read.
pub(crate) async fn run(
    mut reader: Reader,
    mut first: Vec<ShardCommand>,
    handles: HashMap<u32, ShardHandle>,
    routes: Arc<Routes>,
    clock: Arc<dyn Clock>,
    stats: Arc<GatewayStats>,
    cancel: Cancellation,
) {
    let tracker = TaskTracker::new();
    let mut queues: HashMap<u32, mpsc::UnboundedSender<ShardCommand>> = HashMap::new();
    loop {
        let read = if first.is_empty() {
            tokio::select! {
                () = cancel.cancelled() => break,
                read = reader.read() => read,
            }
        } else {
            Ok(std::mem::take(&mut first))
        };
        stats.commands.rejected(reader.rejected());
        let commands = match read {
            Ok(commands) => commands,
            Err(error) => {
                tracing::warn!(%error, "reading worker commands failed; retrying");
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = clock.sleep(RETRY) => continue,
                }
            }
        };
        for command in commands {
            let age = Duration::from_millis(
                u64::try_from(clock.wall().as_unix_millis() - command.sent_at.as_unix_millis())
                    .unwrap_or(0),
            );
            if command.kind != CommandKind::Presence && age > MAX_AGE {
                stats.commands.count("stale");
                tracing::debug!(shard = command.shard, kind = ?command.kind, "dropped a stale worker command");
                continue;
            }
            if let (Some(partition), Some(nonce)) = (command.reply_partition, command.nonce()) {
                routes.insert(
                    command.shard,
                    nonce,
                    partition,
                    clock.mono().saturating_add(ROUTE_TTL),
                );
            }
            let Some(handle) = handles.get(&command.shard) else {
                continue;
            };
            let queue = queues.entry(command.shard).or_insert_with(|| {
                let (queue, received) = mpsc::unbounded_channel();
                let _ = tracker.spawn(send_in_order(
                    command.shard,
                    handle.clone(),
                    received,
                    Arc::clone(&stats),
                ));
                queue
            });
            let _ = queue.send(command);
        }
    }
    drop(queues);
    tracker.cancellation().cancel();
    let _ = tracker.shutdown(&*clock, Duration::from_secs(1)).await;
}

/// Sends the commands of one shard in the order they were read.
async fn send_in_order(
    shard: u32,
    handle: ShardHandle,
    mut commands: mpsc::UnboundedReceiver<ShardCommand>,
    stats: Arc<GatewayStats>,
) {
    while let Some(command) = commands.recv().await {
        let kind = command.kind;
        match command::deliver(&handle, command).await {
            Ok(()) => {
                stats.commands.count("sent");
            }
            Err(error) => {
                stats.commands.count("failed");
                tracing::warn!(shard, ?kind, %error, "a shard could not send a worker's command");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_expire_and_end_with_the_last_chunk() {
        let routes = Routes::default();
        let at = |seconds: u64| Mono::from_nanos(seconds * 1_000_000_000);
        routes.insert(0, "a".into(), 3, at(10));
        routes.insert(1, "a".into(), 5, at(10));
        assert_eq!(routes.route(0, "a", false, at(1)), Some(3));
        assert_eq!(routes.route(2, "a", false, at(1)), None, "per shard");
        assert_eq!(routes.route(0, "a", true, at(1)), Some(3));
        assert_eq!(
            routes.route(0, "a", false, at(1)),
            None,
            "the last chunk ends it"
        );
        assert_eq!(routes.route(1, "a", false, at(11)), None, "expired");
        assert!(routes.is_empty());
    }

    #[test]
    fn the_oldest_route_makes_room() {
        let routes = Routes::default();
        let at = |seconds: u64| Mono::from_nanos(seconds * 1_000_000_000);
        for index in 0..MAX_ROUTES {
            routes.insert(0, index.to_string(), 1, at(100 + index as u64));
        }
        routes.insert(0, "new".into(), 2, at(1_000_000));
        assert_eq!(routes.route(0, "0", false, at(1)), None);
        assert_eq!(routes.route(0, "new", false, at(1)), Some(2));
        assert_eq!(routes.route(0, "1", false, at(1)), Some(1));
    }
}
