//! Resharding when the bot's shards run in several processes.
//!
//! With a shard range and a store the processes share, a 4011 close
//! (sharding required) does not stop the client. The processes agree on a
//! new shard generation through the generation record in the store
//! (`rda_store::generation`):
//!
//! 1. The process whose shard got 4011 asks for the next generation, with
//!    the shard count Discord now recommends. The shard stays stopped
//!    (Discord refuses it); its guilds receive nothing until the cut-over.
//! 2. Every process, watching the record, starts its part of the new
//!    generation *held*: the shards connect and fill the cache, but their
//!    events reach no handler, while the old generation keeps serving.
//!    Once all of its new shards received `READY`, the process reports
//!    them ready.
//! 3. The last report cuts over. Every process that sees it releases its
//!    new shards, moves commands, health and jobs to them, and keeps the
//!    old shards running for a short grace period before closing them, so
//!    no event falls between the processes' switches. Within a process the
//!    overlap drops the second copy of an event; across processes an event
//!    of that grace period can reach the handlers twice.
//!
//! A preparation that misses its deadline is given up, and the process
//! with the stopped shard asks again.
//!
//! With persisted sessions (`persist`), each generation keeps its own
//! session records and leases: a process takes the leases of its part of
//! the new generation before starting those shards, saves the sessions of
//! both its serving and its prepared shards at shutdown, and resumes the
//! sessions of the generation the bot runs when it starts. After the
//! cut-over the old shards close with code 1000 and their leases are
//! released.

use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
pub(super) use rda_gateway::persist::generation::GenerationStep as Step;
use rda_gateway::persist::generation::{
    DEFAULT_CUTOVER_GRACE, GenerationSteps, GenerationWatch, next_total, preparation_lead, rescale,
};
use rda_gateway::shard::close::FatalReason;
use rda_gateway::shard::control::{self, ShardHandle};
use rda_gateway::shard::identify::SessionStartGate;
use rda_gateway::shard::overlap::{DEFAULT_OVERLAP_WINDOW, Overlap};
use rda_http::client::Http;
use rda_rt::tokio::{Cancellation, TaskTracker};
use rda_store::generation::{GenerationRecord, GenerationStore};

use super::reshard::{Generation, Launcher, PrepareError, ReadyWatch};
use crate::config::ShardRange;

/// How long a failed request for a new generation waits before trying
/// again.
const RETRY_AFTER: Duration = Duration::from_secs(10);

/// The leases of this process's part of a generation being prepared, once
/// taken: `None` when the client stopped first. Without persisted
/// sessions there are none to take.
#[cfg(feature = "persist")]
pub(super) type Acquired = Option<crate::persist::Started>;
/// The leases of this process's part of a generation being prepared; none
/// without persisted sessions.
#[cfg(not(feature = "persist"))]
pub(super) type Acquired = std::convert::Infallible;

/// The generation (number and shard count) this process should run next
/// to its serving generation `current`: the one waiting for its cut-over,
/// else the one the record says is being prepared.
#[cfg_attr(not(feature = "persist"), allow(dead_code))]
pub(super) fn wanted(
    coordinator: &Coordinator,
    pending_cutover: Option<(u64, u32)>,
    current: u64,
) -> Option<(u64, u32)> {
    pending_cutover
        .or_else(|| {
            let next = coordinator.last()?.next.as_ref()?;
            Some((next.generation, next.total))
        })
        .filter(|(generation, _)| *generation == current + 1)
}

/// One process's part in resharding across processes.
pub(super) struct Coordinator {
    store: GenerationStore,
    steps: GenerationSteps,
    /// The shard range the process was configured with.
    configured: ShardRange,
}

impl Coordinator {
    /// A coordinator for a process configured with `configured`, on the
    /// record in `store`.
    pub(super) fn new(
        store: GenerationStore,
        clock: Arc<dyn Clock>,
        configured: ShardRange,
    ) -> Self {
        Self {
            steps: GenerationSteps::new(GenerationWatch::new(
                store.clone(),
                clock,
                configured.total(),
            )),
            store,
            configured,
        }
    }

    /// The store of the record.
    pub(super) fn store(&self) -> &GenerationStore {
        &self.store
    }

    /// Reads the generation the processes run now, before the shards
    /// start. A generation being prepared is reported by the first
    /// [`step`](Self::step).
    ///
    /// # Errors
    ///
    /// The store's error when the record cannot be read.
    pub(super) async fn start(&mut self) -> Result<GenerationRecord, rda_store::StoreError> {
        let record = self.store.load(self.configured.total()).await?;
        self.steps.start_at(&record);
        Ok(record)
    }

    /// The shards of a generation of `total` this process runs: its
    /// configured range scaled to `total`. `None` when it runs none.
    pub(super) fn range_for(&self, total: u32) -> Option<ShardRange> {
        if total == self.configured.total() {
            return Some(self.configured);
        }
        // Not rounded to identify buckets: the processes share an identify
        // queue, which paces each bucket whatever the ranges are.
        let (start, end) = rescale(
            self.configured.start(),
            self.configured.end(),
            self.configured.total(),
            total,
            1,
        )?;
        ShardRange::new(start, end, total).ok()
    }

    /// Waits for the next change of the record that the process acts on.
    pub(super) async fn step(&mut self) -> Step {
        self.steps.next().await
    }

    /// The record as last seen.
    pub(super) fn last(&self) -> Option<&GenerationRecord> {
        self.steps.last()
    }

    /// Asks for the generation after `seen`, with the shard count Discord
    /// recommends now, until the request is written or another process's
    /// request or cut-over makes it unnecessary. Returns whether this
    /// process wrote it.
    ///
    /// # Errors
    ///
    /// A [`PrepareError`] when this process's new shards would use the
    /// reserve of the daily session starts; failures to reach Discord or
    /// the store are retried.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn request(
        store: GenerationStore,
        http: Http,
        clock: Arc<dyn Clock>,
        seen: GenerationRecord,
        configured: ShardRange,
        multiple: Option<u32>,
        starts: Option<Arc<SessionStartGate>>,
    ) -> Result<bool, PrepareError> {
        loop {
            match Self::try_request(
                &store,
                &http,
                &seen,
                configured,
                multiple,
                starts.as_deref(),
            )
            .await
            {
                Ok(written) => return Ok(written),
                Err(Attempt::Fatal(error)) => return Err(error),
                Err(Attempt::Retry(message)) => {
                    tracing::warn!(
                        "cannot ask for a new shard generation yet: {message}; trying again"
                    );
                    clock.sleep(RETRY_AFTER).await;
                }
            }
        }
    }

    async fn try_request(
        store: &GenerationStore,
        http: &Http,
        seen: &GenerationRecord,
        configured: ShardRange,
        multiple: Option<u32>,
        starts: Option<&SessionStartGate>,
    ) -> Result<bool, Attempt> {
        let gateway = http
            .api()
            .get_bot_gateway()
            .await
            .map_err(|error| Attempt::Retry(format!("cannot read the shard count: {error}")))?;
        // discord: discord-api-docs developers/events/gateway.mdx,
        // "Sharding": the recommended count.
        let recommended = u32::try_from(gateway.shards.max(1)).unwrap_or(1);
        let total = next_total(seen.total, recommended, multiple);
        let max_concurrency =
            u16::try_from(gateway.session_start_limit.max_concurrency.max(1)).unwrap_or(u16::MAX);
        if let Some(starts) = starts {
            // discord: discord-api-docs developers/events/gateway.mdx,
            // "Session Start Limit Object": every new shard identifies.
            starts.update(&gateway.session_start_limit);
            starts.publish(&gateway.session_start_limit).await;
            starts.set_shard_total(total);
            let own = rescale(
                configured.start(),
                configured.end(),
                configured.total(),
                total,
                1,
            )
            .map_or(0, |(start, end)| end - start);
            starts.check_mass(own).map_err(|reason| {
                Attempt::Fatal(PrepareError {
                    reason,
                    message: format!(
                        "{own} new shards would each use a session start, and only {} are left: \
                         {reason}",
                        starts.remaining()
                    ),
                })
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
                "Discord requires more shards (close code 4011): asked every process of the bot \
                 to start a new generation of shards"
            );
        }
        Ok(change.changed)
    }
}

/// A request for a new generation under way; see [`request`].
pub(super) type Requesting =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, PrepareError>> + Send>>;

/// Asks for the generation after the one `coordinator` last saw, with the
/// shard count Discord recommends now; see [`Coordinator::request`].
pub(super) fn request(
    coordinator: &Coordinator,
    http: &Http,
    clock: &Arc<dyn Clock>,
    multiple: Option<u32>,
    starts: Option<Arc<SessionStartGate>>,
) -> Requesting {
    let seen = coordinator
        .last()
        .cloned()
        .unwrap_or_else(|| GenerationRecord::new(0, coordinator.configured.total()));
    Box::pin(Coordinator::request(
        coordinator.store.clone(),
        http.clone(),
        Arc::clone(clock),
        seen,
        coordinator.configured,
        multiple,
        starts,
    ))
}

/// Gives up the preparation of `generation` in the background.
pub(super) fn abandon(store: GenerationStore, generation: u64, tracker: &TaskTracker) {
    // Tracked: shutdown waits for it.
    let _ = tracker.spawn(async move {
        if let Err(error) = store.abort(generation).await {
            tracing::warn!(%error, generation, "cannot give up the new shard generation");
        }
    });
}

/// Reports the shards `slice` of `generation` ready once `watch` saw each
/// of them receive `READY`, retrying while the store cannot be reached,
/// until the generation's shards stop (`stop`).
pub(super) fn report_ready(
    store: GenerationStore,
    generation: u64,
    slice: ShardRange,
    watch: Arc<ReadyWatch>,
    clock: Arc<dyn Clock>,
    tracker: &TaskTracker,
    stop: &Cancellation,
) {
    let stop = stop.clone();
    let report = async move {
        rda_gateway::persist::generation::report_ready(
            &store,
            generation,
            slice.start(),
            slice.end(),
            &watch,
            &*clock,
        )
        .await;
    };
    // Tracked: it ends with the report or when the generation stops.
    let _ = tracker.spawn(async move {
        tokio::select! {
            () = report => {}
            () = stop.cancelled() => {}
        }
    });
}

/// This process's part of `generation` (of `total` shards) when it took
/// over without this process preparing it: started now, released at once.
/// A process that runs none of its shards gets a generation without
/// running shards.
pub(super) fn launch_late(
    launcher: &Launcher,
    generation: u64,
    total: u32,
    coordinator: &Coordinator,
) -> (Generation, Option<Arc<ReadyWatch>>) {
    match coordinator.range_for(total) {
        Some(slice) => {
            let (generation, watch) = launcher.launch_held(generation, slice, &mut |_, _| {});
            (generation, Some(watch))
        }
        None => {
            tracing::warn!(
                generation,
                "this process runs none of the new generation's shards"
            );
            let range = ShardRange::full(total.max(1)).expect("a shard count of at least one");
            let handles = (0..range.total()).map(|_| control::channel().0).collect();
            (
                Generation {
                    number: generation,
                    range,
                    shards: 0..0,
                    handles,
                    cancel: launcher.stop.child(),
                    presence: launcher.inner.presences.version(),
                    parks: Vec::new(),
                    watch: None,
                    waiting: None,
                },
                None,
            )
        }
    }
}

/// Stops the replaced generation `old` (whose shards' handles are
/// `handles`) after the cut-over grace period, so the other processes have
/// switched before its shards close, then runs `release` (which gives up
/// its session leases), and closes the overlap once its window has passed
/// after that.
///
/// The shards are stopped through their handles, so they close with code
/// 1000: their sessions end, and nobody resumes a replaced generation.
pub(super) fn retire(
    old: Generation,
    handles: Vec<ShardHandle>,
    release: Option<BoxFuture<'static, ()>>,
    overlap: Overlap,
    clock: Arc<dyn Clock>,
    stop: &Cancellation,
    tracker: &TaskTracker,
) {
    let stop = stop.clone();
    // Tracked: it ends with the window or at shutdown.
    let _ = tracker.spawn(async move {
        tokio::select! {
            () = clock.sleep(DEFAULT_CUTOVER_GRACE) => {}
            () = stop.cancelled() => {}
        }
        for handle in &handles {
            handle.stop();
        }
        old.cancel.cancel();
        if let Some(release) = release {
            release.await;
        }
        tokio::select! {
            () = clock.sleep(DEFAULT_OVERLAP_WINDOW) => {}
            () = stop.cancelled() => {}
        }
        overlap.close();
    });
}

/// Why one request for a new generation did not go through.
enum Attempt {
    /// Try again later.
    Retry(String),
    /// Stop the client.
    Fatal(PrepareError),
}

/// The fatal reason when the shard generation moved on without this
/// process (it missed a whole generation).
pub(super) fn left_behind(seen: u64, now: u64) -> PrepareError {
    PrepareError {
        reason: FatalReason::ShardingRequired,
        message: format!(
            "the bot's processes moved from shard generation {seen} to {now} without this one; \
             restart it to join the current generation"
        ),
    }
}

#[cfg(test)]
mod tests {
    use rda_base::time::Wall;
    use rda_rt::test::TestClock;
    use rda_store::Memory;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_process_runs_its_scaled_share() {
        let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(1)));
        let store = GenerationStore::new(Arc::new(Memory::new(Arc::clone(&clock))));
        let coordinator = Coordinator::new(store, clock, ShardRange::new(2, 4, 4).unwrap());
        assert_eq!(coordinator.range_for(4), ShardRange::new(2, 4, 4).ok());
        assert_eq!(coordinator.range_for(6), ShardRange::new(3, 6, 6).ok());
    }
}
