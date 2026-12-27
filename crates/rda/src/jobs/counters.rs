//! The counters of what the jobs of a [`Jobs`] went through, named after
//! the job metrics of [`metrics`](crate::metrics).

use std::sync::atomic::{AtomicU64, Ordering};

use super::Jobs;

/// What the workers and enqueues of a [`Jobs`] did since it was made,
/// from [`Jobs::counters`]: counts over every clone and every worker of
/// it in this process.
///
/// Each field is the value of a metric of [`metrics`](crate::metrics),
/// summed over its `kind` label (all job names together). A worker run by
/// the bot client also records the claim and outcome metrics per job
/// name in the client's [registry](crate::client::Client::metrics), served
/// on the health server's `/metrics`; these sums cover enqueues and
/// workers outside the client too. The `queue` label of a [`Jobs`] is
/// `rda:jobs`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobCounters {
    /// Jobs saved by an enqueue (not existing ones a unique key returned):
    /// [`JOBS_ENQUEUED_TOTAL`](crate::metrics::JOBS_ENQUEUED_TOTAL).
    pub enqueued: u64,
    /// Jobs workers claimed:
    /// [`JOBS_CLAIMED_TOTAL`](crate::metrics::JOBS_CLAIMED_TOTAL).
    pub claimed: u64,
    /// Runs that completed the job:
    /// [`JOBS_FINISHED_TOTAL`](crate::metrics::JOBS_FINISHED_TOTAL) with
    /// `outcome="done"`; the fields below are its other outcomes.
    pub done: u64,
    /// Failed runs that will be retried: `outcome="retry"`.
    pub retried: u64,
    /// Jobs put back without using an attempt (interrupted, stopped for a
    /// shutdown, an unknown type or payload version): `outcome="snooze"`.
    pub snoozed: u64,
    /// Jobs removed by [`Jobs::cancel`]: `outcome="cancel"`.
    pub cancelled: u64,
    /// Jobs that moved to the dead set: `outcome="dead"`.
    pub dead: u64,
    /// Jobs that expired by their misfire policy: `outcome="expired"`.
    pub expired: u64,
    /// Runs whose claim was lost (the job was cancelled, taken over by
    /// another worker, or replaced and the run failed), so their result was
    /// dropped: `outcome="fenced"`,
    /// and [`JOB_LEASE_LOST_TOTAL`](crate::metrics::JOB_LEASE_LOST_TOTAL).
    pub lost: u64,
}

/// The atomic counters behind [`JobCounters`].
#[derive(Default)]
pub(super) struct Counters {
    pub(super) enqueued: AtomicU64,
    pub(super) claimed: AtomicU64,
    pub(super) done: AtomicU64,
    pub(super) retried: AtomicU64,
    pub(super) snoozed: AtomicU64,
    pub(super) cancelled: AtomicU64,
    pub(super) dead: AtomicU64,
    pub(super) expired: AtomicU64,
    pub(super) lost: AtomicU64,
}

/// Adds `by` to `counter`.
pub(super) fn bump(counter: &AtomicU64, by: u64) {
    counter.fetch_add(by, Ordering::Relaxed);
}

impl Counters {
    fn snapshot(&self) -> JobCounters {
        let get = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        JobCounters {
            enqueued: get(&self.enqueued),
            claimed: get(&self.claimed),
            done: get(&self.done),
            retried: get(&self.retried),
            snoozed: get(&self.snoozed),
            cancelled: get(&self.cancelled),
            dead: get(&self.dead),
            expired: get(&self.expired),
            lost: get(&self.lost),
        }
    }
}

impl Jobs {
    /// The counters of what was enqueued, claimed and finished; see
    /// [`JobCounters`].
    pub fn counters(&self) -> JobCounters {
        self.shared.counters.snapshot()
    }
}
