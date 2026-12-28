//! Looking into the queue and acting on it: listing and counting jobs,
//! and retrying dead ones in bulk.

use std::fmt;
use std::future::Future;
use std::time::Duration;

use rda_base::time::Wall;
use rda_model::json::{DeserializeOwned, Serialize};
use rda_model::timestamp::Timestamp;
use rda_store::StoreError;
use rda_store::queue::{AttemptError, JobId, JobPriority, JobState as SavedState};

use super::{DeadJob, Enqueued, JobProgress, Jobs, envelope, queues};
use crate::context::timestamp;
use crate::error::Result;

/// The most jobs one page of [`Jobs::list`] or [`Jobs::list_dead`] holds.
pub const MAX_PAGE: usize = 1000;

/// The most saved jobs one call of [`Jobs::list`] or [`Jobs::list_dead`]
/// looks at while searching for matches of a [`JobFilter`].
const SCAN_LIMIT: usize = 10_000;

/// Where a job on the queue stands; see [`Jobs::list`] and [`JobStats`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum JobState {
    /// Waiting for a run time that has not come yet; also a failed job
    /// waiting for its retry.
    Scheduled,
    /// Due and waiting for a free worker: its run time has passed, or the
    /// worker that ran it stopped renewing its claim.
    Due,
    /// Being run by a worker.
    Running,
}

/// `scheduled`, `due` or `running`: for a list of jobs or a log line.
impl fmt::Display for JobState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Scheduled => "scheduled",
            Self::Due => "due",
            Self::Running => "running",
        })
    }
}

/// Which jobs [`Jobs::list`] and [`Jobs::list_dead`] return, and which
/// page of them.
///
/// Pages are ordered by job ID. Pass a page's [`next`](JobPage::next) to
/// [`after`](Self::after) for the following one.
///
/// # Examples
///
/// ```
/// use rda::jobs::{JobFilter, JobState};
///
/// let filter = JobFilter::new().name("remind").state(JobState::Due).limit(20);
/// # let _ = filter;
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobFilter {
    queue: Option<String>,
    name: Option<String>,
    state: Option<JobState>,
    died_since: Option<Timestamp>,
    after: Option<JobId>,
    limit: usize,
}

impl JobFilter {
    /// Every job, the first page of 50.
    pub fn new() -> Self {
        Self {
            queue: None,
            name: None,
            state: None,
            died_since: None,
            after: None,
            limit: 50,
        }
    }

    /// Only jobs of the queue `queue` ([`JobOptions::queue`](super::JobOptions::queue)),
    /// with its shard parts.
    #[must_use]
    pub fn queue(mut self, queue: impl Into<String>) -> Self {
        self.queue = Some(queue.into());
        self
    }

    /// Only jobs of the job type named `name` ([`JobHandler::NAME`](super::JobHandler::NAME)).
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Only jobs in `state`. Ignored by [`Jobs::list_dead`].
    #[must_use]
    pub fn state(mut self, state: JobState) -> Self {
        self.state = Some(state);
        self
    }

    /// Only jobs that died at or after `time` ([`DeadJob::died_at`], a store
    /// time): those a deploy made fail, for example. Only for dead jobs;
    /// ignored by [`Jobs::list`].
    #[must_use]
    pub fn died_since(mut self, time: Timestamp) -> Self {
        self.died_since = Some(time);
        self
    }

    /// Only jobs with an ID greater than `id`: the page after the one that
    /// ended with `id`.
    #[must_use]
    pub fn after(mut self, id: JobId) -> Self {
        self.after = Some(id);
        self
    }

    /// At most `limit` jobs per page, from 1 to [`MAX_PAGE`]; values
    /// outside are clamped.
    #[must_use]
    pub fn limit(mut self, limit: usize) -> Self {
        self.limit = limit.clamp(1, MAX_PAGE);
        self
    }

    fn wants(&self, name: Option<&str>) -> bool {
        self.name
            .as_deref()
            .is_none_or(|wanted| name == Some(wanted))
    }
}

impl Default for JobFilter {
    fn default() -> Self {
        Self::new()
    }
}

/// One page of jobs from [`Jobs::list`] or [`Jobs::list_dead`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobPage<T> {
    /// The matching jobs, by ID.
    pub items: Vec<T>,
    /// Where the next page starts (give it to [`JobFilter::after`]), or
    /// `None` when there are no more jobs. A page can hold fewer jobs than
    /// the limit and still have a `next`: a call looks at no more than
    /// 10 000 saved jobs while it searches for matches. The next page may
    /// also turn out empty.
    pub next: Option<JobId>,
}

/// A job on the queue, from [`Jobs::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueuedJob {
    /// The job's ID; give it to [`Jobs::cancel`].
    pub id: JobId,
    /// The job's name, or `None` when the saved job is not in a known
    /// format.
    pub name: Option<String>,
    /// The version of the payload's saved form, or 0 when
    /// [`name`](Self::name) is `None`.
    pub version: u32,
    /// The payload as JSON (see [`payload_as`](Self::payload_as)).
    pub payload: Vec<u8>,
    /// How many attempts the job has used.
    pub attempt: u32,
    /// The job's priority.
    pub priority: JobPriority,
    /// Where the job stands.
    pub state: JobState,
    /// For a waiting job its run time; for a claimed one the time the
    /// claim lapses unless the worker renews it (store time).
    pub due_at: Timestamp,
    /// The newest failed attempts, oldest first.
    pub errors: Vec<AttemptError>,
    /// The JSON of the job's last [checkpoint](super::JobCtx::checkpoint),
    /// if it saved one (see [`progress`](Self::progress) and
    /// [`checkpoint_as`](Self::checkpoint_as)).
    pub checkpoint: Option<Vec<u8>>,
}

impl QueuedJob {
    /// How far a [bulk job](super::JobCtx::bulk) has got, from its last
    /// checkpoint; `None` when it saved none yet or the checkpoint is not
    /// a [`BulkProgress`](super::BulkProgress).
    pub fn progress(&self) -> Option<JobProgress> {
        JobProgress::decode(self.checkpoint.as_deref()?)
    }

    /// The whole [`BulkProgress`](super::BulkProgress) of a bulk job, with
    /// its cursor as `C`; `None` when it saved no checkpoint yet.
    ///
    /// # Errors
    ///
    /// An error when the checkpoint is not a `BulkProgress<C>`.
    pub fn bulk_progress<C: Serialize + DeserializeOwned>(
        &self,
    ) -> Result<Option<super::BulkProgress<C>>> {
        self.checkpoint
            .as_deref()
            .map(super::BulkProgress::decode)
            .transpose()
    }

    /// The last checkpoint parsed as `T`, or `None` when the job saved
    /// none.
    ///
    /// # Errors
    ///
    /// An error when the checkpoint does not parse as `T`.
    pub fn checkpoint_as<T: DeserializeOwned>(&self) -> Result<Option<T>> {
        let Some(mut bytes) = self.checkpoint.clone() else {
            return Ok(None);
        };
        Ok(Some(rda_model::json::from_slice(&mut bytes)?))
    }

    /// The payload parsed as `T`, usually the job's
    /// [`Payload`](super::JobHandler::Payload) type.
    ///
    /// # Errors
    ///
    /// An error when the payload does not parse as `T`.
    pub fn payload_as<T: DeserializeOwned>(&self) -> Result<T> {
        let mut bytes = self.payload.clone();
        Ok(rda_model::json::from_slice(&mut bytes)?)
    }
}

/// How many jobs are in each state, from [`Jobs::stats`] and
/// [`Jobs::queue_stats`]. The [`due`](Self::due),
/// [`running`](Self::running) and [`dead`](Self::dead) of each queue are
/// the gauges [`JOBS_DUE`](crate::metrics::JOBS_DUE),
/// [`JOBS_RUNNING`](crate::metrics::JOBS_RUNNING) and
/// [`JOBS_DEAD`](crate::metrics::JOBS_DEAD), labelled with the queue's
/// name.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobStats {
    /// Jobs waiting for their run time (or retry time).
    pub scheduled: u64,
    /// Jobs due and waiting for a worker.
    pub due: u64,
    /// Jobs a worker is running.
    pub running: u64,
    /// Jobs in the dead set.
    pub dead: u64,
    /// How long the job that has been due the longest has waited, or
    /// `None` when no job is due. A lag that keeps growing means the
    /// workers do not keep up.
    pub oldest_due_lag: Option<Duration>,
}

/// Splits a saved job into its name, payload version and payload; the
/// saved bytes as they are when they are not in the known format.
pub(super) fn split(mut saved: Vec<u8>) -> (Option<String>, u32, Vec<u8>) {
    match envelope::decode(&mut saved) {
        Some((name, version, payload)) => (Some(name), version, payload.to_vec()),
        None => (None, 0, saved),
    }
}

/// Collects one page of `filter`: fetches saved jobs after the cursor in
/// batches and keeps those `keep` turns into an item.
async fn page<S, T, F, Fut>(
    filter: &JobFilter,
    mut fetch: F,
    id: impl Fn(&S) -> JobId,
    mut keep: impl FnMut(S) -> Option<T>,
) -> Result<JobPage<T>>
where
    F: FnMut(Option<JobId>, usize) -> Fut,
    Fut: Future<Output = std::result::Result<Vec<S>, StoreError>>,
{
    let batch = filter.limit.max(100);
    let mut after = filter.after;
    let mut items = Vec::new();
    let mut scanned = 0;
    loop {
        let found = fetch(after, batch).await?;
        let end = found.len() < batch;
        for saved in found {
            after = Some(id(&saved));
            scanned += 1;
            if let Some(item) = keep(saved) {
                items.push(item);
                if items.len() == filter.limit {
                    return Ok(JobPage { items, next: after });
                }
            }
        }
        if end {
            return Ok(JobPage { items, next: None });
        }
        if scanned >= SCAN_LIMIT {
            return Ok(JobPage { items, next: after });
        }
    }
}

impl Jobs {
    /// One page of the jobs on the queue (waiting or running, not dead)
    /// that match `filter`, by ID.
    ///
    /// # Errors
    ///
    /// The store's error.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::jobs::{JobFilter, JobState};
    ///
    /// # async fn demo(jobs: rda::jobs::Jobs) -> rda::Result {
    /// let mut filter = JobFilter::new().state(JobState::Due);
    /// loop {
    ///     let page = jobs.list(&filter).await?;
    ///     for job in &page.items {
    ///         println!("{} {:?}: attempt {}", job.id, job.name, job.attempt);
    ///     }
    ///     let Some(next) = page.next else { break };
    ///     filter = filter.after(next);
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn list(&self, filter: &JobFilter) -> Result<JobPage<QueuedJob>> {
        let now = self.store_now();
        let store = self.shared.store.queues();
        let names = self.store_queues(filter.queue.as_deref());
        let fetch = |after, limit| {
            queues::merged(
                &names,
                after,
                limit,
                |queue, after, limit| store.list_after(queue, after, limit),
                |job| job.id,
            )
        };
        page(
            filter,
            fetch,
            |job| job.id,
            |job| {
                let (state, due_at) = match job.state {
                    SavedState::Waiting { run_at, .. } if run_at > now => {
                        (JobState::Scheduled, run_at)
                    }
                    SavedState::Claimed { locked_until, .. } if locked_until > now => {
                        (JobState::Running, locked_until)
                    }
                    SavedState::Waiting { run_at: due, .. }
                    | SavedState::Claimed {
                        locked_until: due, ..
                    } => (JobState::Due, due),
                    // A state a newer store knows: shown as due now.
                    _ => (JobState::Due, now),
                };
                let (name, version, payload) = split(job.payload);
                let wanted = filter.wants(name.as_deref())
                    && filter.state.is_none_or(|wanted| wanted == state);
                wanted.then_some(QueuedJob {
                    id: job.id,
                    name,
                    version,
                    payload,
                    attempt: job.attempt,
                    priority: job.priority,
                    state,
                    due_at: timestamp(due_at),
                    errors: job.errors,
                    checkpoint: job.checkpoint,
                })
            },
        )
        .await
    }

    /// One page of the dead jobs that match `filter` (its
    /// [`state`](JobFilter::state) is ignored), by ID.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn list_dead(&self, filter: &JobFilter) -> Result<JobPage<DeadJob>> {
        let store = self.shared.store.queues();
        let names = self.store_queues(filter.queue.as_deref());
        let fetch = |after, limit| {
            queues::merged(
                &names,
                after,
                limit,
                |queue, after, limit| store.dead_after(queue, after, limit),
                |job| job.id,
            )
        };
        page(
            filter,
            fetch,
            |job| job.id,
            |job| {
                let job = DeadJob::from_store(job);
                let died = filter.died_since.is_none_or(|since| job.died_at >= since);
                (died && filter.wants(job.name.as_deref())).then_some(job)
            },
        )
        .await
    }

    /// How many jobs of all queues are scheduled, due, running and dead,
    /// and how long the oldest due job has waited.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn stats(&self) -> Result<JobStats> {
        self.count(None).await
    }

    /// [`stats`](Self::stats) of the queue `queue` alone
    /// ([`JobOptions::queue`](super::JobOptions::queue)), with its shard
    /// parts.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn queue_stats(&self, queue: &str) -> Result<JobStats> {
        self.count(Some(queue)).await
    }

    async fn count(&self, queue: Option<&str>) -> Result<JobStats> {
        let now = self.store_now();
        let mut total = JobStats::default();
        let mut oldest: Option<Wall> = None;
        for name in self.store_queues(queue) {
            let stats = self.shared.store.queues().stats(&name, now).await?;
            total.scheduled += stats.scheduled;
            total.due += stats.due;
            total.running += stats.running;
            total.dead += stats.dead;
            if let Some(due) = stats.oldest_due {
                oldest = Some(oldest.map_or(due, |oldest| oldest.min(due)));
            }
        }
        total.oldest_due_lag =
            oldest.map(|due| now.checked_duration_since(due).unwrap_or_default());
        Ok(total)
    }

    /// Puts every dead job that `filter` matches back on the queue, as
    /// [`retry_dead`](Self::retry_dead) does for one, and returns how many
    /// were put back; `JobFilter::new()` matches all of them. A job whose
    /// [unique](super::Schedule::unique) key another job holds now stays
    /// dead. The filter's [`limit`](JobFilter::limit) is a page size and does
    /// not matter here.
    ///
    /// After fixing what made a deploy fail its jobs, retry those that
    /// [died since](JobFilter::died_since) the deploy and leave older
    /// failures in the dead set.
    ///
    /// # Errors
    ///
    /// The store's error; the jobs put back before it stay on the queue.
    pub async fn retry_all_dead(&self, filter: &JobFilter) -> Result<u64> {
        let mut filter = filter.clone().limit(MAX_PAGE);
        let mut ids = Vec::new();
        loop {
            let page = self.list_dead(&filter).await?;
            ids.extend(page.items.iter().map(|job| job.id));
            let Some(next) = page.next else { break };
            filter = filter.after(next);
        }
        let mut retried = 0;
        for id in ids {
            if matches!(self.retry_dead(id).await?, Some(Enqueued::Created(_))) {
                retried += 1;
            }
        }
        Ok(retried)
    }
}
