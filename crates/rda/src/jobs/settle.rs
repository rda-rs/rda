//! What happens to a claimed job before and after its run: the decisions
//! the [`Worker`](super::Worker) and [`Drain`](super::Drain) share, so
//! retries, backoff and the dead set behave the same whoever runs a job.

use std::sync::Arc;
use std::time::Duration;

use rda_base::error::RetryClass;
use rda_base::metrics::{self, MetricsSink};
use rda_base::time::Wall;
use rda_http::error::HttpError;
use rda_store::QueueStore;
use rda_store::queue::{ClaimedJob, Retry};

use super::{
    DeadReason, Erased, GiveUp, Interrupted, JobOptions, Jobs, Misfire, Unregistered, envelope,
    random,
};
use crate::error::Error;

/// How long a job of an unregistered type, or of a payload version this
/// build cannot read, waits before it is looked at again (another
/// process, or a later build, may know it).
pub(super) const UNKNOWN_DELAY: Duration = Duration::from_secs(60);

/// How long a job of an unregistered type waits for a runner that knows
/// it, from the first time a runner met it, before it moves to the dead
/// set.
pub(super) const UNKNOWN_LIMIT: Duration = Duration::from_secs(24 * 3600);

/// How long a runner waits before it tries again to record a job's result
/// after the store failed to.
pub(super) const RECORD_RETRY: Duration = Duration::from_secs(1);

/// How a run ended.
pub(super) enum Outcome {
    Done,
    Failed(Error),
    Panicked(crate::unwind::PanicText),
    TimedOut,
}

/// What to record for a claimed job.
pub(super) enum Write {
    Complete,
    /// Complete without running: the job expired by its misfire policy.
    Expire,
    Release(Retry),
    /// Release after a failed attempt, recording the error.
    Fail(Retry, String),
    /// Release without a failed attempt, recording a note in the errors
    /// (counted as a snooze).
    Note(Retry, String),
    /// Move to the dead set, recording the last error.
    Bury(DeadReason, String),
}

/// A claimed job that may run: its registered type and decoded envelope.
pub(super) struct Ready<'a, 'p> {
    pub(super) name: &'static str,
    pub(super) handler: &'a Arc<dyn Erased>,
    pub(super) version: u32,
    /// The payload inside the envelope, for [`Erased::start`].
    pub(super) body: &'p mut [u8],
    pub(super) options: JobOptions,
    /// How late the job was picked up.
    pub(super) late_by: Duration,
}

/// What to do with a claimed job.
pub(super) enum Start<'a, 'p> {
    Run(Ready<'a, 'p>),
    /// Settle it without running.
    Settle(Write),
    /// No job type of this name is registered here.
    Unknown(String),
}

/// Decides whether the job `claim` (whose payload is `payload`, a copy
/// the run may parse in place) runs, and logs why when it does not.
///
/// `claimed_at` is when the store made the claim, on the store's clock
/// ([`store_time::claimed_at`](super::store_time::claimed_at)): lateness
/// is measured against the job's due time on that same clock, so a host
/// whose wall clock is off neither expires jobs that are on time nor
/// runs jobs that are too late.
pub(super) fn start<'a, 'p>(
    jobs: &'a Jobs,
    claim: &ClaimedJob,
    payload: &'p mut [u8],
    claimed_at: Wall,
) -> Start<'a, 'p> {
    let Some((name, version, body)) = envelope::decode(payload) else {
        tracing::error!(job = %claim.id, "a job is not in a known format; it moves to the dead jobs");
        let error = "the saved job is not in a known format".to_owned();
        return Start::Settle(Write::Bury(DeadReason::Undecodable, error));
    };
    let Some((name, handler)) = jobs.lookup(&name) else {
        return Start::Unknown(name);
    };
    if version > handler.version() {
        // Saved by a newer build during a rolling deploy: leave it to the
        // processes that can read it.
        tracing::warn!(job = %claim.id, name, version, supported = handler.version(), "a job was saved by a newer version of its payload; it waits for a worker that reads it");
        let at = claimed_at.saturating_add(UNKNOWN_DELAY);
        return Start::Settle(Write::Release(Retry::at(at).refund()));
    }
    let options = handler.options();
    if claim.attempt > options.max_attempts {
        // Every attempt was counted when it started, so the earlier runs
        // ended without a result: they took the process down (an abort, a
        // stack overflow, a kill) or were lost with it.
        tracing::error!(
            job = %claim.id,
            name,
            attempt = claim.attempt,
            max_attempts = options.max_attempts,
            "job failed for good: its attempts were used up by runs that never finished \
             (the process stopped while they ran); it moves to the dead jobs"
        );
        let error = "the run never finished (the process stopped while it ran)".to_owned();
        return Start::Settle(Write::Bury(DeadReason::AttemptsExhausted, error));
    }
    let late_by = claimed_at
        .checked_duration_since(claim.due_at)
        .unwrap_or_default();
    if options.misfire.expires(late_by) {
        tracing::warn!(job = %claim.id, name, ?late_by, misfire = ?options.misfire, "job expired: it was picked up too late for its misfire policy and does not run");
        return Start::Settle(Write::Expire);
    }
    if late_by > Misfire::THRESHOLD {
        tracing::info!(job = %claim.id, name, ?late_by, "job runs late");
    }
    Start::Run(Ready {
        name,
        handler,
        version,
        body,
        options,
        late_by,
    })
}

/// The write for a job whose payload does not parse as its type's.
pub(super) fn undecodable(claim: &ClaimedJob, name: &str, error: &Error) -> Write {
    tracing::error!(job = %claim.id, name, %error, "a job's payload does not parse; it moves to the dead jobs");
    Write::Bury(
        DeadReason::Undecodable,
        format!("the payload does not parse: {error}"),
    )
}

/// The note recorded in the errors of a job of the unregistered type
/// `name` when a runner first meets it: its time is when the job was
/// first found without a runner that knows it, which [`unknown`] reads
/// back from the job's newest error after a restart or on another runner.
fn unknown_note(name: &str) -> String {
    format!("no job named `{name}` is registered; waiting for a worker that knows it")
}

/// The write for a job of the unregistered type `name`, claimed at `now`
/// (the store's time): another process, or a later build, may know it.
///
/// The first time a runner meets the job, the job is put back with a
/// note in its errors ([`unknown_note`]) whose time is that first
/// sighting; later sightings, by any runner and across restarts, find the
/// note as the job's newest error and only put the job back. Once the
/// note is [`UNKNOWN_LIMIT`] old, the job moves to the dead set. A store
/// that keeps no errors keeps no note either, so there the job is put
/// back for ever.
///
/// A note older than the job's newest error does not count: a job that
/// was run (and failed) by a runner that knew it in between starts the
/// day again when it is unknown once more.
pub(super) fn unknown(claim: &ClaimedJob, name: &str, now: Wall) -> Write {
    let note = unknown_note(name);
    let first_seen = claim
        .last_error
        .as_ref()
        .filter(|error| *error.message == *note)
        .map(|error| error.at);
    let retry = Retry::at(now.saturating_add(UNKNOWN_DELAY)).refund();
    let Some(first_seen) = first_seen else {
        tracing::warn!(job = %claim.id, name, "a job of an unregistered type is due; register it with `Jobs::register`; it moves to the dead jobs if no worker knows it for a day");
        return Write::Note(retry, note);
    };
    let waited = now.checked_duration_since(first_seen).unwrap_or_default();
    if waited < UNKNOWN_LIMIT {
        tracing::debug!(job = %claim.id, name, ?waited, "a job of an unregistered type is still waiting for a worker that knows it");
        return Write::Release(retry);
    }
    tracing::error!(job = %claim.id, name, "a job of an unregistered type was not picked up by any worker for a day; it moves to the dead jobs");
    let error = format!("no job named `{name}` was registered on any worker for a day");
    Write::Bury(DeadReason::UnknownKind, error)
}

/// The start of the note recorded in the errors of a job that cannot reach
/// Discord; the seconds since the first such failure and the error follow.
const OUTAGE_NOTE: &str = "Discord could not be reached (no attempt used) for ";

/// How old the newest outage note may get before it is written again.
const OUTAGE_NOTE_EVERY: Duration = Duration::from_secs(30 * 60);

/// The longest time without a new note that still belongs to the same
/// outage; more than [`OUTAGE_NOTE_EVERY`] and one wait together.
const OUTAGE_GAP: Duration = Duration::from_secs(3600);

/// Whether `error` says that a request was not carried out because Discord
/// could not be reached or the request was held back, so that running the
/// job again repeats nothing; with the shortest wait before that.
fn outage(error: &Error) -> Option<Duration> {
    let error = error.http_error()?;
    match error.retry_class() {
        // A guild that refuses the bot is not an outage: its pause ends
        // with the next refusal.
        _ if matches!(error, HttpError::GuildForbidden { .. }) => None,
        RetryClass::After(wait) => Some(wait),
        RetryClass::Backoff => Some(Duration::ZERO),
        // Discord got the request. Whatever its method was, the job may have
        // sent a message before it, which every run sends again: its runs
        // must stay counted.
        _ => None,
    }
}

/// Whether `error` says that Discord carried out a request that changes
/// something and only its answer could not be read: a job that runs again
/// does the same once more, and most likely gets the same answer.
pub(crate) fn already_done(error: &Error) -> bool {
    // The route is `METHOD /template`.
    matches!(error.http_error(), Some(HttpError::Json { route, .. }) if !route.starts_with("GET "))
}

/// The write for a run that failed with an [`outage`] error asking for a
/// wait of at least `wait`: put back without using an attempt, or the dead
/// set once the outage has lasted for the job's
/// [`outage_limit`](JobOptions::outage_limit).
///
/// The job's newest error carries how long the outage has lasted from one
/// run to the next, like the note of an [`unknown`] job. It is written
/// again only now and then, so the job's earlier errors are not pushed out
/// at once.
fn unreachable(run: &Finished<'_>, error: &Error, wait: Duration, now: Wall) -> Write {
    let (id, name) = (run.claim.id, run.name);
    let noted = run.claim.last_error.as_ref().and_then(|last| {
        let rest = last.message.strip_prefix(OUTAGE_NOTE)?;
        let lasted = Duration::from_secs(rest.split_once(" s:")?.0.parse().ok()?);
        let age = now.checked_duration_since(last.at).unwrap_or_default();
        (age <= OUTAGE_GAP.max(wait.saturating_mul(2))).then_some((lasted, age))
    });
    let lasted = noted.map_or(Duration::ZERO, |(lasted, age)| lasted.saturating_add(age));
    if noted.is_some() && lasted >= run.options.outage_limit {
        tracing::error!(job = %id, name, %error, ?lasted, "job failed for good: Discord could not be reached for too long; it moves to the dead jobs");
        return Write::Bury(DeadReason::AttemptsExhausted, error.to_string());
    }
    let delay = run
        .options
        .backoff
        .outage_delay(lasted, random((id, run.claim.claim)))
        .max(wait);
    let retry = Retry::at(now.saturating_add(delay)).refund();
    if noted.is_some_and(|(_, age)| age < OUTAGE_NOTE_EVERY) {
        tracing::debug!(job = %id, name, %error, ?lasted, retry_in = ?delay, "job still cannot reach Discord");
        return Write::Release(retry);
    }
    tracing::warn!(job = %id, name, %error, ?lasted, retry_in = ?delay, "job could not reach Discord; it runs again later, without using an attempt");
    let note = format!("{OUTAGE_NOTE}{} s: {error}", lasted.as_secs());
    Write::Note(retry, note)
}

/// A finished run, as [`finish`] needs it.
pub(super) struct Finished<'a> {
    pub(super) claim: &'a ClaimedJob,
    pub(super) name: &'static str,
    /// The attempt the run started as.
    pub(super) attempt: u32,
    pub(super) options: &'a JobOptions,
    /// Whether the runner is shutting down.
    pub(super) stopping: bool,
    /// Whether the run was told to stop.
    pub(super) stop_signalled: bool,
    /// Whether the job was claimed again while it ran, which counted one
    /// attempt too many.
    pub(super) adopted: bool,
}

/// The write for a run that ended with `outcome` at `now` (the store's
/// time, which retry times are measured from): complete it, retry it
/// after its backoff, put it back for a shutdown or an outage, or move it to
/// the dead set. Logs the decision.
pub(super) fn finish(outcome: Outcome, run: &Finished<'_>, now: Wall) -> Write {
    let (id, name, attempt) = (run.claim.id, run.name, run.attempt);
    let error = match outcome {
        Outcome::Done => {
            tracing::debug!(job = %id, name, attempt, "job done");
            return Write::Complete;
        }
        Outcome::Failed(error) => error,
        Outcome::Panicked(panic) => Error::internal(format!("the job panicked{panic}")),
        Outcome::TimedOut => Error::internal(format!(
            "the job ran longer than its timeout of {:?}",
            run.options.timeout
        )),
    };
    if let Some(Unregistered(kind)) = error.downcast_ref::<Unregistered>() {
        return unknown(run.claim, kind, now);
    }
    let interrupted = error.downcast_ref::<Interrupted>().is_some();
    let gave_up = error.downcast_ref::<GiveUp>().is_some();
    if !interrupted && !gave_up && already_done(&error) {
        tracing::error!(job = %id, name, attempt, %error, "Discord did what the job asked for, but its answer could not be read; the job moves to the dead jobs, as another run would repeat it");
        return Write::Bury(DeadReason::AnswerUnreadable, error.to_string());
    }
    if run.stopping && !interrupted && !gave_up {
        // The stop may have caused it, so it costs no attempt; the error is
        // kept, for a job that would have failed anyway.
        tracing::warn!(job = %id, name, attempt, %error, "job failed while the worker was stopping; it runs again later");
        return Write::Note(Retry::at(now).refund(), error.to_string());
    }
    if interrupted && (run.stopping || run.stop_signalled) {
        tracing::info!(job = %id, name, attempt, %error, "job stopped for shutdown; it runs again later");
        return Write::Release(Retry::at(now).refund());
    }
    if !interrupted
        && !gave_up
        && !run.options.outage_limit.is_zero()
        && let Some(wait) = outage(&error)
    {
        return unreachable(run, &error, wait, now);
    }
    let delay = run.options.backoff.delay(attempt, random((id, attempt)));
    let at = now.saturating_add(delay);
    if interrupted {
        tracing::debug!(job = %id, name, attempt, retry_in = ?delay, "job interrupted itself; it continues later");
        return Write::Release(Retry::at(at).refund());
    }
    let reason = if gave_up {
        Some(DeadReason::GaveUp)
    } else {
        (attempt >= run.options.max_attempts).then_some(DeadReason::AttemptsExhausted)
    };
    if let Some(reason) = reason {
        tracing::error!(job = %id, name, attempt, %error, "job failed for good; it moves to the dead jobs");
        return Write::Bury(reason, error.to_string());
    }
    tracing::warn!(job = %id, name, attempt, %error, retry_in = ?delay, "job failed; retrying");
    // A claim adopted during the run counted a second attempt for one run;
    // give that one back.
    Write::Fail(Retry::at(at).refund_if(run.adopted), error.to_string())
}

/// Notes the end of a run of `claim` that took `took`, whose job was
/// [replaced](super::Schedule::replace) meanwhile: the store has nothing left
/// to record it on.
pub(super) fn replaced(
    jobs: &Jobs,
    sink: Option<&Arc<dyn MetricsSink>>,
    span: &tracing::Span,
    claim: &ClaimedJob,
    name: &str,
    outcome: Outcome,
    took: Duration,
) {
    let _entered = span.enter();
    let id = claim.id;
    let error = match outcome {
        Outcome::Done => None,
        Outcome::Failed(error) => Some(error.to_string()),
        Outcome::Panicked(panic) => Some(format!("the job panicked{panic}")),
        Outcome::TimedOut => Some("the job ran longer than its timeout".to_owned()),
    };
    let counters = &jobs.shared.counters;
    let (counter, label) = if let Some(error) = &error {
        tracing::warn!(job = %id, name, %error, "job failed; it does not run again, because another job took its place while it ran");
        (&counters.lost, "fenced")
    } else {
        tracing::debug!(job = %id, name, "job done; another job took its place while it ran");
        (&counters.done, "done")
    };
    super::counters::bump(counter, 1);
    super::span::record(span, "replaced", error.is_some());
    if let Some(sink) = sink {
        sink.observe_duration(metrics::JOB_DURATION_SECONDS, &[name], took);
        sink.increment(metrics::JOBS_FINISHED_TOTAL, &[name, label]);
    }
}

/// Records in `sink` how late `claim` was picked up: from when it became
/// due to `claimed_at`, when the store made the claim (both store times),
/// under the job queue `queue`.
pub(super) fn observe_lag(
    sink: Option<&Arc<dyn MetricsSink>>,
    queue: &str,
    claim: &ClaimedJob,
    claimed_at: Wall,
) {
    if let Some(sink) = sink {
        let lag = claimed_at
            .checked_duration_since(claim.due_at)
            .unwrap_or_default();
        sink.observe_duration(metrics::JOB_SCHEDULE_LAG_SECONDS, &[queue], lag);
    }
}

/// Records in `sink` a run of the job type `name` that started as attempt
/// `attempt`, took `took` and is settled with `write`: its duration, and
/// its attempts when `write` ends the job for good.
pub(super) fn observe_run(
    sink: Option<&Arc<dyn MetricsSink>>,
    name: &str,
    attempt: u32,
    took: Duration,
    write: &Write,
) {
    let Some(sink) = sink else { return };
    sink.observe_duration(metrics::JOB_DURATION_SECONDS, &[name], took);
    if matches!(write, Write::Complete | Write::Bury(..)) {
        sink.observe(metrics::JOB_ATTEMPTS, &[name], f64::from(attempt));
    }
}

/// The `kind` label of `claim`: its job's registered name, or `unknown`
/// for a job this process has no type for (the label stays bounded
/// whatever the store holds).
pub(super) fn kind_of(jobs: &Jobs, claim: &ClaimedJob) -> &'static str {
    let mut payload = claim.payload.clone();
    envelope::decode(&mut payload)
        .and_then(|(name, _, _)| jobs.lookup(&name).map(|(name, _)| name))
        .unwrap_or("unknown")
}

/// Records `write` for `claim` in `queues`, counting it in the counters
/// of `jobs` and in `sink`. Returns `false` when the store failed, after
/// logging it: unless another try records it, the job runs again once its
/// claim lapses. A claim that is gone leaves nothing to record.
///
/// `again` says that an earlier try failed. That one may have reached the
/// store nevertheless, so a claim that is gone then counts as recorded.
pub(super) async fn apply(
    jobs: &Jobs,
    queues: &dyn QueueStore,
    sink: Option<&Arc<dyn MetricsSink>>,
    claim: &ClaimedJob,
    write: &Write,
    again: bool,
) -> bool {
    let counters = &jobs.shared.counters;
    let (result, counter, outcome) = match write {
        Write::Complete => (queues.complete(claim).await, &counters.done, "done"),
        Write::Expire => (queues.complete(claim).await, &counters.expired, "expired"),
        Write::Release(retry) => (
            queues.release(claim, *retry).await,
            &counters.snoozed,
            "snooze",
        ),
        Write::Fail(retry, error) => (
            queues.fail(claim, *retry, error).await,
            &counters.retried,
            "retry",
        ),
        Write::Note(retry, note) => (
            queues.fail(claim, *retry, note).await,
            &counters.snoozed,
            "snooze",
        ),
        Write::Bury(reason, error) => (
            queues.bury(claim, reason.as_str(), Some(error)).await,
            &counters.dead,
            "dead",
        ),
    };
    let kind = kind_of(jobs, claim);
    match result {
        Err(error) if error.is_conflict() && !again => {
            super::counters::bump(&counters.lost, 1);
            if let Some(sink) = sink {
                sink.increment(metrics::JOBS_FINISHED_TOTAL, &[kind, "fenced"]);
                sink.increment(metrics::JOB_LEASE_LOST_TOTAL, &[kind]);
            }
            tracing::debug!(job = %claim.id, "the job was cancelled or taken over while it ran");
        }
        Err(error) if !error.is_conflict() && again => {
            tracing::debug!(job = %claim.id, %error, "still could not record a job's result");
            return false;
        }
        Err(error) if !error.is_conflict() => {
            tracing::warn!(job = %claim.id, %error, "could not record a job's result; unless another try does, it runs again when its claim lapses");
            return false;
        }
        _ => {
            super::counters::bump(counter, 1);
            if let Some(sink) = sink {
                sink.increment(metrics::JOBS_FINISHED_TOTAL, &[kind, outcome]);
            }
        }
    }
    true
}
