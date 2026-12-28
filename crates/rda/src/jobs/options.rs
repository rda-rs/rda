//! How a kind of job is retried, and what happens to one that is late.

use std::time::Duration;

use rda_store::queue::JobPriority;

use super::queues::DEFAULT_QUEUE;

/// What a worker does with a job it picks up later than it was due; see
/// the [module docs](super#late-jobs). The lateness is the time between the
/// moment the job became due (its run time, or its retry time) and the
/// moment a worker claimed it.
///
/// One-off jobs know two policies: run anyway ([`fire_now`](Self::fire_now),
/// the default, or [`fire_within`](Self::fire_within) a limit), or
/// [`skip`](Self::skip) the job once it is late at all.
///
/// # Examples
///
/// ```
/// use rda::jobs::{Job, JobCtx};
/// use rda::prelude::*;
///
/// /// Reminds a channel of something; pointless when more than an hour late.
/// #[rda::job(misfire = fire_within(hours(1)))]
/// async fn remind(ctx: JobCtx, Job((channel, text)): Job<(ChannelId, String)>) -> Result {
///     let text = if ctx.late_by() > mins(5) {
///         format!("{text} (sorry, this reminder is late)")
///     } else {
///         text
///     };
///     channel.send(ctx.http(), text).await?;
///     Ok(())
/// }
/// # let _ = remind;
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Misfire {
    /// Runs the job however late it is, unless it is later than
    /// `max_late`: then it expires without running.
    FireNow {
        /// The latest a run still makes sense, or `None` for no limit.
        max_late: Option<Duration>,
    },
    /// Expires the job without running it when it is later than
    /// `threshold`.
    Skip {
        /// How late a job may be before it counts as missed.
        threshold: Duration,
    },
}

impl Misfire {
    /// How late a job may be before [`skip`](Self::skip) counts it as
    /// missed, and before a late run is logged: 60 seconds, so ordinary
    /// delays (a busy worker, a short restart) do not count.
    pub const THRESHOLD: Duration = Duration::from_secs(60);

    /// Runs the job however late it is (the default).
    pub const fn fire_now() -> Self {
        Self::FireNow { max_late: None }
    }

    /// Runs the job if it is at most `max_late` late; otherwise it expires.
    /// For work that is pointless after a while, like a reminder.
    pub const fn fire_within(max_late: Duration) -> Self {
        Self::FireNow {
            max_late: Some(max_late),
        }
    }

    /// Expires the job when it is more than [`THRESHOLD`](Self::THRESHOLD)
    /// late. For work that only matters on time.
    pub const fn skip() -> Self {
        Self::skip_after(Self::THRESHOLD)
    }

    /// Expires the job when it is more than `threshold` late.
    pub const fn skip_after(threshold: Duration) -> Self {
        Self::Skip { threshold }
    }

    /// Whether a job that is `late` expires instead of running.
    pub fn expires(&self, late: Duration) -> bool {
        match *self {
            Self::FireNow { max_late } => max_late.is_some_and(|max| late > max),
            Self::Skip { threshold } => late > threshold,
        }
    }
}

impl Default for Misfire {
    fn default() -> Self {
        Self::fire_now()
    }
}

/// How long to wait before retrying a failed job.
///
/// The wait after the `n`th failed attempt is `base · 2^(n−1)`, at most
/// `cap`. With jitter (the default) the actual wait is a random time
/// between zero and that value ("full jitter"), so jobs that failed
/// together do not all retry at the same moment.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Backoff {
    base: Duration,
    cap: Duration,
    jitter: bool,
}

impl Backoff {
    /// Doubling waits from `base` up to `cap`, with jitter.
    pub const fn exponential(base: Duration, cap: Duration) -> Self {
        Self {
            base,
            cap,
            jitter: true,
        }
    }

    /// The same wait after every failure, with jitter.
    pub const fn fixed(wait: Duration) -> Self {
        Self::exponential(wait, wait)
    }

    /// Waits exactly the computed time, without jitter (for tests, or
    /// when retries must be predictable).
    #[must_use]
    pub const fn without_jitter(self) -> Self {
        self.without_jitter_if(true)
    }

    /// Waits exactly the computed time like
    /// [`without_jitter`](Self::without_jitter) if `condition` is true and
    /// adds jitter (the default) if it is false, such as
    /// `.without_jitter_if(cfg!(test))`.
    #[must_use]
    pub const fn without_jitter_if(mut self, condition: bool) -> Self {
        self.jitter = !condition;
        self
    }

    /// The longest wait after failed attempt `attempt` (counting from 1).
    pub fn ceiling(&self, attempt: u32) -> Duration {
        let doublings = attempt.saturating_sub(1).min(31);
        self.base
            .checked_mul(1 << doublings)
            .unwrap_or(self.cap)
            .min(self.cap)
    }

    /// The wait after failed attempt `attempt`; `random` (any value) picks
    /// the point within the jitter range.
    pub(crate) fn delay(&self, attempt: u32, random: u64) -> Duration {
        let ceiling = self.ceiling(attempt);
        if !self.jitter {
            return ceiling;
        }
        let millis = u64::try_from(ceiling.as_millis()).unwrap_or(u64::MAX);
        Duration::from_millis(random % millis.saturating_add(1))
    }

    /// The wait before a job tries again that could not reach Discord for
    /// `elapsed` so far: as long as that, from the first wait up to
    /// [`OUTAGE_WAIT`], so it doubles without a count of tries. With
    /// jitter it is at least half of it: such jobs cost no attempt, so a
    /// wait near zero would only repeat the failure.
    pub(crate) fn outage_delay(&self, elapsed: Duration, random: u64) -> Duration {
        let ceiling = elapsed.min(OUTAGE_WAIT).max(self.ceiling(1));
        if !self.jitter {
            return ceiling;
        }
        let half = u64::try_from(ceiling.as_millis() / 2).unwrap_or(u64::MAX);
        Duration::from_millis(half.saturating_add(random % half.saturating_add(1)))
    }
}

/// The longest a job waits between two tries while Discord cannot be
/// reached (unless its first wait, or the wait the error asks for, is
/// longer): short, so work goes on soon after the outage.
pub(super) const OUTAGE_WAIT: Duration = Duration::from_secs(5 * 60);

/// How a job is retried and timed.
///
/// # Examples
///
/// ```
/// use rda::jobs::{Backoff, JobOptions, Misfire};
/// use rda::prelude::*;
///
/// let options = JobOptions::new()
///     .max_attempts(3)
///     .backoff(Backoff::exponential(secs(1), mins(1)))
///     .timeout(secs(30))
///     .misfire(Misfire::fire_within(mins(10)));
/// assert_eq!(options.max_attempts, 3);
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct JobOptions {
    /// How many attempts a job gets before it moves to the dead jobs (at
    /// least 1).
    /// Default 8.
    pub max_attempts: u32,
    /// The wait before each retry. Default: from 5 seconds, doubling up to
    /// an hour, with jitter.
    pub backoff: Backoff,
    /// How long one attempt may run before it is stopped and counted as
    /// failed. Default 5 minutes.
    pub timeout: Duration,
    /// What happens when the job is picked up late. Default
    /// [`Misfire::fire_now`]: it runs however late.
    pub misfire: Misfire,
    /// The priority of the job type's jobs; one job can be given another
    /// with [`Schedule::priority`]. Default [`JobPriority::Normal`].
    ///
    /// [`Schedule::priority`]: super::Schedule::priority
    pub priority: JobPriority,
    /// Whether every job is enqueued as if with
    /// [`Schedule::unique`]`(payload)`: a job is not enqueued while one of
    /// the same type with an equal payload (the same JSON) is waiting or
    /// running. An explicit [`Schedule::unique`] key takes precedence.
    /// Default `false`.
    ///
    /// The payload's JSON is the key (its hash when it is long), so use
    /// types whose JSON does not depend on chance: a `HashMap` lists its
    /// entries in random order, a `BTreeMap` does not.
    ///
    /// [`Schedule::unique`]: super::Schedule::unique
    pub unique_args: bool,
    /// The queue the job type's jobs are saved in and run from (default
    /// [`DEFAULT_QUEUE`]); see [queues](super#queues). A name of 1 to 64
    /// ASCII letters, digits, `_`, `-`, `.` and `:`.
    pub queue: &'static str,
    /// How long failures because Discord cannot be reached use no attempt
    /// (see [outages](super#outages)). When they go on for longer, the job
    /// moves to the dead jobs. Default 24 hours; zero counts them like
    /// every other failure.
    pub outage_limit: Duration,
}

impl JobOptions {
    /// The default options.
    pub const fn new() -> Self {
        Self {
            max_attempts: 8,
            backoff: Backoff::exponential(Duration::from_secs(5), Duration::from_secs(3600)),
            timeout: Duration::from_secs(300),
            misfire: Misfire::fire_now(),
            priority: JobPriority::Normal,
            unique_args: false,
            queue: DEFAULT_QUEUE,
            outage_limit: Duration::from_secs(24 * 3600),
        }
    }

    /// Sets [`max_attempts`](Self::max_attempts) (0 counts as 1).
    #[must_use]
    pub const fn max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = if attempts == 0 { 1 } else { attempts };
        self
    }

    /// Sets [`backoff`](Self::backoff).
    #[must_use]
    pub const fn backoff(mut self, backoff: Backoff) -> Self {
        self.backoff = backoff;
        self
    }

    /// Sets [`timeout`](Self::timeout).
    #[must_use]
    pub const fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Sets [`misfire`](Self::misfire).
    #[must_use]
    pub const fn misfire(mut self, misfire: Misfire) -> Self {
        self.misfire = misfire;
        self
    }

    /// Sets [`priority`](Self::priority).
    #[must_use]
    pub const fn priority(mut self, priority: JobPriority) -> Self {
        self.priority = priority;
        self
    }

    /// Turns [`unique_args`](Self::unique_args) on.
    #[must_use]
    pub const fn unique_args(self) -> Self {
        self.unique_args_if(true)
    }

    /// Sets [`unique_args`](Self::unique_args) to `condition`.
    #[must_use]
    pub const fn unique_args_if(mut self, condition: bool) -> Self {
        self.unique_args = condition;
        self
    }

    /// Sets [`queue`](Self::queue).
    #[must_use]
    pub const fn queue(mut self, queue: &'static str) -> Self {
        self.queue = queue;
        self
    }

    /// Sets [`outage_limit`](Self::outage_limit).
    #[must_use]
    pub const fn outage_limit(mut self, limit: Duration) -> Self {
        self.outage_limit = limit;
        self
    }
}

impl Default for JobOptions {
    fn default() -> Self {
        Self::new()
    }
}
