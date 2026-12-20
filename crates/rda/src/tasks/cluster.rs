//! Cluster tasks: each occurrence is scheduled once across all processes
//! that share a store, as a job any worker runs.

use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_rt::tokio::Cancellation;
use rda_store::{Expect, Kv, StoreError};
use tracing::Instrument as _;

use super::ctx::Run;
use super::runner::{Common, jitter};
use super::{Entry, TaskCtx, TaskMisfire, Tasks, Trigger};
use crate::error::{Error, Result};
use crate::jobs::{Backoff, JobCtx, JobHandler, JobOptions, Jobs, Misfire as JobMisfire};

/// How late an occurrence may be found before it counts as missed and the
/// task's [`TaskMisfire`] policy applies.
const ON_TIME: Duration = Duration::from_secs(60);

/// The longest a scheduler sleeps before reading the store again, which
/// bounds how far a disagreement between store and local time can delay
/// an occurrence.
const POLL: Duration = Duration::from_secs(60);

/// How long a claimed but not yet enqueued occurrence waits before
/// another process enqueues it (its scheduler died in between).
const PENDING_GRACE: Duration = Duration::from_secs(30);

/// The most missed occurrences a scheduler looks at one by one; beyond
/// it, the older ones are only counted.
const MAX_BACKFILL: usize = 1_000;

/// How long a cluster task's run may take, as a job.
const TIMEOUT: Duration = Duration::from_secs(3600);

/// The job that runs the occurrences of the cluster tasks of a [`Tasks`];
/// register it on the bot's [`Jobs`] with
/// [`Tasks::occurrences`](super::Tasks::occurrences).
///
/// Its saved name is `rda:task`; the payload is the task's name, the
/// occurrence's time (Unix milliseconds) and the number of missed
/// occurrences it stands in for.
#[derive(Clone)]
pub struct TaskOccurrences {
    tasks: Tasks,
}

impl TaskOccurrences {
    pub(super) fn new(tasks: Tasks) -> Self {
        Self { tasks }
    }
}

impl std::fmt::Debug for TaskOccurrences {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskOccurrences")
            .field("tasks", &self.tasks)
            .finish()
    }
}

impl JobHandler for TaskOccurrences {
    type Payload = (String, i64, u64);

    const NAME: &'static str = "rda:task";

    fn options(&self) -> JobOptions {
        // The scheduler already applied the task's misfire policy: an
        // occurrence runs however late it is claimed.
        JobOptions::new()
            .max_attempts(3)
            .backoff(Backoff::exponential(
                Duration::from_secs(1),
                Duration::from_secs(60),
            ))
            .timeout(TIMEOUT)
            .misfire(JobMisfire::fire_now())
    }

    fn run(&self, ctx: JobCtx, (name, at, missed): Self::Payload) -> BoxFuture<'static, Result> {
        let entry = self.tasks.entry(&name);
        Box::pin(async move {
            let Some(entry) = entry else {
                return Err(Error::internal(format!(
                    "cluster task `{name}` is not registered in this process; \
                     the occurrence is retried (another process may know it)"
                )));
            };
            entry.control.count_run();
            let scheduled_for = Wall::from_unix_millis(at);
            let now = ctx.jobs().store().clock().wall();
            let (stop, states) = ctx.parts();
            let run = Run {
                scheduled_for,
                late_by: now
                    .checked_duration_since(scheduled_for)
                    .unwrap_or_default(),
                missed,
            };
            let http = ctx.http().clone();
            let clock = Arc::clone(ctx.jobs().store().clock());
            let task_ctx = TaskCtx::new(
                Arc::clone(&entry.name),
                run,
                stop,
                http,
                states,
                None,
                clock,
            );
            // Inside the occurrence's `job.run` span, a root trace: the
            // scheduler enqueued it outside any trace.
            let span = tracing::info_span!("task.run", task = &*entry.name);
            entry.handler.run(task_ctx).instrument(span).await
        })
    }
}

/// The last occurrence a cluster task's schedulers agreed on, saved under
/// `rda:task:{name}:last`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct Record {
    /// The occurrence (Unix milliseconds).
    last: i64,
    /// The missed occurrences it stands in for.
    missed: u64,
    /// Whether its job was enqueued; `false` between claiming the
    /// occurrence and enqueueing it.
    enqueued: bool,
}

impl Record {
    fn encode(self) -> Vec<u8> {
        format!("{} {} {}", self.last, self.missed, u8::from(self.enqueued)).into_bytes()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut parts = text.split(' ');
        let record = Self {
            last: parts.next()?.parse().ok()?,
            missed: parts.next()?.parse().ok()?,
            enqueued: parts.next()? == "1",
        };
        parts.next().is_none().then_some(record)
    }
}

/// The occurrence of `trigger` after `after` (store time).
pub(super) fn next_after(trigger: &Trigger, after: Wall) -> Option<Wall> {
    match trigger {
        Trigger::Every(period) => {
            let period = i64::try_from(period.as_millis()).ok()?.max(1);
            let at = after.as_unix_millis();
            Some(Wall::from_unix_millis((at.div_euclid(period) + 1) * period))
        }
        Trigger::FixedDelay(_) => None,
        #[cfg(feature = "cron")]
        Trigger::Cron(cron) => cron.next_after(after),
    }
}

/// The occurrences after `last` up to `now`: the newest ones (at most
/// [`MAX_BACKFILL`], oldest first) and how many there are in all.
fn due(trigger: &Trigger, last: Wall, now: Wall) -> (Vec<Wall>, u64) {
    if let Trigger::Every(period) = trigger {
        // Arithmetic: a short period after a long outage has many.
        let Some(first) = next_after(trigger, last).filter(|first| *first <= now) else {
            return (Vec::new(), 0);
        };
        let period = i64::try_from(period.as_millis()).unwrap_or(i64::MAX).max(1);
        let count = (now.as_unix_millis() - first.as_unix_millis()) / period + 1;
        let newest = first.as_unix_millis() + (count - 1) * period;
        let listed = count.min(MAX_BACKFILL as i64);
        let times = (0..listed)
            .rev()
            .map(|back| Wall::from_unix_millis(newest - back * period))
            .collect();
        return (times, u64::try_from(count).unwrap_or(0));
    }
    let mut times = std::collections::VecDeque::new();
    let mut count = 0u64;
    let mut at = last;
    while let Some(next) = next_after(trigger, at).filter(|next| *next <= now) {
        if times.len() == MAX_BACKFILL {
            times.pop_front();
        }
        times.push_back(next);
        count += 1;
        at = next;
    }
    (times.into(), count)
}

/// Which occurrences to enqueue, with the missed count of each, for the
/// `due` ones of which there are `count`.
fn plan(misfire: TaskMisfire, due: &[Wall], count: u64, now: Wall) -> Vec<(Wall, u64)> {
    let Some(&newest) = due.last() else {
        return Vec::new();
    };
    let on_time = now.checked_duration_since(newest).unwrap_or_default() <= ON_TIME;
    if count == 1 && on_time {
        return vec![(newest, 0)];
    }
    match misfire {
        TaskMisfire::Skip if on_time => vec![(newest, 0)],
        TaskMisfire::Skip => Vec::new(),
        TaskMisfire::Coalesce => vec![(newest, count - 1)],
        TaskMisfire::FireAll { max } => {
            let take = due
                .len()
                .min(usize::try_from(max.max(1)).unwrap_or(usize::MAX));
            due[due.len() - take..].iter().map(|&at| (at, 0)).collect()
        }
    }
}

/// Schedules the occurrences of cluster task `entry` until `stop` fires.
/// Every process runs one per task; the store decides which of them
/// enqueues each occurrence.
pub(super) async fn run(entry: Arc<Entry>, common: Common, stop: Cancellation, jobs: Jobs) {
    let clock = Arc::clone(&common.clock);
    let mut jumps = clock.subscribe_jumps();
    let mut failures = 0u32;
    while !stop.is_cancelled() {
        let wait = match step(&entry, &jobs).await {
            Ok(wait) => {
                failures = 0;
                wait
            }
            Err(error) => {
                failures = failures.saturating_add(1);
                let wait = Duration::from_secs(1).saturating_mul(1 << failures.min(5));
                tracing::warn!(task = %entry.name, %error, retry_in = ?wait, "could not schedule the cluster task");
                wait
            }
        };
        tokio::select! {
            () = stop.cancelled() => {}
            () = clock.sleep(wait.min(POLL)) => {}
            Some(_) = jumps.next() => {}
        }
    }
}

/// Looks at the store once: enqueues the due occurrences if this process
/// wins them, and returns how long to wait for the next one.
async fn step(entry: &Entry, jobs: &Jobs) -> Result<Duration, StoreError> {
    let kv = jobs.store().kv();
    let key = format!("rda:task:{}:last", entry.name);
    let trigger = &entry.options.trigger;
    let now = kv.now().await?;
    let until = |at: Wall| {
        next_after(trigger, at)
            .and_then(|next| next.checked_duration_since(now))
            .unwrap_or(POLL)
    };
    let Some(stored) = kv.get(&key).await? else {
        // The first process ever: count from now, nothing is missed.
        let record = Record {
            last: now.as_unix_millis(),
            missed: 0,
            enqueued: true,
        };
        put(kv, &key, record, Expect::Absent).await?;
        return Ok(until(now));
    };
    let Some(record) = Record::decode(&stored.value) else {
        tracing::warn!(task = %entry.name, key, "the cluster task's record cannot be read; starting from now");
        let record = Record {
            last: now.as_unix_millis(),
            missed: 0,
            enqueued: true,
        };
        put(kv, &key, record, Expect::Version(stored.version)).await?;
        return Ok(until(now));
    };
    let last = Wall::from_unix_millis(record.last);
    if !record.enqueued
        && now.checked_duration_since(last).unwrap_or_default() > PENDING_GRACE
        && put(
            kv,
            &key,
            Record {
                enqueued: true,
                ..record
            },
            Expect::Version(stored.version),
        )
        .await?
    {
        // The process that claimed it stopped before enqueueing it.
        enqueue(entry, jobs, last, record.missed).await?;
        return Ok(Duration::ZERO);
    }
    let (times, count) = due(trigger, last, now);
    if count == 0 {
        return Ok(until(last.max(now)));
    }
    let newest = times[times.len() - 1];
    let plan = plan(entry.options.misfire, &times, count, now);
    let skipped = count - plan.iter().map(|(_, missed)| missed + 1).sum::<u64>();
    let claimed = Record {
        last: newest.as_unix_millis(),
        missed: plan.last().map_or(0, |(_, missed)| *missed),
        enqueued: plan.is_empty(),
    };
    // The compare-and-set picks one process per occurrence.
    if !put(kv, &key, claimed, Expect::Version(stored.version)).await? {
        return Ok(until(newest.max(now)));
    }
    if skipped > 0 {
        tracing::warn!(task = %entry.name, skipped, "cluster task occurrences were missed and skipped");
    }
    for &(at, missed) in &plan {
        enqueue(entry, jobs, at, missed).await?;
    }
    if !plan.is_empty() {
        let done = Record {
            enqueued: true,
            ..claimed
        };
        // A lost race here only means another process saw it pending.
        let _ = put(kv, &key, done, Expect::Any).await;
    }
    Ok(until(newest.max(now)))
}

/// Writes `record` if `expect` holds; `false` when it did not.
async fn put(
    kv: &Arc<dyn Kv>,
    key: &str,
    record: Record,
    expect: Expect,
) -> Result<bool, StoreError> {
    match kv.put(key, record.encode(), None, expect).await {
        Ok(_) => Ok(true),
        Err(error) if error.is_conflict() => Ok(false),
        Err(error) => Err(error),
    }
}

/// Enqueues the occurrence `at` of `entry`, unique per occurrence, with
/// the task's jitter.
async fn enqueue(entry: &Entry, jobs: &Jobs, at: Wall, missed: u64) -> Result<(), StoreError> {
    let delay = jitter(entry.options.jitter, (&*entry.name, at.as_unix_millis()));
    let enqueued = jobs
        .enqueue_as::<TaskOccurrences>((entry.name.to_string(), at.as_unix_millis(), missed))
        .at(at.saturating_add(delay))
        .unique(format!("{}:{}", entry.name, at.as_unix_millis()))
        .await;
    match enqueued {
        Ok(_) => Ok(()),
        Err(error) => Err(StoreError::unavailable(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wall(seconds: i64) -> Wall {
        Wall::from_unix_millis(seconds * 1000)
    }

    #[test]
    fn records_round_trip() {
        let record = Record {
            last: 1_800_000_000_000,
            missed: 3,
            enqueued: false,
        };
        assert_eq!(Record::decode(&record.encode()), Some(record));
        assert_eq!(Record::decode(b"1 2"), None);
        assert_eq!(Record::decode(b"1 2 1 4"), None);
    }

    #[test]
    fn fixed_rate_occurrences_are_aligned_to_the_epoch() {
        let every = Trigger::Every(Duration::from_secs(60));
        assert_eq!(next_after(&every, wall(125)), Some(wall(180)));
        assert_eq!(next_after(&every, wall(180)), Some(wall(240)));
        let (times, count) = due(&every, wall(100), wall(250));
        assert_eq!((times, count), (vec![wall(120), wall(180), wall(240)], 3));
        assert_eq!(due(&every, wall(100), wall(110)), (Vec::new(), 0));
        let (times, count) = due(&Trigger::Every(Duration::from_secs(1)), wall(0), wall(5000));
        assert_eq!((times.len(), count), (MAX_BACKFILL, 5000));
        assert_eq!(times.last(), Some(&wall(5000)));
    }

    #[test]
    fn misfire_policies_plan_missed_occurrences() {
        let due = [wall(60), wall(120), wall(180)];
        let now = wall(500);
        assert_eq!(
            plan(TaskMisfire::Coalesce, &due[2..], 1, wall(185)),
            [(wall(180), 0)]
        );
        assert_eq!(plan(TaskMisfire::Skip, &due, 3, now), []);
        assert_eq!(
            plan(TaskMisfire::Skip, &due, 3, wall(190)),
            [(wall(180), 0)]
        );
        assert_eq!(plan(TaskMisfire::Coalesce, &due, 3, now), [(wall(180), 2)]);
        assert_eq!(
            plan(TaskMisfire::FireAll { max: 2 }, &due, 3, now),
            [(wall(120), 0), (wall(180), 0)]
        );
    }
}
