//! [`QueueStore`]: named work queues with timed jobs, claims that expire, and
//! at-least-once delivery.

use std::fmt;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Wall;

use crate::StoreError;

/// The ID of a job, unique within one store and never reused.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JobId(pub u64);

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A job to put on a queue with [`QueueStore::enqueue`].
///
/// # Examples
///
/// ```
/// use rda_base::time::Wall;
/// use rda_store::queue::NewJob;
///
/// let job = NewJob::new(b"remind 1234".to_vec())
///     .run_at(Wall::from_unix_millis(1_800_000_000_000))
///     .unique("remind:1234");
/// assert_eq!(job.unique_key.as_deref(), Some("remind:1234"));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewJob {
    /// The job's data, opaque to the store.
    pub payload: Vec<u8>,
    /// The earliest time the job may be claimed (store time), or `None` to
    /// make it claimable at once.
    pub run_at: Option<Wall>,
    /// A deduplication key: while a job with this key is on the queue, another
    /// enqueue with the same key returns the existing job instead of adding a
    /// second one. The key is freed when the job completes or is removed.
    pub unique_key: Option<Box<str>>,
}

impl NewJob {
    /// A job with `payload` that may run at once and is not deduplicated.
    pub fn new(payload: Vec<u8>) -> Self {
        Self {
            payload,
            run_at: None,
            unique_key: None,
        }
    }

    /// Delays the job until `at`.
    #[must_use]
    pub fn run_at(mut self, at: Wall) -> Self {
        self.run_at = Some(at);
        self
    }

    /// Deduplicates the job by `key` within its queue.
    #[must_use]
    pub fn unique(mut self, key: impl Into<Box<str>>) -> Self {
        self.unique_key = Some(key.into());
        self
    }
}

/// The result of [`QueueStore::enqueue`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Enqueued {
    /// A new job was added.
    Created(JobId),
    /// A job with the same unique key was already on the queue; nothing was
    /// added.
    Existing(JobId),
}

impl Enqueued {
    /// The ID of the new or existing job.
    pub fn id(self) -> JobId {
        match self {
            Self::Created(id) | Self::Existing(id) => id,
        }
    }
}

/// A job a worker has claimed with [`QueueStore::claim`].
///
/// The claim is valid while no other worker claims the job again, which
/// becomes possible once [`locked_until`](Self::locked_until) has passed
/// without a [`heartbeat`](QueueStore::heartbeat).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimedJob {
    /// The job's ID.
    pub id: JobId,
    /// The queue the job is on.
    pub queue: Box<str>,
    /// The job's data.
    pub payload: Vec<u8>,
    /// The data saved by the last [`checkpoint`](QueueStore::checkpoint), so a
    /// retried job can continue where an earlier attempt stopped.
    pub checkpoint: Option<Vec<u8>>,
    /// How many times the job has been claimed, this claim included (minus
    /// refunded attempts). Starts at 1.
    pub attempt: u32,
    /// The token of this claim; a later claim of the same job gets another.
    pub claim: u64,
    /// When the claim lapses unless renewed (store time).
    pub locked_until: Wall,
}

/// Where a job is in its life, as reported by [`QueueStore::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobState {
    /// Waiting to run at the given time (which may have passed already).
    Waiting {
        /// When the job becomes claimable.
        run_at: Wall,
    },
    /// Claimed by a worker.
    Claimed {
        /// The worker that claimed the job.
        worker: Box<str>,
        /// When the claim lapses unless renewed.
        locked_until: Wall,
    },
}

/// A job on a queue, as reported by [`QueueStore::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobInfo {
    /// The job's ID.
    pub id: JobId,
    /// How many claims the job has had (minus refunded attempts).
    pub attempt: u32,
    /// The job's unique key, if it has one.
    pub unique_key: Option<Box<str>>,
    /// Whether the job is waiting or claimed.
    pub state: JobState,
}

/// How [`QueueStore::release`] puts a claimed job back.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct Retry {
    /// When the job becomes claimable again (store time).
    pub at: Wall,
    /// Whether to take back the attempt the claim counted, for example when
    /// the job is released at shutdown rather than because it failed.
    pub refund_attempt: bool,
}

impl Retry {
    /// Makes the job claimable again at `at`, counting the attempt.
    pub fn at(at: Wall) -> Self {
        Self {
            at,
            refund_attempt: false,
        }
    }

    /// Takes back the attempt the claim counted.
    #[must_use]
    pub fn refund(mut self) -> Self {
        self.refund_attempt = true;
        self
    }
}

/// Named work queues: timed jobs, claims with a visibility timeout, and
/// at-least-once delivery. The capability behind durable jobs, cluster cron
/// and the durable outbox.
///
/// A worker [`claim`](Self::claim)s due jobs for a visibility timeout,
/// [`heartbeat`](Self::heartbeat)s while it works, saves progress with
/// [`checkpoint`](Self::checkpoint), and finally
/// [`complete`](Self::complete)s or [`release`](Self::release)s each job.
///
/// # Recovery and delivery
///
/// A worker that dies stops heartbeating; once its claim lapses, the job is
/// due again and the next `claim` hands it to another worker with a higher
/// attempt count. Recovery therefore needs no separate sweep, and every job
/// runs *at least* once, possibly more than once: make job effects
/// idempotent. A worker whose claim was taken over learns it from the
/// [`Conflict`](crate::StoreErrorKind::Conflict) its next heartbeat, checkpoint,
/// completion or release returns.
///
/// # Contract
///
/// Every backend passes [`conformance::queue`](crate::conformance::queue).
pub trait QueueStore: MaybeSend + MaybeSync + 'static {
    /// Adds `job` to `queue`, or returns the existing job with the same
    /// [`unique_key`](NewJob::unique_key).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn enqueue<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, Result<Enqueued, StoreError>>;

    /// Claims up to `max` due jobs of `queue` for `worker` for `visibility`.
    ///
    /// A job is due when it is waiting and its run time has passed, or when it
    /// is claimed and the claim has lapsed. Jobs are handed out in the order
    /// they became due, ties broken by ID. Returns an empty list when nothing
    /// is due.
    ///
    /// A job whose stored record cannot be read (a damaged file, or data
    /// written by an incompatible version) is skipped and quarantined: it
    /// stays in the store but is never due again, so it cannot block the
    /// queue, and its unique key can be used by a new job. It no longer
    /// appears in [`list`](Self::list); [`remove`](Self::remove) deletes it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn claim<'a>(
        &'a self,
        queue: &'a str,
        worker: &'a str,
        max: usize,
        visibility: Duration,
    ) -> BoxFuture<'a, Result<Vec<ClaimedJob>, StoreError>>;

    /// Extends the claim on `job` to `visibility` from now and returns the
    /// new lapse time. This works even after the claim lapsed, as long as no
    /// other worker has claimed the job since.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Conflict`](crate::StoreErrorKind::Conflict) when
    /// the job was claimed by someone else, released, completed or removed.
    fn heartbeat<'a>(
        &'a self,
        job: &'a ClaimedJob,
        visibility: Duration,
    ) -> BoxFuture<'a, Result<Wall, StoreError>>;

    /// Saves `data` as the job's checkpoint; later claims see it in
    /// [`ClaimedJob::checkpoint`].
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Conflict`](crate::StoreErrorKind::Conflict) when
    /// the claim was lost (see [`heartbeat`](Self::heartbeat)).
    fn checkpoint<'a>(
        &'a self,
        job: &'a ClaimedJob,
        data: Vec<u8>,
    ) -> BoxFuture<'a, Result<(), StoreError>>;

    /// Removes the finished job from its queue and frees its unique key.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Conflict`](crate::StoreErrorKind::Conflict) when
    /// the claim was lost (see [`heartbeat`](Self::heartbeat)).
    fn complete<'a>(&'a self, job: &'a ClaimedJob) -> BoxFuture<'a, Result<(), StoreError>>;

    /// Puts the claimed job back on its queue, claimable again at
    /// [`retry.at`](Retry::at), keeping its checkpoint.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Conflict`](crate::StoreErrorKind::Conflict) when
    /// the claim was lost (see [`heartbeat`](Self::heartbeat)).
    fn release<'a>(
        &'a self,
        job: &'a ClaimedJob,
        retry: Retry,
    ) -> BoxFuture<'a, Result<(), StoreError>>;

    /// Removes job `id` from `queue` whatever its state (cancellation) and
    /// returns whether it was there. A worker holding a claim on it gets a
    /// [`Conflict`](crate::StoreErrorKind::Conflict) on its next call.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn remove<'a>(&'a self, queue: &'a str, id: JobId) -> BoxFuture<'a, Result<bool, StoreError>>;

    /// Up to `limit` jobs of `queue`, in ID order, for management views.
    /// Jobs whose stored record cannot be read are left out (see
    /// [`claim`](Self::claim)), so the list may be shorter than `limit`
    /// even when more jobs exist.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn list<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<JobInfo>, StoreError>>;

    /// When the next job of `queue` becomes due (a run time or a claim lapse,
    /// possibly in the past), or `None` when the queue is empty. A worker
    /// sleeps until then instead of polling.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn next_due<'a>(&'a self, queue: &'a str) -> BoxFuture<'a, Result<Option<Wall>, StoreError>>;
}
