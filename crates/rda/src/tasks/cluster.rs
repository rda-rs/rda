//! Cluster tasks: each occurrence is scheduled once across all processes
//! that share a store, as a job any worker runs.

use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Mono, Wall};
use rda_rt::tokio::Cancellation;
use rda_store::{Expect, Kv, StoreError};
use tracing::Instrument as _;

use super::ctx::Run;
use super::runner::{Common, jitter};
use super::{CLOCK_SET_BACK, Entry, TaskCtx, TaskMisfire, Tasks, Trigger};
use crate::error::{Error, Result};
use crate::jobs::{
    Backoff, GiveUp, Interrupted, JobCtx, JobHandler, JobOptions, Jobs, Misfire as JobMisfire,
    Unregistered, already_done,
};

/// How late an occurrence may be found before it counts as missed and the
/// task's [`TaskMisfire`] policy applies.
const ON_TIME: Duration = Duration::from_secs(60);

/// The longest a scheduler sleeps before reading the store again, which
/// bounds how far a disagreement between store and local time can delay
/// an occurrence.
const POLL: Duration = Duration::from_secs(60);

/// How long another process watches a claimed but not yet enqueued
/// occurrence before it enqueues it itself (its scheduler died in
/// between).
const PENDING_GRACE: Duration = Duration::from_secs(30);

/// The shortest wait between two looks at an occurrence that another
/// process claimed.
const PENDING_POLL: Duration = Duration::from_secs(1);

/// The most missed occurrences a scheduler looks at one by one; beyond
/// it, the older ones are only counted.
const MAX_BACKFILL: usize = 1_000;

/// How long a cluster task's run may take, as a job.
const TIMEOUT: Duration = Duration::from_secs(3600);

/// The job that runs the occurrences of the cluster tasks of a [`Tasks`];
/// register it on the bot's [`Jobs`] with
/// [`Tasks::occurrences`](super::Tasks::occurrences).
///
/// A [`Jobs`] takes several of them (the bot's and those of its plugins):
/// they become one, and a task that more than one has runs as the one
/// registered first has it.
///
/// Its saved name is `rda:task`; the payload is the task's name, the
/// occurrence's time (Unix milliseconds) and the number of missed
/// occurrences it stands in for.
#[derive(Clone)]
pub struct TaskOccurrences {
    /// Several when occurrences of more than one set were registered; the
    /// first that has a task runs it.
    sets: Vec<Tasks>,
}

impl TaskOccurrences {
    pub(super) fn new(tasks: Tasks) -> Self {
        Self { sets: vec![tasks] }
    }

    /// These occurrences and, for the tasks these do not have, `other`.
    pub(crate) fn join(&self, other: &Self) -> Self {
        Self {
            sets: [self.sets.as_slice(), &other.sets].concat(),
        }
    }
}

impl std::fmt::Debug for TaskOccurrences {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskOccurrences")
            .field("tasks", &self.sets)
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
            // An occurrence that waits for hours would run beside the next
            // ones, and `on_error` hears of the last attempt only.
            .outage_limit(Duration::ZERO)
            .misfire(JobMisfire::fire_now())
    }

    fn run(&self, ctx: JobCtx, (name, at, missed): Self::Payload) -> BoxFuture<'static, Result> {
        let found = self
            .sets
            .iter()
            .find_map(|tasks| Some((tasks.entry(&name)?, tasks.clone())));
        Box::pin(async move {
            let Some((entry, tasks)) = found else {
                // Another process, or a newer build of a rolling deploy,
                // may know it: the occurrence waits for one like a job of
                // an unregistered type.
                return Err(Error::from(Unregistered(format!("rda:task ({name})"))));
            };
            let _running = entry.control.count_run();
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
            let work = entry.handler.run(task_ctx.clone());
            let clock = ctx.jobs().store().clock();
            let outcome = super::runner::limited(work, entry.options.timeout, clock)
                .instrument(span.clone())
                .await;
            let Err(error) = outcome else { return Ok(()) };
            // Not failed for good: another attempt follows, the run was
            // interrupted and continues later, or a stop cut it short.
            let interrupted = error.downcast_ref::<Interrupted>().is_some();
            let gave_up = error.downcast_ref::<GiveUp>().is_some();
            let last = gave_up
                || already_done(&error)
                || (ctx.is_last_attempt() && !task_ctx.is_stopping());
            if interrupted || !last || tasks.error_handler(&entry.name).is_none() {
                return Err(error);
            }
            // The job settles by the error's type, so it keeps the error and
            // the handler gets its text.
            let told = Error::internal(error.to_string());
            tasks.report_error(told, task_ctx).instrument(span).await;
            Err(error)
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
        Trigger::Cron(cron) => cron
            .next_after(after)
            .map(rda_model::timestamp::Timestamp::to_wall),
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
    let mut pending = None;
    let mut adopted = false;
    while !stop.is_cancelled() {
        let look = async {
            if !adopted {
                adopted = adopt_schedule(&entry, &jobs).await?;
            }
            step(&entry, &jobs, &mut pending).await
        };
        let wait = match look.await {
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

/// `trigger` as saved with the task, to notice that it changed.
fn schedule_text(trigger: &Trigger) -> String {
    match trigger {
        Trigger::Every(period) => format!("every {}", period.as_millis()),
        Trigger::FixedDelay(delay) => format!("delay {}", delay.as_millis()),
        #[cfg(feature = "cron")]
        Trigger::Cron(cron) => format!("cron {} {}", cron.zone(), cron.pattern()),
    }
}

/// Starts counting from now when the task's schedule is not the one the
/// last occurrence was planned with: times the old schedule never had were
/// not missed. Returns whether that is settled; `false` while another
/// process is in the middle of an occurrence.
///
/// The schedule is saved beside the record, under `rda:task:{name}:schedule`,
/// so that versions which do not know it still read the record.
async fn adopt_schedule(entry: &Entry, jobs: &Jobs) -> Result<bool, StoreError> {
    let kv = jobs.store().kv();
    let schedule_key = format!("rda:task:{}:schedule", entry.name);
    let schedule = schedule_text(&entry.options.trigger);
    let saved = kv.get(&schedule_key).await?;
    if saved
        .as_ref()
        .is_some_and(|saved| saved.value == schedule.as_bytes())
    {
        return Ok(true);
    }
    // Without a saved schedule an older version ran the task, or none did:
    // take the schedule as unchanged.
    if saved.is_some() {
        let key = format!("rda:task:{}:last", entry.name);
        if let Some(stored) = kv.get(&key).await?
            && let Some(record) = Record::decode(&stored.value)
        {
            if !record.enqueued {
                return Ok(false);
            }
            let from_now = Record {
                last: kv.now().await?.as_unix_millis(),
                missed: 0,
                enqueued: true,
            };
            if put(kv, &key, from_now, Expect::Version(stored.version))
                .await?
                .is_none()
            {
                return Ok(false);
            }
            tracing::info!(
                task = %entry.name,
                schedule,
                "the cluster task's schedule changed; it counts from now"
            );
        }
    }
    kv.put(&schedule_key, schedule.into_bytes(), None, Expect::Any)
        .await?;
    Ok(true)
}

/// An occurrence that a scheduler claimed but whose job is not known to be
/// enqueued yet, as this process last saw it.
#[derive(Copy, Clone, Debug)]
struct Pending {
    /// The version of the record that holds the claim.
    version: u64,
    /// When this process first saw it.
    seen: Mono,
    /// Whether this process made the claim, and so may finish it at once.
    mine: bool,
    /// Whether the job is enqueued and only the record is behind.
    enqueued: bool,
}

/// Looks at the store once: enqueues the oldest due occurrence that the
/// misfire policy runs if this process wins it, and returns how long to
/// wait before looking again.
///
/// An occurrence passes through two writes: the claim (a compare-and-set
/// that picks one process) and, once its job is enqueued, the mark that it
/// is done. Nothing newer is claimed before that mark, so an occurrence
/// whose scheduler died in between, or whose enqueue failed, stays visible
/// until some process finishes it: the claiming process on its next look,
/// another one after [`PENDING_GRACE`].
async fn step(
    entry: &Entry,
    jobs: &Jobs,
    pending: &mut Option<Pending>,
) -> Result<Duration, StoreError> {
    let kv = jobs.store().kv();
    let clock = jobs.store().clock();
    let key = format!("rda:task:{}:last", entry.name);
    let trigger = &entry.options.trigger;
    let now = kv.now().await?;
    let until = |at: Wall| {
        next_after(trigger, at)
            .and_then(|next| next.checked_duration_since(now))
            .unwrap_or(POLL)
    };
    let fresh = Record {
        last: now.as_unix_millis(),
        missed: 0,
        enqueued: true,
    };
    let Some(stored) = kv.get(&key).await? else {
        // The first process ever: count from now, nothing is missed.
        put(kv, &key, fresh, Expect::Absent).await?;
        return Ok(until(now));
    };
    let Some(record) = Record::decode(&stored.value) else {
        tracing::warn!(task = %entry.name, key, "the cluster task's record cannot be read; starting from now");
        put(kv, &key, fresh, Expect::Version(stored.version)).await?;
        return Ok(until(now));
    };
    let last = Wall::from_unix_millis(record.last);
    if !record.enqueued {
        let seen = match *pending {
            Some(seen) if seen.version == stored.version => seen,
            _ => Pending {
                version: stored.version,
                seen: clock.mono(),
                mine: false,
                enqueued: false,
            },
        };
        *pending = Some(seen);
        if !seen.mine {
            let waited = clock.mono().saturating_duration_since(seen.seen);
            let left = PENDING_GRACE.saturating_sub(waited);
            if !left.is_zero() {
                // Its scheduler is likely still at it. The next occurrence
                // waits for it.
                let next = until(last).max(PENDING_POLL);
                return Ok(left.min(next));
            }
            // The process that claimed it stopped before finishing it:
            // take the claim over, so only one process does.
            let taken = put(kv, &key, record, Expect::Version(stored.version)).await?;
            let Some(version) = taken else {
                return Ok(Duration::ZERO);
            };
            *pending = Some(Pending {
                version,
                mine: true,
                ..seen
            });
        }
        settle(entry, jobs, &key, record, pending).await?;
        return Ok(Duration::ZERO);
    }
    *pending = None;
    if last
        .checked_duration_since(now)
        .is_some_and(|ahead| ahead >= CLOCK_SET_BACK)
    {
        // Scheduled by a clock that was wrong: waiting until its time has
        // passed again would leave the task silent.
        tracing::warn!(task = %entry.name, "the cluster task's record is ahead of the clock, which was set back; starting from now");
        put(kv, &key, fresh, Expect::Version(stored.version)).await?;
        return Ok(until(now));
    }
    let (times, count) = due(trigger, last, now);
    if count == 0 {
        return Ok(until(last.max(now)));
    }
    let newest = times[times.len() - 1];
    let plan = plan(entry.options.misfire, &times, count, now);
    let skipped = count - plan.iter().map(|(_, missed)| missed + 1).sum::<u64>();
    // One occurrence at a time: the record always names the one that is in
    // progress, and the later ones of the plan are still due after it.
    let (at, missed) = plan.first().copied().unwrap_or((newest, 0));
    let claimed = Record {
        last: at.as_unix_millis(),
        missed,
        enqueued: plan.is_empty(),
    };
    // The compare-and-set picks one process per occurrence.
    let Some(version) = put(kv, &key, claimed, Expect::Version(stored.version)).await? else {
        return Ok(Duration::ZERO);
    };
    if skipped > 0 {
        tracing::warn!(task = %entry.name, skipped, "cluster task occurrences were missed and skipped");
    }
    if plan.is_empty() {
        return Ok(until(newest.max(now)));
    }
    *pending = Some(Pending {
        version,
        seen: clock.mono(),
        mine: true,
        enqueued: false,
    });
    settle(entry, jobs, &key, claimed, pending).await?;
    if plan.len() > 1 {
        return Ok(Duration::ZERO);
    }
    Ok(until(newest.max(now)))
}

/// Finishes the occurrence this process claimed with `record`: enqueues its
/// job, unless that is done already, and marks the record. After an error
/// `pending` says where to go on.
async fn settle(
    entry: &Entry,
    jobs: &Jobs,
    key: &str,
    record: Record,
    pending: &mut Option<Pending>,
) -> Result<(), StoreError> {
    let Some(claim) = pending else {
        return Ok(());
    };
    if !claim.enqueued {
        let at = Wall::from_unix_millis(record.last);
        enqueue(entry, jobs, at, record.missed).await?;
        claim.enqueued = true;
    }
    let done = Record {
        enqueued: true,
        ..record
    };
    // Only over the claim itself: another process may have taken it over
    // and gone on to a later occurrence, which must not be undone.
    let expect = Expect::Version(claim.version);
    put(jobs.store().kv(), key, done, expect).await?;
    *pending = None;
    Ok(())
}

/// Writes `record` if `expect` holds and returns its version; `None` when
/// it did not hold.
async fn put(
    kv: &Arc<dyn Kv>,
    key: &str,
    record: Record,
    expect: Expect,
) -> Result<Option<u64>, StoreError> {
    match kv.put(key, record.encode(), None, expect).await {
        Ok(version) => Ok(Some(version)),
        Err(error) if error.is_conflict() => Ok(None),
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
    use rda_base::time::Clock as _;
    use rda_rt::test::TestClock;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn finishing_a_claim_does_not_undo_a_later_one() {
        let clock = TestClock::new(wall(1_800_000_000));
        let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
        let every = crate::tasks::TaskOptions::every(Duration::from_secs(1));
        let tasks = Tasks::new().add("quick", every, |_ctx: TaskCtx| async { Ok(()) });
        let jobs = Jobs::new(store.clone()).register(tasks.occurrences());
        let entry = tasks.entry("quick").unwrap();
        let record = |last, enqueued| Record {
            last,
            missed: 0,
            enqueued,
        };
        let kv = store.kv();
        let version = put(kv, "last", record(1000, false), Expect::Absent)
            .await
            .unwrap()
            .unwrap();
        // The enqueue took so long that another process finished this
        // occurrence and the next one.
        put(kv, "last", record(2000, true), Expect::Any)
            .await
            .unwrap();
        let mut pending = Some(Pending {
            version,
            seen: clock.mono(),
            mine: true,
            enqueued: false,
        });
        settle(&entry, &jobs, "last", record(1000, false), &mut pending)
            .await
            .unwrap();
        assert!(pending.is_none());
        let stored = kv.get("last").await.unwrap().unwrap();
        assert_eq!(Record::decode(&stored.value), Some(record(2000, true)));
    }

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

    #[test]
    fn records_of_the_released_version_are_read_and_written() {
        // What RDA 0.1.1 stored for a task's last occurrence. If this is
        // not read any more, a task misses or repeats a run at an update.
        const RELEASED: &[u8] = b"1767225600000 3 1";
        let record = Record {
            last: 1_767_225_600_000,
            missed: 3,
            enqueued: true,
        };
        assert_eq!(Record::decode(RELEASED), Some(record));
        assert_eq!(record.encode(), RELEASED);

        // The job of an occurrence, which waits in the queue meanwhile.
        const JOB: &[u8] = br#"["report",1767225600000,3]"#;
        assert_eq!(TaskOccurrences::NAME, "rda:task");
        let payload: <TaskOccurrences as JobHandler>::Payload =
            rda_model::json::from_slice(&mut JOB.to_vec()).unwrap();
        assert_eq!(payload, ("report".to_owned(), record.last, record.missed));
        assert_eq!(rda_model::json::to_vec(&payload).unwrap(), JOB);
    }
}
