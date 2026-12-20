//! Resharding a bot whose shards run in several processes.
//!
//! A bot that outgrows its shard count gets close code 4011 (sharding
//! required) on a shard. When its shards are split across processes, no
//! single process can start the new shards alone: the processes agree on a
//! new *shard generation* through the [`GenerationStore`] record in their
//! shared store, and this module holds the process side of that protocol:
//!
//! - [`next_total`] and [`preparation_lead`]: the shard count of the next
//!   generation and how long the processes get to bring it up.
//! - [`rescale`]: which shards of the new generation a process runs,
//!   derived from the range it runs now, so that the processes split the
//!   new generation among themselves without talking to each other.
//! - [`GenerationWatch`]: follows the record, so every process learns of a
//!   requested generation and of the cut-over, and gives up a preparation
//!   that missed its deadline.
//!
//! The hand-over itself (starting the new shards with their events
//! withheld from handlers until the cut-over, then closing the old ones
//! after a grace period) is up to the owner of the shards.

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Clock;
use rda_store::generation::{GenerationRecord, GenerationStore};
use rda_store::identify::IDENTIFY_INTERVAL;

/// How often a [`GenerationWatch`] reads the record: once a second.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// How long a process keeps the old generation's shards running after it
/// saw the cut-over: 5 seconds, several poll intervals, so the other
/// processes have seen the cut-over and started dispatching the new
/// generation's events before the old shards stop.
pub const DEFAULT_CUTOVER_GRACE: Duration = Duration::from_secs(5);

/// The shortest time the processes get to bring up a new generation.
const MIN_LEAD: Duration = Duration::from_secs(120);

/// Time for connecting and receiving `READY`, on top of the identify
/// pacing.
const CONNECT_ALLOWANCE: Duration = Duration::from_secs(60);

/// The shard count of the generation after one of `old` shards, when
/// Discord recommends `recommended`: the recommendation, at least one more
/// than `old`, rounded up to a multiple of `multiple` (the shard number
/// Discord assigned for large bot sharding, if any).
///
/// # Examples
///
/// ```
/// use rda_gateway::persist::generation::next_total;
///
/// assert_eq!(next_total(2, 4, None), 4);
/// assert_eq!(next_total(4, 4, None), 5, "the recommendation is not enough");
/// assert_eq!(next_total(16, 20, Some(16)), 32);
/// ```
pub fn next_total(old: u32, recommended: u32, multiple: Option<u32>) -> u32 {
    // discord: discord-api-docs developers/events/gateway.mdx, "Sharding for
    // Large Bots": the count must be a multiple of the assigned number,
    // otherwise Discord closes with 4010.
    let total = recommended.max(old.saturating_add(1));
    match multiple.filter(|&multiple| multiple > 1) {
        Some(multiple) => total.div_ceil(multiple).saturating_mul(multiple),
        None => total,
    }
}

/// How long the processes get to bring up a generation of `total` shards
/// with `max_concurrency` identify buckets: twice the time the identify
/// pacing needs to start them all, plus a minute for connecting, and at
/// least two minutes. A preparation that takes longer is given up (see
/// [`GenerationWatch`]).
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use rda_gateway::persist::generation::preparation_lead;
///
/// assert_eq!(preparation_lead(8, 16), Duration::from_secs(120));
/// // 64 rounds of five seconds, twice, plus a minute.
/// assert_eq!(preparation_lead(1024, 16), Duration::from_secs(700));
/// ```
pub fn preparation_lead(total: u32, max_concurrency: u16) -> Duration {
    // discord: discord-api-docs developers/events/gateway.mdx, "Max
    // Concurrency": one identify per bucket every five seconds.
    let rounds = total.div_ceil(u32::from(max_concurrency.max(1)));
    IDENTIFY_INTERVAL
        .saturating_mul(rounds.saturating_mul(2))
        .saturating_add(CONNECT_ALLOWANCE)
        .max(MIN_LEAD)
}

/// The shards `start..end` of a generation of `new_total` that a process
/// running shards `start..end` of `old_total` runs, or `None` when it runs
/// none of them.
///
/// Both bounds are scaled by `new_total / old_total` and rounded down to a
/// multiple of `align` (the bot's `max_concurrency`, so every process owns
/// whole identify buckets); a range that ends at `old_total` ends at
/// `new_total`. Scaling keeps the order of the bounds, so processes whose
/// ranges split `0..old_total` between them split `0..new_total` the same
/// way, each computing only its own part.
///
/// # Examples
///
/// ```
/// use rda_gateway::persist::generation::rescale;
///
/// // Two processes with 8 shards each move to 32 shards in all.
/// assert_eq!(rescale(0, 8, 16, 32, 4), Some((0, 16)));
/// assert_eq!(rescale(8, 16, 16, 32, 4), Some((16, 32)));
/// // Rounding to whole buckets can leave a small range nothing.
/// assert_eq!(rescale(1, 2, 4, 6, 4), None);
/// ```
pub fn rescale(
    start: u32,
    end: u32,
    old_total: u32,
    new_total: u32,
    align: u32,
) -> Option<(u32, u32)> {
    let align = align.max(1);
    let scale = |bound: u32| {
        if bound >= old_total {
            return new_total;
        }
        let scaled = u64::from(bound) * u64::from(new_total) / u64::from(old_total.max(1));
        let scaled = u32::try_from(scaled).unwrap_or(new_total);
        scaled - scaled % align
    };
    let (start, end) = (scale(start), scale(end));
    (start < end).then_some((start, end))
}

/// Follows a bot's [`GenerationRecord`] by reading it every
/// [poll interval](Self::interval).
///
/// [`changed`](Self::changed) returns the record whenever it is different
/// from the one it returned last, so a process learns of a requested
/// generation, of the ready reports and of the cut-over within one
/// interval. A preparation past its deadline is given up while watching
/// (any process may do that; the compare-and-set makes it happen once).
///
/// A read that fails (the store is unreachable) is logged and retried at
/// the next interval; the watch never ends by itself.
pub struct GenerationWatch {
    store: GenerationStore,
    clock: Arc<dyn Clock>,
    interval: Duration,
    initial_total: u32,
    last: Option<GenerationRecord>,
}

impl std::fmt::Debug for GenerationWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenerationWatch")
            .field("interval", &self.interval)
            .field("last", &self.last)
            .finish_non_exhaustive()
    }
}

impl GenerationWatch {
    /// Watches the record in `store`; a missing record reads as generation
    /// 0 with `initial_total` shards (the bot's configured count).
    pub fn new(store: GenerationStore, clock: Arc<dyn Clock>, initial_total: u32) -> Self {
        Self {
            store,
            clock,
            interval: DEFAULT_POLL_INTERVAL,
            initial_total,
            last: None,
        }
    }

    /// Reads the record every `interval` instead of every second (at least
    /// every millisecond).
    #[must_use]
    pub fn interval(mut self, interval: Duration) -> Self {
        self.interval = interval.max(Duration::from_millis(1));
        self
    }

    /// The record [`changed`](Self::changed) returned last, if any.
    pub fn last(&self) -> Option<&GenerationRecord> {
        self.last.as_ref()
    }

    /// Waits until the record differs from the one returned last and
    /// returns it; the first call returns the record at once.
    pub async fn changed(&mut self) -> GenerationRecord {
        let mut first = self.last.is_none();
        loop {
            if !first {
                self.clock.sleep(self.interval).await;
            }
            first = false;
            let record = match self.store.load(self.initial_total).await {
                Ok(record) => record,
                Err(error) => {
                    tracing::warn!(%error, "cannot read the shard generation record; trying again");
                    continue;
                }
            };
            let record = self.give_up_expired(record).await;
            if self.last.as_ref() != Some(&record) {
                self.last = Some(record.clone());
                return record;
            }
        }
    }

    /// Gives up the preparation in `record` if its deadline passed, and
    /// returns the record as it is then.
    async fn give_up_expired(&self, record: GenerationRecord) -> GenerationRecord {
        let Some(next) = &record.next else {
            return record;
        };
        match self.store.abort_expired(next.generation).await {
            Ok(change) => {
                if change.changed {
                    tracing::warn!(
                        generation = next.generation,
                        shards = next.total,
                        ready = next.ready_shards(),
                        "the new shard generation was not ready by its deadline; giving it up"
                    );
                }
                change.record
            }
            Err(error) => {
                tracing::warn!(%error, "cannot check the deadline of the new shard generation");
                record
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use rda_base::time::Wall;
    use rda_rt::test::TestClock;
    use rda_store::Memory;

    use super::*;

    #[test]
    fn rescaled_ranges_split_the_new_generation_without_gaps() {
        for (old, new, align) in [(16, 32, 4), (12, 40, 4), (6, 7, 1), (64, 96, 16), (3, 5, 1)] {
            let per = (old / 4).max(1);
            let mut next = 0;
            let mut start = 0;
            while start < old {
                let end = (start + per).min(old);
                if let Some((from, to)) = rescale(start, end, old, new, align) {
                    assert_eq!(from, next, "{start}..{end} of {old} -> {new}");
                    assert!(from.is_multiple_of(align));
                    next = to;
                }
                start = end;
            }
            assert_eq!(next, new, "{old} -> {new}");
        }
    }

    #[test]
    fn the_lead_follows_the_identify_pacing() {
        assert_eq!(preparation_lead(0, 0), MIN_LEAD);
        assert_eq!(preparation_lead(160, 1), Duration::from_secs(1660));
    }

    #[tokio::test(start_paused = true)]
    async fn the_watch_sees_requests_and_gives_up_late_preparations() {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let shared: Arc<dyn Clock> = Arc::new(clock.clone());
        let store = GenerationStore::new(Arc::new(Memory::new(Arc::clone(&shared))));
        let mut watch = GenerationWatch::new(store.clone(), shared, 4);
        assert_eq!(watch.changed().await, GenerationRecord::new(0, 4));
        let seen = watch.last().cloned().unwrap();
        store
            .request(&seen, 8, Duration::from_secs(10))
            .await
            .unwrap();
        let prepared = watch.changed().await;
        assert_eq!(prepared.next.as_ref().map(|next| next.total), Some(8));
        // The deadline passes without the generation getting ready.
        clock.advance(Duration::from_secs(10)).await;
        assert_eq!(watch.changed().await, GenerationRecord::new(0, 4));
        assert_eq!(store.load(4).await.unwrap(), GenerationRecord::new(0, 4));
    }
}
