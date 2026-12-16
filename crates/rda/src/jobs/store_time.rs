//! An estimate of the store's clock, for the run times the jobs write.
//!
//! Run times, claim lapses and due times are store times: a networked
//! store (Redis, PostgreSQL) compares them with its own clock, which may
//! differ from this host's wall clock by minutes. Times measured on the
//! local clock and written to the store (a retry after its backoff, a job
//! delayed with `Schedule::after`) would then land too early or
//! too late by that difference. [`StoreTime`] keeps the difference, as
//! measured from the store times the store returns (claims, renewals and
//! [`Kv::now`](rda_store::Kv::now)), and turns local wall times into
//! store times.
//!
//! A backend that runs on the process's own clock (the memory store)
//! measures no difference, so its times are the clock's, unchanged.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use rda_base::time::{Clock, Mono, Wall};
use rda_store::queue::ClaimedJob;

use crate::store::Store;

/// How long a measured difference is trusted before an enqueue that
/// needs it measures it again.
const STALE_AFTER: Duration = Duration::from_secs(600);

/// The difference between the store's clock and the local wall clock.
#[derive(Default)]
pub(super) struct StoreTime {
    /// Store time minus local wall time, in milliseconds.
    offset: AtomicI64,
    /// The monotonic time of the last measurement in nanoseconds, plus
    /// one; zero when none was made.
    measured: AtomicU64,
}

impl StoreTime {
    /// Records that the store's clock read `store_now` while a request
    /// sent at `sent` (monotonic) was in flight; the request returned
    /// just now. The local time it is compared with is the middle of the
    /// round trip, so the error is at most half of it. A difference
    /// within that error (and at least within one millisecond) counts as
    /// none, so a store on the process's own clock reads as exact.
    pub(super) fn observe(&self, clock: &dyn Clock, sent: Mono, store_now: Wall) {
        let now = clock.mono();
        let half_trip = now.saturating_duration_since(sent) / 2;
        let local = clock.wall().saturating_sub(half_trip);
        let offset = store_now
            .as_unix_millis()
            .saturating_sub(local.as_unix_millis());
        let error = i64::try_from(half_trip.as_millis())
            .unwrap_or(i64::MAX)
            .max(1);
        let offset = if offset.abs() <= error { 0 } else { offset };
        self.offset.store(offset, Ordering::Relaxed);
        self.measured
            .store(now.as_nanos().saturating_add(1), Ordering::Relaxed);
    }

    /// Records the store time of `claim`, made by a claim or renewal
    /// request sent at `sent` with `visibility`: the store set its lapse
    /// to its own time plus the visibility.
    pub(super) fn observe_claim(
        &self,
        clock: &dyn Clock,
        sent: Mono,
        claim: &ClaimedJob,
        visibility: Duration,
    ) {
        self.observe(clock, sent, claimed_at(claim, visibility));
    }

    /// The store's current time, estimated from the local wall clock and
    /// the last measured difference (none before the first measurement).
    pub(super) fn now(&self, clock: &dyn Clock) -> Wall {
        let local = clock.wall().as_unix_millis();
        let offset = self.offset.load(Ordering::Relaxed);
        Wall::from_unix_millis(local.saturating_add(offset))
    }

    /// Whether a difference was measured within the last
    /// [`STALE_AFTER`].
    fn is_fresh(&self, clock: &dyn Clock) -> bool {
        match self.measured.load(Ordering::Relaxed) {
            0 => false,
            plus_one => {
                let at = Mono::from_nanos(plus_one - 1);
                clock.mono().saturating_duration_since(at) < STALE_AFTER
            }
        }
    }

    /// Measures the difference again with [`Kv::now`](rda_store::Kv::now)
    /// when the last measurement is stale. A failed measurement is
    /// logged and keeps the last one (or none).
    pub(super) async fn refresh(&self, store: &Store) {
        let clock = &**store.clock();
        if self.is_fresh(clock) {
            return;
        }
        let sent = clock.mono();
        match store.kv().now().await {
            Ok(store_now) => self.observe(clock, sent, store_now),
            Err(error) => {
                tracing::warn!(%error, "could not read the store's clock; delayed jobs are timed by the local clock");
            }
        }
    }
}

/// When the store made `claim` (store time), a claim or renewal for
/// `visibility`: every backend sets the lapse to its own time plus the
/// visibility, in whole milliseconds.
pub(super) fn claimed_at(claim: &ClaimedJob, visibility: Duration) -> Wall {
    claim.locked_until.saturating_sub(visibility)
}
