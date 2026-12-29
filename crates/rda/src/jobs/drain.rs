//! [`Drain`]: runs the jobs that are due now, one at a time, and returns,
//! for platforms where no task stays up to run a [`Worker`].
//!
//! [`Worker`]: super::Worker

use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use rda_base::metrics::MetricsSink;
use rda_base::time::{Mono, Wall};
use rda_http::client::Http;
use rda_model::timestamp::Timestamp;
#[cfg(not(target_arch = "wasm32"))]
use rda_rt::tokio::Cancellation;
#[cfg(target_arch = "wasm32")]
use rda_rt::wasm::Cancellation;
use rda_store::queue::ClaimedJob;
use tracing::Instrument as _;

use super::settle::{self, Finished, Outcome, RECORD_RETRY, Start, Write};
use super::{JobCtx, Jobs, cap, random, span, store_time};
use crate::context::timestamp;
use crate::error::{Error, Result};
use crate::interaction::background::OwnTracker;
use crate::interaction::ctx::States;
use crate::sync::{Either, first};
use crate::unwind::CatchPanic;

/// What a claim needs on top of a job's timeout, for the time between the
/// claim and the start of the run and between its end and the result
/// being recorded.
const CLAIM_MARGIN: Duration = Duration::from_secs(30);

/// How long the tasks that jobs spawned get to stop once the time budget is
/// used up.
const SPAWNED_GRACE: Duration = Duration::from_secs(5);

/// How long dead jobs are kept by default ([`Drain::dead_retention`]).
const DEAD_RETENTION: Duration = Duration::from_secs(30 * 24 * 3600);

/// Runs the jobs of a [`Jobs`] that are due now, one after the other,
/// until none is left or a limit is reached, and tells when the next one
/// is due. Made with [`Jobs::drain`]; await [`run`](Self::run).
///
/// This is how jobs run where nothing stays up between events: a
/// Cloudflare Durable Object runs a drain from its alarm and sets the next
/// alarm to [`DrainReport::next_due`] (`rda::workers::JobQueue` does
/// this), and a serverless function or a scheduled task can do the same.
/// A long-running bot uses a [`Worker`](super::Worker) instead, which runs
/// jobs concurrently and sleeps until the next one.
///
/// # Semantics
///
/// The same as a worker's, decided by the same code: a job runs at least
/// once; a failed run is retried after its [backoff](super::Backoff) until
/// its attempts are used up, then moves to the dead set; [`GiveUp`],
/// payloads that do not parse and runs that never finished go to the dead
/// set too; [misfire](super::Misfire) policies expire late jobs; a job
/// saved by a newer payload version, or of a type that is not
/// registered, is put back for a minute without using an attempt, and a
/// job of an unregistered type moves to the dead set once it has waited
/// a day since a worker or drain first met it (that time is kept with
/// the job in the store, so it counts across drains and processes). Each
/// run is bounded by its [timeout](super::JobOptions::timeout), and its
/// claim lasts that long plus 30 seconds, so a drain that dies in the
/// middle (an evicted isolate) leaves the job to the next drain once the
/// claim lapses.
///
/// Jobs of every queue of the registered job types are run, in queue
/// order and by priority within a queue. A drain also deletes dead jobs
/// older than the [`dead_retention`](Self::dead_retention).
///
/// A queue with a [global limit](super::Jobs::global_limit) is held to it
/// together with the workers and drains of other processes: a drain that
/// finds every slot taken leaves the queue's jobs, and reports them as due
/// two seconds later.
///
/// [`GiveUp`]: super::GiveUp
#[must_use = "a drain does nothing until it is run"]
pub struct Drain {
    jobs: Jobs,
    http: Http,
    states: States,
    max_jobs: usize,
    time_budget: Duration,
    dead_retention: Duration,
}

/// What a [`Drain`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DrainReport {
    /// How many claimed jobs were handled: run, or settled without a run
    /// (expired, put back, or moved to the dead set).
    pub handled: usize,
    /// Whether the drain stopped at its [job](Drain::max_jobs) or
    /// [time](Drain::time_budget) limit while jobs were still due: run
    /// another drain soon.
    pub more: bool,
    /// When the next job becomes due (possibly in the past when
    /// [`more`](Self::more) is set), or `None` when the queues are empty.
    pub next_due: Option<Timestamp>,
}

impl std::fmt::Debug for Drain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Drain")
            .field("jobs", &self.jobs)
            .field("max_jobs", &self.max_jobs)
            .field("time_budget", &self.time_budget)
            .field("dead_retention", &self.dead_retention)
            .finish_non_exhaustive()
    }
}

impl Jobs {
    /// A [`Drain`] that runs the jobs due now and returns; the jobs reach
    /// Discord through `http` ([`JobCtx::http`]).
    pub fn drain(&self, http: Http) -> Drain {
        Drain {
            jobs: self.clone(),
            http,
            states: States::default(),
            max_jobs: 50,
            time_budget: Duration::from_secs(30),
            dead_retention: DEAD_RETENTION,
        }
    }
}

impl Drain {
    /// Adds `value` to the shared values jobs reach with
    /// [`JobCtx::state`], replacing an earlier value of the same type.
    pub fn state<T: rda_base::rt::MaybeSend + rda_base::rt::MaybeSync + 'static>(
        mut self,
        value: T,
    ) -> Self {
        self.states.insert(value);
        self
    }

    /// The most jobs one drain handles (default 50, at least 1). Bounds
    /// the work of one invocation where that is limited, such as the CPU
    /// time of a Workers alarm.
    pub fn max_jobs(mut self, jobs: usize) -> Self {
        self.max_jobs = jobs.max(1);
        self
    }

    /// How long a drain starts new jobs (default 30 seconds). A job that
    /// started in time runs to its end or its timeout.
    ///
    /// The budget is a duration of this invocation, so it is measured on
    /// the local monotonic clock (the [`Clock`] of the store), not on the
    /// store's clock that due times and claim lapses use: a difference
    /// between the two clocks does not change how long the drain runs, and
    /// a jump of the wall clock neither cuts the drain short nor makes it
    /// run on. On Cloudflare Workers the clock advances only across I/O,
    /// so this counts the time jobs spend waiting for Discord and the
    /// store, not the computation between.
    ///
    /// [`Clock`]: rda_base::time::Clock
    pub fn time_budget(mut self, budget: Duration) -> Self {
        self.time_budget = budget;
        self
    }

    /// How long dead jobs are kept before a drain deletes them (default
    /// 30 days).
    pub fn dead_retention(mut self, retention: Duration) -> Self {
        self.dead_retention = retention;
        self
    }

    /// Runs the due jobs; see [`Drain`].
    ///
    /// What the jobs started with [`JobCtx::spawn`] may go on until the
    /// [`time_budget`](Self::time_budget) is used up; then it is told to
    /// stop ([`JobCtx::cancelled`]) and gets 5 more seconds.
    ///
    /// # Errors
    ///
    /// A store error while claiming jobs or reading when the next one is
    /// due. Jobs handled before it are settled; the others stay due.
    /// Failures of single jobs are not errors: they are retried or moved
    /// to the dead set, and logged.
    pub async fn run(mut self) -> Result<DrainReport> {
        let clock = Arc::clone(self.jobs.store().clock());
        // A local duration: see `time_budget`.
        let deadline = clock.mono().saturating_add(self.time_budget);
        let spawned = OwnTracker::of(&mut self.states);
        let report = self.run_until(deadline).await;
        spawned.wait(&*clock, deadline).await;
        let deadline = clock.mono().saturating_add(SPAWNED_GRACE);
        spawned.shutdown(&*clock, deadline).await;
        report
    }

    /// Runs the due jobs, starting none after `deadline`.
    async fn run_until(&self, deadline: Mono) -> Result<DrainReport> {
        let store = self.jobs.store();
        let clock = Arc::clone(store.clock());
        let queues = Arc::clone(store.queues());
        let name = format!("rda-drain-{:016x}", random(clock.mono()));
        // Jobs may wait in queues that no registered job uses any more.
        if let Err(error) = self.jobs.recall_queues(true).await {
            tracing::warn!(%error, "could not read the names of the job queues");
        }
        let store_queues = self.jobs.store_queues(None);
        let mut handled = 0;
        let mut stopped = false;
        // One job per queue and pass, so a long backlog in one queue does
        // not hold up the due jobs of the others (a worker runs every
        // queue at the same time); a queue with nothing due drops out.
        let mut active: Vec<&String> = store_queues.iter().collect();
        // Queues whose global limit left no slot for this drain.
        let mut full: Vec<&String> = Vec::new();
        'passes: while !active.is_empty() {
            let mut index = 0;
            while index < active.len() {
                if handled >= self.max_jobs || clock.mono() >= deadline {
                    stopped = true;
                    break 'passes;
                }
                let mut slot = self.slot(super::queues::job_queue(active[index]), &name);
                if let Some(slot) = &mut slot {
                    let start = random(clock.mono());
                    slot.take(1, start, CLAIM_MARGIN)
                        .await
                        .map_err(Error::from)?;
                    if slot.held() == 0 {
                        full.push(active.remove(index));
                        continue;
                    }
                }
                let sent = clock.mono();
                let claimed = queues.claim(active[index], &name, 1, CLAIM_MARGIN).await;
                let claim = match claimed {
                    Ok(claimed) => claimed.into_iter().next(),
                    Err(error) => {
                        give_back(slot).await;
                        return Err(error.into());
                    }
                };
                let Some(claim) = claim else {
                    give_back(slot).await;
                    active.remove(index);
                    continue;
                };
                // Retry times are written on the store's clock.
                let store_time = &self.jobs.shared.store_time;
                store_time.observe_claim(&*clock, sent, &claim, CLAIM_MARGIN);
                handled += 1;
                self.handle(claim, slot.as_mut()).await;
                give_back(slot).await;
                index += 1;
            }
        }
        let before = self.jobs.store_now().saturating_sub(self.dead_retention);
        let mut next_due: Option<Wall> = None;
        for queue in &store_queues {
            if let Err(error) = queues.purge_dead(queue, before).await {
                tracing::warn!(%error, queue, "could not purge old dead jobs");
            }
            if let Some(mut due) = queues.next_due(queue).await.map_err(Error::from)? {
                if full.contains(&queue) {
                    due = due.max(self.jobs.store_now().saturating_add(cap::RETRY));
                }
                next_due = Some(next_due.map_or(due, |next| next.min(due)));
            }
        }
        let now = self.jobs.store_now();
        Ok(DrainReport {
            handled,
            more: stopped && next_due.is_some_and(|due| due <= now),
            next_due: next_due.map(timestamp),
        })
    }

    /// The slot a job of `queue` needs under the queue's global limit.
    fn slot(&self, queue: &str, owner: &str) -> Option<cap::Slots> {
        let limit = self.jobs.global_limit_of(queue)?;
        let store = self.jobs.store();
        let (leases, clock) = (Arc::clone(store.leases()), Arc::clone(store.clock()));
        Some(cap::Slots::new(leases, clock, queue, limit, owner))
    }

    /// The metrics sink of the REST client, else the one attached to the
    /// jobs ([`Jobs::attach_metrics`]).
    fn sink(&self) -> Option<&Arc<dyn MetricsSink>> {
        self.jobs.runner_sink(Some(&self.http))
    }

    /// Records `write` for `claim`, with a second try after a short wait
    /// when the store fails: a job whose result is lost runs again.
    async fn write(&self, claim: &ClaimedJob, write: &Write) {
        let store = self.jobs.store();
        for again in [false, true] {
            if again {
                store.clock().sleep(RECORD_RETRY).await;
            }
            let queues = &**store.queues();
            if settle::apply(&self.jobs, queues, self.sink(), claim, write, again).await {
                return;
            }
        }
    }

    /// Runs or settles one claimed job.
    async fn handle(&self, mut claim: ClaimedJob, slot: Option<&mut cap::Slots>) {
        let jobs = &self.jobs;
        let store = jobs.store();
        let clock = Arc::clone(store.clock());
        let queues = &**store.queues();
        let mut payload = claim.payload.clone();
        let claimed_at = store_time::claimed_at(&claim, CLAIM_MARGIN);
        let queue = super::queues::job_queue(&claim.queue);
        settle::observe_lag(self.sink(), queue, &claim, claimed_at);
        let ready = match settle::start(jobs, &claim, &mut payload, claimed_at) {
            Start::Run(ready) => ready,
            Start::Settle(write) => {
                return self.write(&claim, &write).await;
            }
            Start::Unknown(name) => {
                let write = settle::unknown(&claim, &name, claimed_at);
                return self.write(&claim, &write).await;
            }
        };
        let (name, options) = (ready.name, ready.options);
        // The claim (and the slot) was made for a short time before the
        // job's type was known; make it last the whole run.
        let whole_run = options.timeout.saturating_add(CLAIM_MARGIN);
        if let Some(slot) = slot {
            slot.renew(whole_run).await;
            if slot.held() == 0 {
                tracing::warn!(job = %claim.id, name, "lost the queue's slot before the job ran; it runs again when its claim lapses");
                return;
            }
        }
        match queues.heartbeat(&claim, whole_run).await {
            Ok(until) => claim.locked_until = until,
            Err(error) if error.is_conflict() => {
                tracing::debug!(job = %claim.id, name, "the job was cancelled before it ran");
                return;
            }
            Err(error) => {
                tracing::warn!(job = %claim.id, name, %error, "could not extend a job's claim; it runs again when the claim lapses");
                return;
            }
        }
        let (span, trace) = span::run_span(&claim, name, store.backend());
        let ctx = JobCtx::new(
            claim.clone(),
            Arc::new(AtomicU64::new(claim.claim)),
            name,
            options.max_attempts,
            ready.late_by,
            jobs.clone(),
            Cancellation::new(),
            self.http.clone(),
            self.states.clone(),
            #[cfg(not(target_arch = "wasm32"))]
            super::Pacer::new(
                Arc::clone(&clock),
                clock.mono().saturating_add(options.timeout),
            ),
        );
        let run = match ready.handler.start(ctx, ready.version, ready.body) {
            Ok(run) => run,
            Err(error) => {
                let write = span.in_scope(|| settle::undecodable(&claim, name, &error));
                span::record_write(&span, &write);
                return self.write(&claim, &write).await;
            }
        };
        let run = CatchPanic(Box::pin(trace.scope(run).instrument(span.clone())));
        let started = clock.mono();
        let mark = jobs.shared.runs.begin(claim.id);
        let outcome = match first(run, clock.sleep(options.timeout)).await {
            Either::Left(Ok(Ok(()))) => Outcome::Done,
            Either::Left(Ok(Err(error))) => Outcome::Failed(error),
            Either::Left(Err(panic)) => Outcome::Panicked(panic),
            Either::Right(()) => Outcome::TimedOut,
        };
        if mark.is_replaced() {
            let took = clock.mono().saturating_duration_since(started);
            return settle::replaced(jobs, self.sink(), &span, &claim, name, outcome, took);
        }
        let finished = Finished {
            claim: &claim,
            name,
            attempt: claim.attempt,
            options: &options,
            stopping: false,
            stop_signalled: false,
            adopted: false,
        };
        let write = span.in_scope(|| settle::finish(outcome, &finished, jobs.store_now()));
        span::record_write(&span, &write);
        let took = clock.mono().saturating_duration_since(started);
        settle::observe_run(self.sink(), name, claim.attempt, took, &write);
        self.write(&claim, &write).await;
    }
}

/// Gives the slot of a job that ended back to the other processes.
async fn give_back(slot: Option<cap::Slots>) {
    if let Some(mut slot) = slot {
        slot.trim(0).await;
    }
}
