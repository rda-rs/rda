//! Crash-loop protection of the gateway proxy: the fatal error marker in
//! Redis that the RDA client uses too (see
//! [`rda_gateway::persist::fatal`]).
//!
//! When the proxy stops because of a setting only its operator can fix (a
//! rejected token, intents Discord refuses, an invalid shard setting, or
//! 4011 while it cannot reshard), it writes the marker under its token's
//! key. A start with the same token, intents and `--shards` reads it
//! before it contacts Discord and waits: 1 minute after the first such
//! stop, doubling up to 30 minutes, counted in Redis time. Meanwhile
//! `/healthz` passes with `fatal: <reason>` and `/readyz` fails. The
//! marker is deleted once every shard of a run has a session, and it
//! expires after a day. `rda-proxy fatal status|clear` shows and deletes
//! it by hand ([`manage`]).

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Clock;
use rda_gateway::persist::fatal::FatalMarkers;
use rda_redis::RedisStore;

use super::GatewayStats;
use super::config::GatewayConfig;

/// How often a running proxy checks whether every shard has a session, to
/// delete the marker.
const READY_CHECK: Duration = Duration::from_secs(5);

/// The marker of the proxy configured by `config`, in `store`: its token,
/// its intents and the `--shards` range it was given.
pub(crate) fn markers(config: &GatewayConfig, store: &RedisStore) -> FatalMarkers {
    let markers = FatalMarkers::new(Arc::new(store.clone()), &config.token, config.intents);
    match config.shards {
        Some(shards) => markers.shards(shards.start, shards.end, shards.total),
        None => markers,
    }
}

/// Waits as long as `markers` asks after an earlier run's fatal error,
/// showing it in `stats`. `false` when `signal` came first: the proxy then
/// stops without contacting Discord.
pub(super) async fn wait(
    markers: &FatalMarkers,
    stats: &GatewayStats,
    clock: &dyn Clock,
    signal: impl Future<Output = ()>,
) -> bool {
    let Some(wait) = markers.pending().await else {
        return true;
    };
    tracing::error!(
        reason = %wait.reason,
        wait_secs = wait.remaining.as_secs(),
        "the last run with this token stopped with a fatal error; waiting before connecting to \
         Discord again, so a restart loop does not use up session starts. Fix the cause (for \
         example set the current bot token, or enable the intents in the Developer Portal), \
         then run `rda-proxy fatal clear` with the same settings to start at once; other \
         `--intents` or `--shards` also start at once"
    );
    stats.set_fatal(Some(format!(
        "{} (the last run stopped with this; connecting again in {} s)",
        wait.reason,
        wait.remaining.as_secs()
    )));
    let waited = tokio::select! {
        () = clock.sleep(wait.remaining) => true,
        () = signal => false,
    };
    stats.set_fatal(None);
    waited
}

/// What `rda-proxy fatal` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Manage {
    /// Shows the marker.
    Status,
    /// Deletes it.
    Clear,
}

/// Runs `rda-proxy fatal status|clear` for the proxy configured by
/// `config` and returns what to print. Connects to Redis only, never to
/// Discord.
///
/// # Errors
///
/// A message when Redis cannot be reached or fails.
pub(crate) async fn manage(config: &GatewayConfig, action: Manage) -> Result<String, String> {
    let store = RedisStore::builder(&config.redis_url)
        .prefix(&config.prefix)
        .connect()
        .await
        // The error never holds the URL, so never its password.
        .map_err(|error| format!("cannot connect to Redis: {error}"))?;
    let markers = markers(config, &store);
    let failed = |error| format!("Redis failed: {error}");
    match action {
        Manage::Clear => Ok(if markers.remove().await.map_err(failed)? {
            "deleted the fatal error marker; the next start connects at once\n".to_owned()
        } else {
            "there was no fatal error marker\n".to_owned()
        }),
        Manage::Status => Ok(match markers.status().await.map_err(failed)? {
            None => "no fatal error marker: the next start connects at once\n".to_owned(),
            Some(status) => {
                let mut out = format!(
                    "the last run stopped with a fatal error ({} in a row): {}\n",
                    status.count, status.reason
                );
                if !status.same_settings {
                    out.push_str(
                        "it was recorded with other intents or shards: a start with these \
                         settings connects at once\n",
                    );
                } else if status.remaining.is_zero() {
                    out.push_str("the wait is over: the next start connects at once\n");
                } else {
                    out.push_str(&format!(
                        "a start with the same settings waits {} s more; fix the cause, then run \
                         `rda-proxy fatal clear` to start at once\n",
                        status.remaining.as_secs()
                    ));
                }
                out
            }
        }),
    }
}

/// Deletes the marker once every shard of the run has a session; never
/// completes.
pub(super) async fn clear_once_ready(
    markers: &FatalMarkers,
    stats: &GatewayStats,
    clock: &dyn Clock,
) {
    loop {
        clock.sleep(READY_CHECK).await;
        if stats.is_ready() {
            markers.clear().await;
            break;
        }
    }
    std::future::pending::<()>().await;
}
