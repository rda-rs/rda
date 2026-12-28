//! [`QueueStore`]: named work queues with timed jobs, claims that expire, and
//! at-least-once delivery.

use std::fmt;
use std::future::ready;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Wall;
use rda_base::trace::TraceContext;

use crate::StoreError;
pub use crate::signal::{QueueListener, QueueSignals};

/// The ID of a job, unique within one store and never reused.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JobId(pub u64);

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// How urgent a job is: [`QueueStore::claim`] hands out due jobs of a
/// higher priority first.
///
/// Waiting raises a job's priority one level for every
/// [`AGING`](Self::AGING) it is overdue, so a busy queue of urgent jobs
/// delays the others but never starves them.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum JobPriority {
    /// Before all others: work a user is waiting for.
    High,
    /// The default.
    #[default]
    Normal,
    /// After normal jobs: maintenance that may wait.
    Low,
    /// Last: large batches of background work.
    Bulk,
}

impl JobPriority {
    /// Every priority, the highest first.
    pub const ALL: &'static [Self] = &[Self::High, Self::Normal, Self::Low, Self::Bulk];

    /// How long a job must be overdue to move up one priority level:
    /// 10 minutes.
    pub const AGING: Duration = Duration::from_secs(600);

    /// The priority's level, from 0 for [`High`](Self::High) to 3 for
    /// [`Bulk`](Self::Bulk). A lower level is claimed first.
    pub const fn level(self) -> u8 {
        match self {
            Self::High => 0,
            Self::Normal => 1,
            Self::Low => 2,
            Self::Bulk => 3,
        }
    }

    /// The priority with `level`, or `None` when it is above 3.
    pub const fn from_level(level: u8) -> Option<Self> {
        match level {
            0 => Some(Self::High),
            1 => Some(Self::Normal),
            2 => Some(Self::Low),
            3 => Some(Self::Bulk),
            _ => None,
        }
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
#[non_exhaustive]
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
    /// How urgent the job is; see [`QueueStore::claim`].
    pub priority: JobPriority,
    /// The trace context of the work that enqueued the job, saved with it
    /// and handed back with every claim ([`ClaimedJob::trace`]), so the
    /// runs of the job can be linked to the trace that asked for them,
    /// whichever process claims it and however much later. `None` (the
    /// default) saves none.
    ///
    /// The store keeps it as a W3C `traceparent` and hands it back as it
    /// was saved; it does not look at it otherwise. Jobs saved before a
    /// backend kept trace contexts, and jobs enqueued through a path that
    /// cannot carry one, come back with `None`.
    pub trace: Option<TraceContext>,
}

impl NewJob {
    /// A job with `payload` that may run at once and is not deduplicated.
    pub fn new(payload: Vec<u8>) -> Self {
        Self {
            payload,
            run_at: None,
            unique_key: None,
            priority: JobPriority::Normal,
            trace: None,
        }
    }

    /// Saves `trace`, the trace context of the enqueuing work, with the
    /// job; see [`trace`](Self::trace).
    #[must_use]
    pub fn trace(mut self, trace: Option<TraceContext>) -> Self {
        self.trace = trace;
        self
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

    /// Sets the job's [`priority`](Self::priority).
    #[must_use]
    pub fn priority(mut self, priority: JobPriority) -> Self {
        self.priority = priority;
        self
    }
}

/// The result of [`QueueStore::enqueue`] and [`QueueStore::replace`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Enqueued {
    /// A new job was added.
    Created(JobId),
    /// A job with the same unique key was already on the queue; nothing was
    /// added.
    Existing(JobId),
    /// A job with the same unique key was on the queue, and the new job took
    /// its place. Only [`QueueStore::replace`] gives this.
    #[non_exhaustive]
    Replaced {
        /// The new job.
        id: JobId,
        /// The job that is no longer on the queue.
        old: JobId,
    },
}

impl Enqueued {
    /// [`Replaced`](Self::Replaced): the job `id` took the place of `old`.
    /// For backends.
    pub fn replaced(id: JobId, old: JobId) -> Self {
        Self::Replaced { id, old }
    }

    /// The ID of the new or existing job.
    pub fn id(self) -> JobId {
        match self {
            Self::Created(id) | Self::Existing(id) | Self::Replaced { id, .. } => id,
        }
    }

    /// Whether a job was added, in place of another one or not.
    pub fn is_new(self) -> bool {
        !matches!(self, Self::Existing(_))
    }
}

/// A job a worker has claimed with [`QueueStore::claim`].
///
/// The claim is valid while no other worker claims the job again, which
/// becomes possible once [`locked_until`](Self::locked_until) has passed
/// without a [`heartbeat`](QueueStore::heartbeat).
///
/// Backends build one with [`ClaimedJob::new`] and the setters for the
/// fields that have a default.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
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
    /// The job's priority.
    pub priority: JobPriority,
    /// The token of this claim; a later claim of the same job gets another.
    pub claim: u64,
    /// When the claim lapses unless renewed (store time).
    pub locked_until: Wall,
    /// When the job became due (store time): its run time, or for a job
    /// whose earlier claim lapsed, the time the claim lapsed. The claim
    /// time minus this is how late the job was picked up.
    pub due_at: Wall,
    /// The newest error recorded for the job ([`QueueStore::fail`]), or
    /// `None` when it has none or the backend keeps no errors. It stays
    /// the newest until a later `fail` records another, whatever
    /// releases and claims come between, so a runner can carry a note
    /// from one claim of a job to the next in it.
    pub last_error: Option<AttemptError>,
    /// The trace context saved with the job when it was enqueued
    /// ([`NewJob::trace`]), or `None` when it was saved without one (or
    /// before the backend kept them). A runner links the run's trace to
    /// it.
    pub trace: Option<TraceContext>,
}

impl ClaimedJob {
    /// Claim `claim` of job `id` on `queue`, with `payload`, valid until
    /// `locked_until` for a job that became due at `due_at` (store
    /// times). It is the first attempt, has [`Normal`](JobPriority::Normal)
    /// priority, no checkpoint, no last error and no trace context until
    /// the setters say otherwise.
    pub fn new(
        id: JobId,
        queue: impl Into<Box<str>>,
        payload: Vec<u8>,
        claim: u64,
        locked_until: Wall,
        due_at: Wall,
    ) -> Self {
        Self {
            id,
            queue: queue.into(),
            payload,
            checkpoint: None,
            attempt: 1,
            priority: JobPriority::Normal,
            claim,
            locked_until,
            due_at,
            last_error: None,
            trace: None,
        }
    }

    /// Sets the job's saved [`trace`](Self::trace) context, `None` for
    /// none.
    #[must_use]
    pub fn trace(mut self, trace: Option<TraceContext>) -> Self {
        self.trace = trace;
        self
    }

    /// Sets the [`attempt`](Self::attempt) this claim is.
    #[must_use]
    pub fn attempt(mut self, attempt: u32) -> Self {
        self.attempt = attempt;
        self
    }

    /// Sets the job's [`priority`](Self::priority).
    #[must_use]
    pub fn priority(mut self, priority: JobPriority) -> Self {
        self.priority = priority;
        self
    }

    /// Sets the saved [`checkpoint`](Self::checkpoint), `None` for none.
    #[must_use]
    pub fn checkpoint(mut self, checkpoint: Option<Vec<u8>>) -> Self {
        self.checkpoint = checkpoint;
        self
    }

    /// Sets the job's [`last_error`](Self::last_error), `None` for none.
    #[must_use]
    pub fn last_error(mut self, error: Option<AttemptError>) -> Self {
        self.last_error = error;
        self
    }
}

/// Where a job is in its life, as reported by [`QueueStore::list`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum JobState {
    /// Waiting to run at the given time (which may have passed already).
    #[non_exhaustive]
    Waiting {
        /// When the job becomes claimable.
        run_at: Wall,
    },
    /// Claimed by a worker.
    #[non_exhaustive]
    Claimed {
        /// The worker that claimed the job.
        worker: Box<str>,
        /// When the claim lapses unless renewed.
        locked_until: Wall,
    },
}

impl JobState {
    /// [`Waiting`](Self::Waiting) to run at `run_at`. For backends.
    pub fn waiting(run_at: Wall) -> Self {
        Self::Waiting { run_at }
    }

    /// [`Claimed`](Self::Claimed) by `worker` until `locked_until`, unless the
    /// claim is renewed. For backends.
    pub fn claimed(worker: impl Into<Box<str>>, locked_until: Wall) -> Self {
        Self::Claimed {
            worker: worker.into(),
            locked_until,
        }
    }
}

/// A job on a queue, as reported by [`QueueStore::list`].
///
/// Backends build one with [`JobInfo::new`] and the setters for the
/// fields that have a default.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobInfo {
    /// The job's ID.
    pub id: JobId,
    /// How many claims the job has had (minus refunded attempts).
    pub attempt: u32,
    /// The job's unique key, if it has one.
    pub unique_key: Option<Box<str>>,
    /// The job's priority.
    pub priority: JobPriority,
    /// Whether the job is waiting or claimed.
    pub state: JobState,
    /// The job's data.
    pub payload: Vec<u8>,
    /// The newest failed attempts, oldest first (see [`AttemptError`]).
    pub errors: Vec<AttemptError>,
    /// The last [`checkpoint`](QueueStore::checkpoint) the job saved, if
    /// any: how far a long job has got.
    pub checkpoint: Option<Vec<u8>>,
}

impl JobInfo {
    /// Job `id` in `state` with `payload`. It has had no attempt, has
    /// no unique key, [`Normal`](JobPriority::Normal) priority, no errors
    /// and no checkpoint until the setters say otherwise.
    pub fn new(id: JobId, state: JobState, payload: Vec<u8>) -> Self {
        Self {
            id,
            attempt: 0,
            unique_key: None,
            priority: JobPriority::Normal,
            state,
            payload,
            errors: Vec::new(),
            checkpoint: None,
        }
    }

    /// Sets how many [`attempt`](Self::attempt)s the job has had.
    #[must_use]
    pub fn attempt(mut self, attempt: u32) -> Self {
        self.attempt = attempt;
        self
    }

    /// Sets the job's [`unique_key`](Self::unique_key), `None` for none.
    #[must_use]
    pub fn unique_key(mut self, unique_key: Option<Box<str>>) -> Self {
        self.unique_key = unique_key;
        self
    }

    /// Sets the job's [`priority`](Self::priority).
    #[must_use]
    pub fn priority(mut self, priority: JobPriority) -> Self {
        self.priority = priority;
        self
    }

    /// Sets the recorded [`errors`](Self::errors), oldest first.
    #[must_use]
    pub fn errors(mut self, errors: Vec<AttemptError>) -> Self {
        self.errors = errors;
        self
    }

    /// Sets the saved [`checkpoint`](Self::checkpoint), `None` for none.
    #[must_use]
    pub fn checkpoint(mut self, checkpoint: Option<Vec<u8>>) -> Self {
        self.checkpoint = checkpoint;
        self
    }
}

/// How many jobs of a queue are in each state, as reported by
/// [`QueueStore::stats`] at a given time.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct QueueStats {
    /// Jobs waiting for a run time that has not come yet.
    pub scheduled: u64,
    /// Jobs that may be claimed now: waiting with a run time that has
    /// passed, or claimed with a claim that has lapsed.
    pub due: u64,
    /// Jobs claimed by a worker whose claim has not lapsed.
    pub running: u64,
    /// Jobs in the dead set; always 0 for a backend without one.
    pub dead: u64,
    /// When the job that has been due the longest became due, or `None`
    /// when no job is due. The time since then is how far the workers lag
    /// behind.
    pub oldest_due: Option<Wall>,
}

impl QueueStats {
    /// Counts a job in `state` at `now`.
    pub fn add(&mut self, state: &JobState, now: Wall) {
        let due = match state {
            JobState::Waiting { run_at } if *run_at > now => {
                self.scheduled += 1;
                return;
            }
            JobState::Claimed { locked_until, .. } if *locked_until > now => {
                self.running += 1;
                return;
            }
            JobState::Waiting { run_at: due }
            | JobState::Claimed {
                locked_until: due, ..
            } => *due,
        };
        self.due += 1;
        self.oldest_due = Some(self.oldest_due.map_or(due, |oldest| oldest.min(due)));
    }
}

/// How [`QueueStore::release`] puts a claimed job back. Made with
/// [`Retry::at`].
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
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
    pub fn refund(self) -> Self {
        self.refund_if(true)
    }

    /// Takes back the attempt like [`refund`](Self::refund) if `condition`
    /// is true and counts it if it is false, such as
    /// `.refund_if(shutting_down)`.
    #[must_use]
    pub fn refund_if(mut self, condition: bool) -> Self {
        self.refund_attempt = condition;
        self
    }
}

/// How many [`AttemptError`]s a job keeps: the newest ten. Older ones are
/// dropped as new ones are recorded.
pub const MAX_ERRORS: usize = 10;

/// The longest [`AttemptError::message`] a backend keeps, in bytes. Longer
/// messages are cut at a character boundary.
pub const MAX_ERROR_LEN: usize = 1024;

/// One failed attempt of a job, recorded by [`QueueStore::fail`] and
/// [`QueueStore::bury`] for management views. A job keeps the newest
/// [`MAX_ERRORS`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AttemptError {
    /// The attempt that failed, as counted in [`ClaimedJob::attempt`].
    pub attempt: u32,
    /// When the failure was recorded (store time).
    pub at: Wall,
    /// What went wrong, at most [`MAX_ERROR_LEN`] bytes.
    pub message: Box<str>,
}

impl AttemptError {
    /// The failure of `attempt` recorded at `at` (store time), with
    /// `message`. Backends cut the message to [`MAX_ERROR_LEN`] bytes
    /// before they store it.
    pub fn new(attempt: u32, at: Wall, message: impl Into<Box<str>>) -> Self {
        Self {
            attempt,
            at,
            message: message.into(),
        }
    }
}

/// A job in the dead set of a queue (the dead-letter queue), as reported by
/// [`QueueStore::dead`].
///
/// A job lands there through [`QueueStore::bury`] when it cannot succeed:
/// its attempts are used up, it gave up, or its payload cannot be read. It
/// keeps everything needed to look into it and to run it again with
/// [`QueueStore::retry_dead`].
///
/// Backends build one with [`DeadJob::new`] and the setters for the
/// fields that have a default.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeadJob {
    /// The job's ID, the same it had on the queue.
    pub id: JobId,
    /// The job's data.
    pub payload: Vec<u8>,
    /// The last checkpoint the job saved, if any. A retried job continues
    /// from it.
    pub checkpoint: Option<Vec<u8>>,
    /// How many attempts the job had used.
    pub attempt: u32,
    /// The unique key the job had; it was freed when the job died.
    pub unique_key: Option<Box<str>>,
    /// The job's priority, which it keeps when it is retried.
    pub priority: JobPriority,
    /// Why the job died, as given to [`QueueStore::bury`].
    pub reason: Box<str>,
    /// The newest failed attempts, oldest first.
    pub errors: Vec<AttemptError>,
    /// When the job died (store time).
    pub died_at: Wall,
}

impl DeadJob {
    /// Job `id` with `payload`, dead since `died_at` (store time) for
    /// `reason`. It used no attempt, has no checkpoint, no unique key,
    /// [`Normal`](JobPriority::Normal) priority and no errors until the
    /// setters say otherwise.
    pub fn new(id: JobId, payload: Vec<u8>, reason: impl Into<Box<str>>, died_at: Wall) -> Self {
        Self {
            id,
            payload,
            checkpoint: None,
            attempt: 0,
            unique_key: None,
            priority: JobPriority::Normal,
            reason: reason.into(),
            errors: Vec::new(),
            died_at,
        }
    }

    /// Sets the saved [`checkpoint`](Self::checkpoint), `None` for none.
    #[must_use]
    pub fn checkpoint(mut self, checkpoint: Option<Vec<u8>>) -> Self {
        self.checkpoint = checkpoint;
        self
    }

    /// Sets how many [`attempt`](Self::attempt)s the job used.
    #[must_use]
    pub fn attempt(mut self, attempt: u32) -> Self {
        self.attempt = attempt;
        self
    }

    /// Sets the [`unique_key`](Self::unique_key) the job had, `None` for
    /// none.
    #[must_use]
    pub fn unique_key(mut self, unique_key: Option<Box<str>>) -> Self {
        self.unique_key = unique_key;
        self
    }

    /// Sets the job's [`priority`](Self::priority).
    #[must_use]
    pub fn priority(mut self, priority: JobPriority) -> Self {
        self.priority = priority;
        self
    }

    /// Sets the recorded [`errors`](Self::errors), oldest first.
    #[must_use]
    pub fn errors(mut self, errors: Vec<AttemptError>) -> Self {
        self.errors = errors;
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
/// # Dead jobs
///
/// A job that cannot succeed is moved to the queue's dead set with
/// [`bury`](Self::bury) instead of being dropped, keeping its payload,
/// checkpoint and newest errors. [`dead`](Self::dead) lists the set,
/// [`retry_dead`](Self::retry_dead) puts a job back on the queue
/// ([`forget_dead_checkpoint`](Self::forget_dead_checkpoint) makes it start
/// over), [`delete_dead`](Self::delete_dead) and [`purge_dead`](Self::purge_dead)
/// remove dead jobs. These methods have default implementations for
/// backends without a dead set: `fail` is `release`, `bury` is `complete`
/// (the job is dropped), and the dead set is always empty. All
/// backends that come with RDA keep a dead set.
///
/// # Contract
///
/// Every backend passes [`conformance::queue`](crate::conformance::queue),
/// [`conformance::claims`](crate::conformance::claims),
/// [`conformance::priorities`](crate::conformance::priorities) and
/// [`conformance::extreme_times`](crate::conformance::extreme_times):
/// [`claim`](Self::claim) hands out due jobs by priority with aging, and
/// times are kept exactly over the whole range of [`Wall`], with claim
/// lapses saturating at its end. A backend that overrides
/// [`find_unique`](Self::find_unique) or [`replace`](Self::replace) also
/// passes [`conformance::unique_keys`](crate::conformance::unique_keys),
/// and one with a dead set
/// [`conformance::dead_jobs`](crate::conformance::dead_jobs);
/// [`conformance::all`](crate::conformance::all) includes it, so a backend
/// that keeps the default (no dead set) runs the other suites one by one.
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
    /// is claimed and the claim has lapsed. Returns an empty list when nothing
    /// is due.
    ///
    /// Due jobs are handed out by [priority](JobPriority) with aging: in the
    /// order of the time they became due plus [`JobPriority::AGING`] for each
    /// [level](JobPriority::level), ties broken by ID. Among jobs that became
    /// due at the same time the higher priority goes first; a job of a lower
    /// priority goes before a higher one once it has been due for longer by
    /// the aging of the levels between them (a [`Low`](JobPriority::Low) job
    /// overdue for 25 minutes goes before a [`High`](JobPriority::High) job
    /// overdue for 4). Jobs of one priority come in the order they became
    /// due.
    ///
    /// A job whose stored record cannot be read (a damaged file, or data
    /// written by an incompatible version) is skipped and quarantined: it
    /// stays in the store but is never due again, so it cannot block the
    /// queue, and its unique key can be used by a new job. It no longer
    /// appears in [`list`](Self::list); [`remove`](Self::remove) deletes it.
    /// `Memory`, `LocalStore` and the Redis store log a warning with the
    /// queue and the job's ID when they quarantine a job. Backends check
    /// this with
    /// [`conformance::corrupt_records`](crate::conformance::corrupt_records).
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
    /// even when more jobs exist; page with [`list_after`](Self::list_after)
    /// instead.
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

    /// A listener that wakes a worker when jobs were added to `queue`, so it
    /// claims them at once instead of at its next poll; `None` when the
    /// backend sends no such signals (the default), and the worker relies
    /// on [`next_due`](Self::next_due) and polling alone.
    ///
    /// A backend that returns a listener signals it at least when
    /// [`enqueue`](Self::enqueue) adds a job and when
    /// [`retry_dead`](Self::retry_dead) puts one back, also when another
    /// process sharing the store does so. Signals are hints: a listener
    /// may wake when nothing changed, and a backend may lose signals (a
    /// broken connection), so workers still bound their sleep by a poll
    /// interval. A backend that may have lost signals wakes every
    /// listener once it can signal again
    /// ([`QueueSignals::notify_all`]). Backends build their signals on
    /// [`QueueSignals`].
    ///
    /// Call it once per worker and keep the listener: signals sent before
    /// it was made are not seen.
    fn listen(&self, queue: &str) -> Option<QueueListener> {
        let _ = queue;
        None
    }

    /// [`release`](Self::release)s the claimed job after a failed attempt
    /// and records `error` in its newest errors (see [`AttemptError`]),
    /// which [`bury`](Self::bury) keeps when the job dies later.
    ///
    /// The default implementation calls `release` and keeps no errors.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Conflict`](crate::StoreErrorKind::Conflict) when
    /// the claim was lost (see [`heartbeat`](Self::heartbeat)).
    fn fail<'a>(
        &'a self,
        job: &'a ClaimedJob,
        retry: Retry,
        error: &'a str,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        let _ = error;
        self.release(job, retry)
    }

    /// Moves the claimed job from its queue to the queue's dead set, with
    /// `reason` and, if given, `error` recorded as its last failed attempt.
    /// Its unique key is freed, as by [`complete`](Self::complete).
    ///
    /// The default implementation calls `complete`: the job is dropped.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Conflict`](crate::StoreErrorKind::Conflict) when
    /// the claim was lost (see [`heartbeat`](Self::heartbeat)).
    fn bury<'a>(
        &'a self,
        job: &'a ClaimedJob,
        reason: &'a str,
        error: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        let _ = (reason, error);
        self.complete(job)
    }

    /// Up to `limit` jobs of the dead set of `queue`, in ID order.
    /// Records that cannot be read are left out; page with
    /// [`dead_after`](Self::dead_after).
    ///
    /// The default implementation returns an empty list.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn dead<'a>(
        &'a self,
        queue: &'a str,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DeadJob>, StoreError>> {
        let _ = (queue, limit);
        Box::pin(ready(Ok(Vec::new())))
    }

    /// Puts dead job `id` back on `queue`, waiting until `at` with no
    /// attempts used, its checkpoint, errors and
    /// [trace context](NewJob::trace) kept.
    ///
    /// Returns `None` when the dead set has no job `id`, and otherwise
    /// [`Enqueued::Created`] with the job's own ID. When the job had a
    /// unique key that another job on the queue holds now, the dead job
    /// stays where it is and [`Enqueued::Existing`] gives that other job.
    ///
    /// The default implementation returns `None`.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails or the dead record cannot be
    /// read ([`Corrupt`](crate::StoreErrorKind::Corrupt); delete it with
    /// [`delete_dead`](Self::delete_dead)).
    fn retry_dead<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
        at: Wall,
    ) -> BoxFuture<'a, Result<Option<Enqueued>, StoreError>> {
        let _ = (queue, id, at);
        Box::pin(ready(Ok(None)))
    }

    /// Removes the checkpoint of dead job `id` of `queue`, so that the job
    /// starts from its beginning when [`retry_dead`](Self::retry_dead) puts
    /// it back. Returns whether the dead set has the job; a job without a
    /// checkpoint stays as it is.
    ///
    /// This is for a job whose checkpoint its newer code cannot read.
    ///
    /// The default implementation changes nothing: it returns `false` when
    /// the dead set has no job `id`, and an error when it has one.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails, when it does not support this
    /// ([`Unsupported`](crate::StoreErrorKind::Unsupported)), or when the dead
    /// record cannot be read ([`Corrupt`](crate::StoreErrorKind::Corrupt)).
    fn forget_dead_checkpoint<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        let after = id.0.checked_sub(1).map(JobId);
        let page = self.dead_after(queue, after, 1);
        Box::pin(async move {
            if page.await?.iter().any(|job| job.id == id) {
                return Err(StoreError::unsupported(
                    "this store cannot remove the checkpoint of a dead job: implement \
                     `QueueStore::forget_dead_checkpoint` for it",
                ));
            }
            Ok(false)
        })
    }

    /// Deletes dead job `id` of `queue` and returns whether it was there.
    ///
    /// The default implementation returns `false`.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn delete_dead<'a>(
        &'a self,
        queue: &'a str,
        id: JobId,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        let _ = (queue, id);
        Box::pin(ready(Ok(false)))
    }

    /// Deletes every dead job of `queue` that died before `before`, and
    /// dead records that cannot be read, and returns how many there were.
    /// Call it periodically to bound the dead set (the jobs worker of RDA
    /// does).
    ///
    /// The default implementation returns 0.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn purge_dead<'a>(
        &'a self,
        queue: &'a str,
        before: Wall,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        let _ = (queue, before);
        Box::pin(ready(Ok(0)))
    }

    /// Up to `limit` jobs of `queue` with an ID greater than `after` (all
    /// jobs for `None`), in ID order: one page of a listing. Pass the ID
    /// of the last job of a page as `after` to get the next one. Records
    /// that cannot be read are skipped without taking a place, so a page
    /// shorter than `limit` means there are no more jobs.
    ///
    /// The default implementation filters a full [`list`](Self::list);
    /// backends with an index by ID override it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn list_after<'a>(
        &'a self,
        queue: &'a str,
        after: Option<JobId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<JobInfo>, StoreError>> {
        Box::pin(async move {
            let mut jobs = self.list(queue, usize::MAX).await?;
            jobs.retain(|job| after.is_none_or(|after| job.id > after));
            jobs.truncate(limit);
            Ok(jobs)
        })
    }

    /// Up to `limit` jobs of the dead set of `queue` with an ID greater
    /// than `after` (all for `None`), in ID order; pages like
    /// [`list_after`](Self::list_after).
    ///
    /// The default implementation filters a full [`dead`](Self::dead).
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn dead_after<'a>(
        &'a self,
        queue: &'a str,
        after: Option<JobId>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<DeadJob>, StoreError>> {
        Box::pin(async move {
            let mut jobs = self.dead(queue, usize::MAX).await?;
            jobs.retain(|job| after.is_none_or(|after| job.id > after));
            jobs.truncate(limit);
            Ok(jobs)
        })
    }

    /// The job of `queue` that holds the [unique key](NewJob::unique_key)
    /// `key` now, waiting or claimed, or `None`. A dead job holds no key.
    ///
    /// The default implementation pages through
    /// [`list_after`](Self::list_after); backends with an index by key
    /// override it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn find_unique<'a>(
        &'a self,
        queue: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<JobId>, StoreError>> {
        const PAGE: usize = 256;
        Box::pin(async move {
            let mut after = None;
            loop {
                let jobs = self.list_after(queue, after, PAGE).await?;
                if let Some(job) = jobs
                    .iter()
                    .find(|job| job.unique_key.as_deref() == Some(key))
                {
                    return Ok(Some(job.id));
                }
                if jobs.len() < PAGE {
                    return Ok(None);
                }
                after = jobs.last().map(|job| job.id);
            }
        })
    }

    /// Adds `job` to `queue` in place of the job that holds its
    /// [`unique_key`](NewJob::unique_key), and returns
    /// [`Enqueued::Replaced`] with the IDs of both. The other job is
    /// [removed](Self::remove) whatever its state, so a worker that holds a
    /// claim on it gets a
    /// [`Conflict`](crate::StoreErrorKind::Conflict) on its next call. The
    /// new job gets an ID of its own and takes nothing over: no attempts,
    /// checkpoint or errors. When no job holds the key, or `job` has none,
    /// this is [`enqueue`](Self::enqueue) and returns
    /// [`Enqueued::Created`]; it never returns [`Enqueued::Existing`].
    ///
    /// The default implementation removes the other job and enqueues `job`
    /// in two steps: when the process stops between them, neither job is on
    /// the queue. The backends that come with RDA do both at once.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn replace<'a>(
        &'a self,
        queue: &'a str,
        job: NewJob,
    ) -> BoxFuture<'a, Result<Enqueued, StoreError>> {
        Box::pin(async move {
            let mut removed = None;
            loop {
                match self.enqueue(queue, job.clone()).await? {
                    // Someone may enqueue with the key in between.
                    Enqueued::Existing(id) => {
                        if self.remove(queue, id).await? {
                            removed = Some(id);
                        }
                    }
                    added => {
                        let id = added.id();
                        return Ok(removed.map_or(added, |old| Enqueued::Replaced { id, old }));
                    }
                }
            }
        })
    }

    /// How many jobs of `queue` are scheduled, due, running and dead at
    /// `now` (store time), and since when the oldest due job has waited.
    /// Records that cannot be read are not counted.
    ///
    /// The default implementation pages through
    /// [`list_after`](Self::list_after) and [`dead_after`](Self::dead_after);
    /// backends that can count in one pass override it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] when the backend fails.
    fn stats<'a>(
        &'a self,
        queue: &'a str,
        now: Wall,
    ) -> BoxFuture<'a, Result<QueueStats, StoreError>> {
        const PAGE: usize = 256;
        Box::pin(async move {
            let mut stats = QueueStats::default();
            let mut after = None;
            loop {
                let jobs = self.list_after(queue, after, PAGE).await?;
                for job in &jobs {
                    stats.add(&job.state, now);
                }
                match jobs.last() {
                    Some(last) if jobs.len() == PAGE => after = Some(last.id),
                    _ => break,
                }
            }
            let mut after = None;
            loop {
                let jobs = self.dead_after(queue, after, PAGE).await?;
                stats.dead += jobs.len() as u64;
                match jobs.last() {
                    Some(last) if jobs.len() == PAGE => after = Some(last.id),
                    _ => break,
                }
            }
            Ok(stats)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refund_with_a_condition_matches_the_plain_setter() {
        let at = || Retry::at(Wall::from_unix_millis(0));
        assert_eq!(at().refund_if(true), at().refund());
        assert_eq!(at().refund().refund_if(false), at());
    }
}
