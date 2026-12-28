//! What runs beside a bot: clearing out what is over.

use std::sync::Arc;

use rda_base::time::Clock;

/// Removes the expired entries of `store` every hour, forever.
pub(super) async fn run_purges(store: crate::store::Store, clock: Arc<dyn Clock>) {
    loop {
        clock.sleep(crate::jobs::PURGE_INTERVAL).await;
        match store.purge_expired().await {
            Ok(purged) => tracing::debug!(purged, "purged expired store entries"),
            Err(error) => tracing::warn!(%error, "could not purge expired store entries"),
        }
    }
}

/// Runs the sweepers the cache's policy needs, each at its own interval,
/// forever. A sweep that panics, in a filter of the policy, is given up
/// until its next turn.
#[cfg(feature = "cache")]
pub(super) async fn run_sweepers(cache: Arc<rda_cache::Cache>, clock: Arc<dyn Clock>) {
    let sweepers = cache.sweepers();
    let start = clock.mono();
    let mut next: Vec<_> = sweepers
        .iter()
        .map(|(_, interval)| start + *interval)
        .collect();
    loop {
        let Some(&due) = next.iter().min() else {
            return;
        };
        clock.sleep_until(due).await;
        let now = clock.mono();
        for ((sweeper, interval), next) in sweepers.iter().zip(&mut next) {
            if *next <= now {
                let wall = clock.wall();
                let sweep = std::panic::AssertUnwindSafe(|| cache.sweep(*sweeper, wall));
                match std::panic::catch_unwind(sweep) {
                    Ok(0) => {}
                    Ok(removed) => tracing::debug!(?sweeper, removed, "cache sweep"),
                    Err(_) => tracing::error!(
                        ?sweeper,
                        "a cache sweep panicked, so it removed nothing or not everything; \
                         check the filters of the cache policy"
                    ),
                }
                *next = now + *interval;
                // Each looks at the whole cache: let other tasks in between.
                tokio::task::yield_now().await;
            }
        }
    }
}
