use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, JumpKind, Wall, hours, mins, secs};
use rda_http::client::Priority;
use rda_model::timestamp::Timestamp;
use rda_rt::test::TestClock;
use rda_store::conformance::{FlakyLeases, LeaseAnswer, LeaseCall};
use tokio::sync::oneshot;

use super::*;
use crate::context::timestamp;
use crate::error::Error;
use crate::store::Store;

/// The first page of the dead jobs.
async fn dead_jobs(jobs: &Jobs) -> Vec<DeadJob> {
    let page = jobs.list_dead(&JobFilter::new()).await;
    page.unwrap().items
}

/// A REST client for runs that never reach Discord.
fn test_http() -> rda_http::client::Http {
    rda_http::client::Http::new(rda_model::secret::Token::new("token").unwrap())
}

const START: i64 = 1_800_000_000_000;

/// What a test job did: one entry per attempt, with how late it ran.
type Log = Arc<Mutex<Vec<(String, u32, Wall, Duration)>>>;

/// How a [`Probe`] attempt behaves.
#[derive(Clone, Copy)]
enum Act {
    Succeed,
    /// Fails on attempts before the given one.
    FailUntil(u32),
    /// Fails when it is the first run in the log, whatever its attempt.
    FailFirst,
    Panic,
    GiveUp,
    /// Runs this long (on the clock), stopping early when asked.
    Work(Duration, bool),
    /// Runs this long; when asked to stop, saves a checkpoint and returns
    /// `interrupted` (or `Ok` when the flag is false).
    Interruptible(Duration, bool),
    /// Tries to save a checkpoint over the size limit, notes the error and
    /// succeeds.
    BigCheckpoint,
}

struct Probe {
    clock: TestClock,
    log: Log,
    act: Act,
    options: JobOptions,
}

impl JobHandler for Probe {
    type Payload = String;
    const NAME: &'static str = "probe";

    fn options(&self) -> JobOptions {
        self.options
    }

    fn run(&self, ctx: JobCtx, payload: String) -> BoxFuture<'static, Result> {
        let (clock, log, act) = (self.clock.clone(), Arc::clone(&self.log), self.act);
        Box::pin(async move {
            let runs = {
                let mut log = log.lock().unwrap();
                log.push((payload, ctx.attempt(), clock.wall(), ctx.late_by()));
                log.len()
            };
            match act {
                Act::FailFirst if runs == 1 => Err(Error::internal("first run")),
                Act::FailFirst => Ok(()),
                Act::Succeed => Ok(()),
                Act::FailUntil(n) if ctx.attempt() < n => Err(Error::internal("not yet")),
                Act::FailUntil(_) => Ok(()),
                Act::Panic if ctx.attempt() == 1 => panic!("probe panics"),
                Act::Panic => Ok(()),
                Act::GiveUp => Err(GiveUp::new("no use").into()),
                Act::Work(time, listens) => {
                    tokio::select! {
                        () = clock.sleep(time) => Ok(()),
                        () = ctx.stopping(), if listens => Err(Error::internal("stopped")),
                    }
                }
                Act::Interruptible(time, interrupt) => {
                    tokio::select! {
                        () = clock.sleep(time) => Ok(()),
                        () = ctx.stopping() => {
                            ctx.checkpoint(&"halfway").await?;
                            if interrupt { Err(ctx.interrupted()) } else { Ok(()) }
                        }
                    }
                }
                Act::BigCheckpoint => {
                    let error = ctx.checkpoint(&"x".repeat(MAX_PAYLOAD)).await.unwrap_err();
                    let mut log = log.lock().unwrap();
                    log.push((error.to_string(), 0, clock.wall(), Duration::ZERO));
                    Ok(())
                }
            }
        })
    }
}

struct Setup {
    clock: TestClock,
    jobs: Jobs,
    log: Log,
}

fn setup(act: Act, options: JobOptions) -> Setup {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
    setup_on(store, clock, act, options)
}

/// Like [`setup`], with the queue role of the store wrapped in a
/// [`Faulty`] queue the test controls.
fn setup_faulty(act: Act, options: JobOptions) -> (Setup, Arc<Faulty>) {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
    let faulty = Arc::new(Faulty {
        inner: Arc::clone(store.queues()),
        clock: clock.clone(),
        heartbeat_delay: Mutex::new(Duration::ZERO),
        heartbeat_fails: std::sync::atomic::AtomicBool::new(false),
        heartbeat_hangs: std::sync::atomic::AtomicBool::new(false),
        claim_hangs: std::sync::atomic::AtomicBool::new(false),
        claim_fails: Mutex::new(None),
        complete_fails: std::sync::atomic::AtomicBool::new(false),
        completes_unanswered: std::sync::atomic::AtomicBool::new(false),
    });
    let store = store.with_queues(Arc::clone(&faulty) as Arc<dyn rda_store::QueueStore>);
    (setup_on(store, clock, act, options), faulty)
}

fn setup_on(store: Store, clock: TestClock, act: Act, options: JobOptions) -> Setup {
    let log = Log::default();
    let probe = Probe {
        clock: clock.clone(),
        log: Arc::clone(&log),
        act,
        options,
    };
    let jobs = Jobs::new(store).register(probe);
    Setup { clock, jobs, log }
}

/// A queue that passes every call to `inner`, except that heartbeats can
/// be made slow (on the clock), fail as if the store were unreachable, or
/// never answer, as over a stalled connection, that claims can hang or
/// fail, and that completing a job can fail before or after the store did
/// it.
struct Faulty {
    inner: Arc<dyn rda_store::QueueStore>,
    clock: TestClock,
    heartbeat_delay: Mutex<Duration>,
    heartbeat_fails: std::sync::atomic::AtomicBool,
    heartbeat_hangs: std::sync::atomic::AtomicBool,
    claim_hangs: std::sync::atomic::AtomicBool,
    claim_fails: Mutex<Option<rda_store::StoreErrorKind>>,
    complete_fails: std::sync::atomic::AtomicBool,
    completes_unanswered: std::sync::atomic::AtomicBool,
}

mod faulty {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use rda_base::rt::BoxFuture;
    use rda_base::time::{Clock, Wall};
    use rda_store::queue::{
        ClaimedJob, DeadJob, Enqueued, JobId, JobInfo, NewJob, QueueListener, Retry,
    };
    use rda_store::{QueueStore, StoreError};

    use super::Faulty;

    impl QueueStore for Faulty {
        fn enqueue<'a>(
            &'a self,
            queue: &'a str,
            job: NewJob,
        ) -> BoxFuture<'a, Result<Enqueued, StoreError>> {
            self.inner.enqueue(queue, job)
        }

        fn claim<'a>(
            &'a self,
            queue: &'a str,
            worker: &'a str,
            max: usize,
            visibility: Duration,
        ) -> BoxFuture<'a, Result<Vec<ClaimedJob>, StoreError>> {
            if self.claim_hangs.load(Ordering::Relaxed) {
                return Box::pin(std::future::pending());
            }
            if let Some(kind) = *self.claim_fails.lock().unwrap() {
                return Box::pin(async move { Err(StoreError::new(kind, "no claims today")) });
            }
            self.inner.claim(queue, worker, max, visibility)
        }

        fn heartbeat<'a>(
            &'a self,
            job: &'a ClaimedJob,
            visibility: Duration,
        ) -> BoxFuture<'a, Result<Wall, StoreError>> {
            Box::pin(async move {
                if self.heartbeat_hangs.load(Ordering::Relaxed) {
                    std::future::pending::<()>().await;
                }
                let delay = *self.heartbeat_delay.lock().unwrap();
                if !delay.is_zero() {
                    self.clock.sleep(delay).await;
                }
                if self.heartbeat_fails.load(Ordering::Relaxed) {
                    return Err(StoreError::unavailable("the store is unreachable"));
                }
                self.inner.heartbeat(job, visibility).await
            })
        }

        fn checkpoint<'a>(
            &'a self,
            job: &'a ClaimedJob,
            data: Vec<u8>,
        ) -> BoxFuture<'a, Result<(), StoreError>> {
            self.inner.checkpoint(job, data)
        }

        fn complete<'a>(&'a self, job: &'a ClaimedJob) -> BoxFuture<'a, Result<(), StoreError>> {
            Box::pin(async move {
                if self.complete_fails.load(Ordering::Relaxed) {
                    return Err(StoreError::unavailable("the store is unreachable"));
                }
                self.inner.complete(job).await?;
                if self.completes_unanswered.swap(false, Ordering::Relaxed) {
                    return Err(StoreError::unavailable("the connection broke"));
                }
                Ok(())
            })
        }

        fn release<'a>(
            &'a self,
            job: &'a ClaimedJob,
            retry: Retry,
        ) -> BoxFuture<'a, Result<(), StoreError>> {
            self.inner.release(job, retry)
        }

        fn remove<'a>(
            &'a self,
            queue: &'a str,
            id: JobId,
        ) -> BoxFuture<'a, Result<bool, StoreError>> {
            self.inner.remove(queue, id)
        }

        fn list<'a>(
            &'a self,
            queue: &'a str,
            limit: usize,
        ) -> BoxFuture<'a, Result<Vec<JobInfo>, StoreError>> {
            self.inner.list(queue, limit)
        }

        fn next_due<'a>(
            &'a self,
            queue: &'a str,
        ) -> BoxFuture<'a, Result<Option<Wall>, StoreError>> {
            self.inner.next_due(queue)
        }

        fn listen(&self, queue: &str) -> Option<QueueListener> {
            self.inner.listen(queue)
        }

        fn fail<'a>(
            &'a self,
            job: &'a ClaimedJob,
            retry: Retry,
            error: &'a str,
        ) -> BoxFuture<'a, Result<(), StoreError>> {
            self.inner.fail(job, retry, error)
        }

        fn bury<'a>(
            &'a self,
            job: &'a ClaimedJob,
            reason: &'a str,
            error: Option<&'a str>,
        ) -> BoxFuture<'a, Result<(), StoreError>> {
            self.inner.bury(job, reason, error)
        }

        fn dead<'a>(
            &'a self,
            queue: &'a str,
            limit: usize,
        ) -> BoxFuture<'a, Result<Vec<DeadJob>, StoreError>> {
            self.inner.dead(queue, limit)
        }
    }
}

fn fast() -> JobOptions {
    JobOptions::new().backoff(Backoff::exponential(secs(1), secs(60)).without_jitter())
}

/// Starts `worker`; send on the returned channel to stop it.
fn spawn(worker: Worker) -> (oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let (stop, stopped) = oneshot::channel::<()>();
    let handle = tokio::spawn(worker.run(async move {
        let _ = stopped.await;
    }));
    (stop, handle)
}

impl Setup {
    fn runs(&self) -> Vec<(u32, i64)> {
        let log = self.log.lock().unwrap();
        log.iter()
            .map(|(_, attempt, at, _)| (*attempt, (at.as_unix_millis() - START) / 1000))
            .collect()
    }

    async fn queued(&self) -> Vec<rda_store::queue::JobInfo> {
        self.jobs.store().queues().list(QUEUE, 10).await.unwrap()
    }
}

#[tokio::test(start_paused = true)]
async fn enqueued_jobs_run_and_complete() {
    let s = setup(Act::Succeed, fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    let id = s.jobs.enqueue_as::<Probe>("hi".into()).await.unwrap();
    assert!(matches!(id, Enqueued::Created(_)));
    s.clock.sleep(secs(1)).await;
    assert_eq!(s.log.lock().unwrap()[0].0, "hi");
    assert_eq!(s.runs(), [(1, 0)]);
    assert!(s.queued().await.is_empty());
}

/// Fails every run, and notes its nonces for two messages and whether it was
/// the last attempt.
struct AttemptProbe(Arc<Mutex<Vec<(String, String, bool)>>>);

impl JobHandler for AttemptProbe {
    type Payload = u32;
    const NAME: &'static str = "attempt-probe";

    fn options(&self) -> JobOptions {
        fast().max_attempts(3)
    }

    fn run(&self, ctx: JobCtx, _: u32) -> BoxFuture<'static, Result> {
        self.0.lock().unwrap().push((
            ctx.idempotency_nonce("first"),
            ctx.idempotency_nonce("second"),
            ctx.is_last_attempt(),
        ));
        Box::pin(async { Err(Error::internal("not this time")) })
    }
}

#[tokio::test(start_paused = true)]
async fn every_attempt_has_the_same_nonces_and_knows_the_last_one() {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let seen = Arc::<Mutex<Vec<_>>>::default();
    let jobs = Jobs::new(Store::in_memory_with_clock(Arc::new(clock.clone())))
        .register(AttemptProbe(Arc::clone(&seen)));
    let (_stop, _worker) = spawn(jobs.worker(test_http()));
    jobs.enqueue_as::<AttemptProbe>(1).await.unwrap();
    clock.sleep(secs(30)).await;
    jobs.enqueue_as::<AttemptProbe>(1).await.unwrap();
    clock.sleep(secs(30)).await;
    let seen = seen.lock().unwrap();
    let last: Vec<bool> = seen.iter().map(|(_, _, last)| *last).collect();
    assert_eq!(last, [false, false, true, false, false, true]);
    let nonces: Vec<_> = seen.iter().map(|(a, b, _)| (a, b)).collect();
    assert_eq!((nonces[0], nonces[0]), (nonces[1], nonces[2]));
    assert_ne!(nonces[0].0, nonces[0].1, "another message, another nonce");
    assert_ne!(nonces[0].0, nonces[3].0, "another job, another nonce");
}

/// Notes the default request priority its runs see.
struct PriorityProbe(Arc<Mutex<Vec<Option<Priority>>>>);

impl JobHandler for PriorityProbe {
    type Payload = ();
    const NAME: &'static str = "priority-probe";

    fn run(&self, _ctx: JobCtx, (): ()) -> BoxFuture<'static, Result> {
        let seen = Arc::clone(&self.0);
        Box::pin(async move {
            seen.lock().unwrap().push(Priority::current());
            Ok(())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn jobs_send_at_background_priority_by_default() {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let seen = Arc::default();
    let jobs = Jobs::new(Store::in_memory_with_clock(Arc::new(clock.clone())))
        .register(PriorityProbe(Arc::clone(&seen)));
    let (_stop, _worker) = spawn(jobs.worker(test_http()));
    jobs.enqueue_as::<PriorityProbe>(()).await.unwrap();
    clock.sleep(secs(1)).await;
    assert_eq!(*seen.lock().unwrap(), [Some(Priority::Background)]);
}

#[tokio::test(start_paused = true)]
async fn delayed_jobs_wait_for_their_time() {
    let s = setup(Act::Succeed, fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    let at = Wall::from_unix_millis(START + 120_000);
    s.jobs
        .enqueue_as::<Probe>("later".into())
        .after(secs(60))
        .await
        .unwrap();
    s.jobs
        .enqueue_as::<Probe>("at".into())
        .at(at)
        .await
        .unwrap();
    s.clock.sleep(secs(59)).await;
    assert!(s.runs().is_empty());
    s.clock.sleep(secs(90)).await;
    assert_eq!(s.runs(), [(1, 60), (1, 120)]);
}

#[tokio::test(start_paused = true)]
async fn a_forward_clock_jump_fires_due_timers_at_once() {
    let s = setup(Act::Succeed, fast());
    // A long poll interval: only the jump can wake the worker early.
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()).poll_interval(hours(2)));
    s.jobs
        .enqueue_as::<Probe>("timer".into())
        .after(mins(30))
        .await
        .unwrap();
    s.clock.sleep(secs(1)).await;
    // The machine sleeps for an hour: wall time moves, the worker's
    // monotonic sleep (29 more minutes) does not.
    s.clock.suspend(hours(1));
    s.clock.sleep(secs(1)).await;
    let log = s.log.lock().unwrap();
    assert_eq!(log.len(), 1, "the overdue timer fired right after the jump");
    assert!(log[0].3 > mins(30), "it knows it is late: {:?}", log[0].3);
}

#[tokio::test(start_paused = true)]
async fn a_job_enqueued_by_another_process_wakes_the_worker() {
    let s = setup(Act::Succeed, fast());
    // A long poll interval: only the store's signal can wake the worker.
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()).poll_interval(hours(2)));
    s.clock.sleep(secs(1)).await;
    // Another process: a `Jobs` of its own on the same store.
    let other = Jobs::new(s.jobs.store().clone()).register(Probe {
        clock: s.clock.clone(),
        log: Arc::clone(&s.log),
        act: Act::Succeed,
        options: fast(),
    });
    other.enqueue_as::<Probe>("elsewhere".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    assert_eq!(s.runs(), [(1, 1)]);
}

#[tokio::test(start_paused = true)]
async fn failures_retry_with_backoff_then_succeed() {
    let s = setup(Act::FailUntil(4), fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(30)).await;
    // Waits of 1, 2 and 4 seconds after the failed attempts.
    assert_eq!(s.runs(), [(1, 0), (2, 1), (3, 3), (4, 7)]);
    assert!(s.queued().await.is_empty());
    let counters = s.jobs.counters();
    assert_eq!(
        (counters.claimed, counters.retried, counters.done),
        (4, 3, 1)
    );
}

#[tokio::test(start_paused = true)]
async fn jobs_move_to_the_dead_set_after_their_last_attempt() {
    let s = setup(Act::FailUntil(u32::MAX), fast().max_attempts(3));
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    let id = s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap().id();
    s.clock.sleep(secs(120)).await;
    assert_eq!(s.runs(), [(1, 0), (2, 1), (3, 3)]);
    assert!(s.queued().await.is_empty());
    let dead = dead_jobs(&s.jobs).await;
    assert_eq!(dead.len(), 1);
    let job = &dead[0];
    assert_eq!((job.id, job.attempt), (id, 3));
    assert_eq!(job.name.as_deref(), Some("probe"));
    assert_eq!(job.payload_as::<String>().unwrap(), "x");
    assert_eq!(job.reason, DeadReason::AttemptsExhausted);
    let errors: Vec<_> = job.errors.iter().map(|e| e.attempt).collect();
    assert_eq!(errors, [1, 2, 3], "every failed attempt is recorded");
    assert!(job.errors[0].message.contains("not yet"));
    assert_eq!(job.died_at.as_unix_millis(), START + 3000);
}

#[tokio::test(start_paused = true)]
async fn give_up_ends_a_job_without_retrying() {
    let s = setup(Act::GiveUp, fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(60)).await;
    assert_eq!(s.runs(), [(1, 0)]);
    assert!(s.queued().await.is_empty());
    let dead = dead_jobs(&s.jobs).await;
    assert_eq!(dead[0].reason, DeadReason::GaveUp);
    assert!(dead[0].errors[0].message.contains("no use"));
}

#[tokio::test(start_paused = true)]
async fn higher_priorities_run_first() {
    let s = setup(Act::Succeed, fast().priority(JobPriority::Low));
    for (payload, priority) in [
        ("low", None),
        ("bulk", Some(JobPriority::Bulk)),
        ("high", Some(JobPriority::High)),
        ("normal", Some(JobPriority::Normal)),
    ] {
        let mut schedule = s.jobs.enqueue_as::<Probe>(payload.into());
        if let Some(priority) = priority {
            schedule = schedule.priority(priority);
        }
        schedule.await.unwrap();
    }
    let queued: Vec<_> = s.queued().await.iter().map(|j| j.priority).collect();
    assert_eq!(queued[0], JobPriority::Low, "the job type's priority");
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()).concurrency(1));
    s.clock.sleep(secs(1)).await;
    let names: Vec<String> = s.log.lock().unwrap().iter().map(|e| e.0.clone()).collect();
    assert_eq!(names, ["high", "normal", "low", "bulk"]);
}

#[tokio::test(start_paused = true)]
async fn late_jobs_run_and_know_how_late_they_are() {
    let s = setup(Act::Succeed, fast());
    s.jobs
        .enqueue_as::<Probe>("x".into())
        .after(secs(10))
        .await
        .unwrap();
    s.clock.sleep(secs(7200)).await;
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.clock.sleep(secs(1)).await;
    let log = s.log.lock().unwrap();
    assert_eq!(log.len(), 1, "fire_now runs a job however late");
    assert_eq!(log[0].3, secs(7190));
}

#[tokio::test(start_paused = true)]
async fn misfire_policies_expire_jobs_that_are_too_late() {
    let cases = [
        (Misfire::skip(), secs(30), true),
        (Misfire::skip(), secs(120), false),
        (Misfire::skip_after(secs(300)), secs(120), true),
        (Misfire::fire_within(secs(60)), secs(30), true),
        (Misfire::fire_within(secs(60)), secs(120), false),
    ];
    for (misfire, late, runs) in cases {
        let s = setup(Act::Succeed, fast().misfire(misfire));
        s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
        s.clock.sleep(late).await;
        let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
        s.clock.sleep(secs(1)).await;
        assert_eq!(
            s.log.lock().unwrap().len(),
            usize::from(runs),
            "{misfire:?} {late:?}"
        );
        assert!(s.queued().await.is_empty(), "the job is done or expired");
        assert!(dead_jobs(&s.jobs).await.is_empty(), "expired is not dead");
        let counters = s.jobs.counters();
        assert_eq!(
            (counters.done, counters.expired),
            (u64::from(runs), u64::from(!runs))
        );
    }
}

/// Like [`setup`], with a memory store whose clock reads `store_ahead`
/// later than the worker's (earlier when negative), as a networked store
/// with a clock of its own may.
fn setup_skewed(act: Act, options: JobOptions, store_ahead: i64) -> Setup {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let store_clock = TestClock::new(Wall::from_unix_millis(START + store_ahead));
    let memory = rda_store::Memory::new(Arc::new(store_clock));
    let store = Store::new(memory, Arc::new(clock.clone()));
    setup_on(store, clock, act, options)
}

#[tokio::test(start_paused = true)]
async fn lateness_is_measured_on_the_stores_clock() {
    // The worker's clock is two minutes ahead of the store's, or behind
    // it: a job claimed as soon as it is due is not late either way.
    for store_ahead in [-120_000, 120_000] {
        let s = setup_skewed(Act::Succeed, fast().misfire(Misfire::skip()), store_ahead);
        let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
        s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
        s.clock.sleep(secs(1)).await;
        let log = s.log.lock().unwrap();
        assert_eq!(log.len(), 1, "the job ran ({store_ahead} ms)");
        assert!(log[0].3 < secs(1), "late by {:?}", log[0].3);
        assert_eq!(s.jobs.counters().expired, 0);
    }
}

#[tokio::test(start_paused = true)]
async fn retries_wait_their_backoff_on_the_stores_clock() {
    for store_ahead in [-120_000, 120_000] {
        let s = setup_skewed(Act::FailUntil(2), fast(), store_ahead);
        let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
        s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
        s.clock.sleep(secs(5)).await;
        assert_eq!(s.runs(), [(1, 0), (2, 1)], "{store_ahead} ms");
    }
}

#[tokio::test(start_paused = true)]
async fn delayed_jobs_are_due_by_the_stores_clock() {
    let s = setup_skewed(Act::Succeed, fast(), -120_000);
    s.jobs
        .enqueue_as::<Probe>("later".into())
        .after(secs(60))
        .await
        .unwrap();
    let queued = s.queued().await;
    assert_eq!(
        queued[0].state,
        rda_store::queue::JobState::waiting(Wall::from_unix_millis(START - 120_000 + 60_000))
    );
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.clock.sleep(secs(59)).await;
    assert!(s.runs().is_empty());
    s.clock.sleep(secs(2)).await;
    assert_eq!(s.runs(), [(1, 60)]);
}

#[test]
fn misfire_policies_compare_lateness() {
    assert!(!Misfire::default().expires(secs(1_000_000)));
    assert!(Misfire::fire_within(secs(5)).expires(secs(6)));
    assert!(!Misfire::fire_within(secs(5)).expires(secs(5)));
    assert!(Misfire::skip().expires(Misfire::THRESHOLD + secs(1)));
    assert!(!Misfire::skip().expires(Misfire::THRESHOLD));
}

#[tokio::test(start_paused = true)]
async fn dead_jobs_can_be_retried_deleted_and_expire() {
    let s = setup(Act::FailFirst, fast().max_attempts(1));
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()).dead_retention(secs(7200)));
    let id = s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap().id();
    s.clock.sleep(secs(10)).await;
    assert_eq!(dead_jobs(&s.jobs).await.len(), 1);

    // Retried, it runs at once with fresh attempts and succeeds.
    let retried = s.jobs.retry_dead(id).await.unwrap();
    assert_eq!(retried, Some(Enqueued::Created(id)));
    s.clock.sleep(secs(1)).await;
    assert_eq!(s.runs(), [(1, 0), (1, 10)]);
    assert!(dead_jobs(&s.jobs).await.is_empty());
    assert!(s.queued().await.is_empty());
    assert_eq!(s.jobs.retry_dead(id).await.unwrap(), None);

    // Deleted.
    s.log.lock().unwrap().clear();
    let id = s.jobs.enqueue_as::<Probe>("y".into()).await.unwrap().id();
    s.clock.sleep(secs(1)).await;
    assert!(s.jobs.delete_dead(id).await.unwrap());
    assert!(!s.jobs.delete_dead(id).await.unwrap());

    // Kept for the retention, then purged by the worker.
    s.log.lock().unwrap().clear();
    s.jobs.enqueue_as::<Probe>("z".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    assert_eq!(dead_jobs(&s.jobs).await.len(), 1);
    s.clock.sleep(secs(2 * 3600)).await;
    assert_eq!(dead_jobs(&s.jobs).await.len(), 1, "kept for the retention");
    s.clock.sleep(secs(2 * 3600)).await;
    assert!(dead_jobs(&s.jobs).await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn jobs_that_cannot_be_read_move_to_the_dead_set() {
    let s = setup(Act::Succeed, fast());
    let queues = s.jobs.store().queues();
    queues
        .enqueue(QUEUE, NewJob::new(b"garbage".to_vec()))
        .await
        .unwrap();
    let bad = envelope::encode("probe", 1, None, b"{not json");
    queues.enqueue(QUEUE, NewJob::new(bad)).await.unwrap();
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.clock.sleep(secs(1)).await;
    assert!(s.runs().is_empty());
    let dead = dead_jobs(&s.jobs).await;
    assert_eq!(dead.len(), 2);
    assert!(dead.iter().all(|job| job.reason == DeadReason::Undecodable));
    assert_eq!(
        (dead[0].name.as_deref(), &*dead[0].payload),
        (None, &b"garbage"[..])
    );
    assert_eq!(dead[1].name.as_deref(), Some("probe"));
    assert!(dead[1].errors[0].message.contains("does not parse"));
}

#[tokio::test(start_paused = true)]
async fn a_panicking_job_is_retried_and_the_worker_survives() {
    let s = setup(Act::Panic, fast());
    let (_stop, worker) = spawn(s.jobs.worker(test_http()));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(10)).await;
    assert_eq!(s.runs(), [(1, 0), (2, 1)]);
    assert!(!worker.is_finished());
}

/// A job that panics before it returns its future.
struct Hasty;

impl JobHandler for Hasty {
    type Payload = ();
    const NAME: &'static str = "hasty";

    fn options(&self) -> JobOptions {
        fast()
    }

    fn run(&self, _ctx: JobCtx, (): ()) -> BoxFuture<'static, Result> {
        panic!("no such setting")
    }
}

#[tokio::test(start_paused = true)]
async fn a_job_that_panics_when_it_is_called_does_not_end_the_worker() {
    let Setup { clock, jobs, log } = setup(Act::Succeed, fast());
    let jobs = jobs.register(Hasty);
    let (_stop, worker) = spawn(jobs.worker(test_http()));
    jobs.enqueue_as::<Hasty>(()).await.unwrap();
    clock.sleep(secs(1)).await;
    jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    clock.sleep(secs(10)).await;
    assert!(!worker.is_finished());
    assert_eq!(log.lock().unwrap().len(), 1, "other jobs still run");
    assert!(jobs.counters().retried >= 1);
}

#[tokio::test(start_paused = true)]
async fn the_error_of_a_panicking_job_says_what_the_panic_said() {
    let s = setup(Act::Panic, fast());
    let (stop, worker) = spawn(s.jobs.worker(test_http()));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(Duration::from_millis(500)).await;
    stop.send(()).unwrap();
    worker.await.unwrap();
    s.clock.sleep(secs(10)).await;
    let queues = Arc::clone(s.jobs.store().queues());
    let claimed = queues.claim(QUEUE, "test", 1, secs(30)).await.unwrap();
    let error = claimed[0].last_error.as_ref().expect("the error is kept");
    assert!(
        error.message.contains("panicked: probe panics"),
        "{error:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_job_over_its_timeout_counts_as_failed() {
    let options = fast().timeout(secs(5)).max_attempts(2);
    let s = setup(Act::Work(secs(60), false), options);
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(30)).await;
    // Second attempt 5 s (timeout) + 1 s (backoff) after the first.
    assert_eq!(s.runs(), [(1, 0), (2, 6)]);
    assert!(s.queued().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn unique_keys_deduplicate_until_the_job_is_done() {
    let s = setup(Act::Succeed, fast());
    let first = s
        .jobs
        .enqueue_as::<Probe>("a".into())
        .unique("k")
        .after(secs(10))
        .await
        .unwrap();
    let second = s
        .jobs
        .enqueue_as::<Probe>("b".into())
        .unique("k")
        .await
        .unwrap();
    assert_eq!(second, Enqueued::Existing(first.id()));
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.clock.sleep(secs(20)).await;
    assert_eq!(s.log.lock().unwrap().len(), 1);
    let third = s
        .jobs
        .enqueue_as::<Probe>("c".into())
        .unique("k")
        .await
        .unwrap();
    assert!(matches!(third, Enqueued::Created(id) if id != first.id()));
}

#[tokio::test(start_paused = true)]
async fn a_replaced_job_runs_once_with_the_last_payload_and_time() {
    let s = setup(Act::Succeed, fast());
    let enqueue = |text: &str, after| {
        s.jobs
            .enqueue_as::<Probe>(text.into())
            .after(secs(after))
            .replace("k")
    };
    let first = enqueue("a", 10).await.unwrap();
    assert!(matches!(first, Enqueued::Created(_)));
    let second = enqueue("b", 30).await.unwrap();
    assert!(
        matches!(second, Enqueued::Replaced { id, old, .. } if old == first.id() && id != old),
        "{second:?}"
    );
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.clock.sleep(secs(20)).await;
    assert_eq!(s.runs(), []);
    enqueue("c", 40).await.unwrap();
    s.clock.sleep(secs(30)).await;
    assert_eq!(s.runs(), []);
    s.clock.sleep(secs(30)).await;
    assert_eq!(s.runs(), [(1, 60)]);
    assert!(s.queued().await.is_empty());
}

/// Runs for a while, puts its next run in its own place, and works on.
struct Chain {
    clock: TestClock,
    ended: Arc<Mutex<Vec<String>>>,
    fails: bool,
}

impl JobHandler for Chain {
    type Payload = u32;
    const NAME: &'static str = "chain";

    fn run(&self, ctx: JobCtx, turn: u32) -> BoxFuture<'static, Result> {
        let (clock, ended, fails) = (self.clock.clone(), Arc::clone(&self.ended), self.fails);
        Box::pin(async move {
            clock.sleep(secs(1)).await;
            if turn < 2 {
                let next = ctx.jobs().enqueue_as::<Chain>(turn + 1);
                let next = next.after(secs(200)).replace("chain").await?;
                assert!(matches!(next, Enqueued::Replaced { old, .. } if old == ctx.id()));
            }
            // Longer than the claim lasts.
            clock.sleep(secs(100)).await;
            ended.lock().unwrap().push(format!("{turn}"));
            if fails {
                return Err(Error::internal("failed after all"));
            }
            Ok(())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_run_that_replaces_its_own_job_works_to_its_end() {
    for fails in [false, true] {
        let clock = TestClock::new(Wall::from_unix_millis(START));
        let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
        let ended = Arc::default();
        let chain = Chain {
            clock: clock.clone(),
            ended: Arc::clone(&ended),
            fails,
        };
        let jobs = Jobs::new(store).register(chain);
        let (_stop, _worker) = spawn(jobs.worker(test_http()).visibility(secs(9)));
        let first = jobs.enqueue_as::<Chain>(1).replace("chain");
        first.await.unwrap();
        clock.sleep(secs(150)).await;
        assert_eq!(*ended.lock().unwrap(), ["1"], "it was not stopped");
        let counters = jobs.counters();
        if fails {
            assert_eq!((counters.done, counters.lost), (0, 1));
        } else {
            assert_eq!((counters.done, counters.lost), (1, 0));
        }
        clock.sleep(secs(200)).await;
        let runs = ended.lock().unwrap().clone();
        assert_eq!(runs[..2], ["1", "2"], "the next run came, and once");
        assert_eq!(runs.len(), 2);
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_job_is_stopped_while_it_runs() {
    let s = setup(Act::Work(secs(100), false), fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()).visibility(secs(9)));
    let job = s.jobs.enqueue_as::<Probe>("x".into()).unique("k");
    job.await.unwrap();
    s.clock.sleep(secs(1)).await;
    assert!(s.jobs.cancel_unique::<Probe>("k").await.unwrap());
    s.clock.sleep(secs(4)).await;
    assert_eq!(s.jobs.counters().lost, 1);
    s.clock.sleep(secs(200)).await;
    assert_eq!(s.runs().len(), 1, "it does not run again");
    assert_eq!(s.jobs.counters().done, 0);
}

#[tokio::test(start_paused = true)]
async fn a_job_is_replaced_in_the_queue_it_was_put_in_before() {
    let s = setup(Act::Succeed, fast());
    let guild = rda_model::id::GuildId::new(7 << 22).unwrap();
    let jobs = s.jobs.clone().shard_affine();
    let mut last = None;
    // The guild is on shard 1 of 2, and on shard 3 of 4.
    for shards in [2, 4] {
        jobs.set_shard_total(shards);
        let job = jobs.enqueue_as::<Probe>(format!("{shards} shards"));
        let job = job.guild(guild).after(secs(10)).replace("k").await.unwrap();
        if let Some(before) = last.replace(job.id()) {
            assert!(matches!(job, Enqueued::Replaced { old, .. } if old == before));
        }
    }
    assert_eq!(jobs.stats().await.unwrap().scheduled, 1);
    assert!(jobs.cancel_unique::<Probe>("k").await.unwrap());
    assert_eq!(jobs.stats().await.unwrap().scheduled, 0);
}

#[tokio::test(start_paused = true)]
async fn a_job_is_cancelled_by_its_key() {
    let s = setup(Act::Succeed, fast());
    for key in ["a", "b"] {
        let job = s.jobs.enqueue_as::<Probe>(key.into());
        job.unique(key).after(secs(10)).await.unwrap();
    }
    assert!(!s.jobs.cancel_unique::<Probe>("c").await.unwrap());
    assert!(s.jobs.cancel_unique::<Probe>("a").await.unwrap());
    assert!(!s.jobs.cancel_unique::<Probe>("a").await.unwrap());
    let left = s.queued().await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].unique_key.as_deref(), Some("probe:b"));
    assert_eq!(s.jobs.counters().cancelled, 1);
}

#[tokio::test(start_paused = true)]
async fn a_job_is_cancelled_by_its_payload() {
    let s = setup(Act::Succeed, fast().unique_args());
    for payload in ["a", "b"] {
        let job = s.jobs.enqueue_as::<Probe>(payload.into());
        job.after(secs(10)).await.unwrap();
    }
    let cancel = async |payload: &str| {
        let payload = payload.to_owned();
        s.jobs.cancel_unique_args::<Probe>(&payload).await.unwrap()
    };
    assert!(cancel("a").await && !cancel("a").await && !cancel("c").await);
    assert_eq!(s.queued().await.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_lapsed_claim_is_picked_up_again() {
    let s = setup(Act::Succeed, fast());
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    // A worker that claims the job and dies.
    let queues = s.jobs.store().queues();
    let claimed = queues.claim(QUEUE, "dead", 1, secs(10)).await.unwrap();
    assert_eq!(claimed.len(), 1);
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()).poll_interval(secs(60)));
    s.clock.sleep(secs(9)).await;
    assert!(s.runs().is_empty());
    s.clock.sleep(secs(5)).await;
    assert_eq!(s.runs(), [(2, 10)]);
}

#[tokio::test(start_paused = true)]
async fn heartbeats_keep_a_long_job_claimed() {
    let s = setup(Act::Work(secs(100), false), fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()).visibility(secs(9)));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(150)).await;
    assert_eq!(s.runs(), [(1, 0)]);
    assert!(s.queued().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_job_whose_claim_cannot_be_renewed_is_stopped_before_it_lapses() {
    let (s, faulty) = setup_faulty(Act::Work(secs(100), false), fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()).visibility(secs(9)));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    // The store stops answering renewals; the claim lapses at 9 s.
    faulty
        .heartbeat_fails
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.clock.sleep(secs(4)).await;
    assert_eq!(s.jobs.counters().lost, 0, "one failed renewal is tolerated");
    // The renewal at 6 s fails too: 6 s without one is past 3/5 of the
    // visibility, so the run stops before its claim lapses.
    s.clock.sleep(secs(2)).await;
    assert_eq!(s.jobs.counters().lost, 1, "the run was stopped");
    // Once the claim lapsed the job is claimed again and starts as a new
    // run, as it would on another worker; the first one no longer runs.
    s.clock.sleep(secs(3)).await;
    let runs = s.runs();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_eq!(runs[1].0, 2, "{runs:?}");
}

#[tokio::test(start_paused = true)]
async fn a_result_the_store_failed_to_record_is_recorded_later() {
    use std::sync::atomic::Ordering::Relaxed;
    // For less, and for longer than the claim lasts.
    for down in [secs(3), secs(60)] {
        let (s, faulty) = setup_faulty(Act::Succeed, fast());
        let (_stop, _worker) = spawn(s.jobs.worker(test_http()).visibility(secs(9)));
        faulty.complete_fails.store(true, Relaxed);
        s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
        s.clock.sleep(down).await;
        assert_eq!(s.jobs.counters().done, 0);
        faulty.complete_fails.store(false, Relaxed);
        s.clock.sleep(secs(60)).await;
        assert_eq!(s.runs(), [(1, 0)], "not again after {down:?}");
        assert!(s.queued().await.is_empty());
        let counters = s.jobs.counters();
        assert_eq!((counters.done, counters.lost), (1, 0));
    }
}

#[tokio::test(start_paused = true)]
async fn a_result_recorded_without_an_answer_counts_once() {
    let (s, faulty) = setup_faulty(Act::Succeed, fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    faulty
        .completes_unanswered
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(5)).await;
    assert_eq!(s.runs(), [(1, 0)]);
    let counters = s.jobs.counters();
    assert_eq!((counters.done, counters.lost), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn a_result_is_recorded_when_the_worker_stops() {
    use std::sync::atomic::Ordering::Relaxed;
    let (s, faulty) = setup_faulty(Act::Succeed, fast());
    let (stop, worker) = spawn(s.jobs.worker(test_http()));
    faulty.complete_fails.store(true, Relaxed);
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(Duration::from_millis(500)).await;
    assert_eq!(s.runs(), [(1, 0)]);
    faulty.complete_fails.store(false, Relaxed);
    stop.send(()).unwrap();
    worker.await.unwrap();
    assert!(s.queued().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_job_whose_renewal_hangs_is_stopped_at_the_fence() {
    let (s, faulty) = setup_faulty(Act::Work(secs(100), false), fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()).visibility(secs(9)));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    // From now on the store never answers a renewal; the first one is
    // sent at 3 s and the claim, made at 0 s, lapses at 9 s.
    faulty
        .heartbeat_hangs
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.clock.sleep(secs(4)).await;
    assert_eq!(s.jobs.counters().lost, 0, "the fence is at 5.4 s");
    // The hanging renewal is given up at 3/5 of the visibility, so the run
    // stops before its claim lapses instead of waiting for the store.
    s.clock.sleep(secs(1)).await;
    assert_eq!(s.jobs.counters().lost, 1, "stopped at the fence");
}

#[tokio::test(start_paused = true)]
async fn a_suspend_uses_up_the_claim_of_a_job() {
    let (s, faulty) = setup_faulty(Act::Work(secs(100), false), fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()).visibility(secs(9)));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    faulty
        .heartbeat_fails
        .store(true, std::sync::atomic::Ordering::Relaxed);
    // The timers stood still, the claim did not: 7 of its 9 s are over, and
    // the renewal tried at once fails.
    s.clock.suspend(secs(6));
    s.clock.sleep(Duration::from_millis(10)).await;
    assert_eq!(s.jobs.counters().lost, 1, "past the fence at 5.4 s");
}

#[tokio::test(start_paused = true)]
async fn a_suspend_during_a_hanging_renewal_counts() {
    let (s, faulty) = setup_faulty(Act::Work(secs(100), false), fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()).visibility(secs(9)));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    faulty
        .heartbeat_hangs
        .store(true, std::sync::atomic::Ordering::Relaxed);
    // The renewal sent at 3 s never answers.
    s.clock.sleep(secs(3)).await;
    assert_eq!(s.jobs.counters().lost, 0, "the fence is at 5.4 s");
    s.clock.suspend(secs(2));
    s.clock.sleep(Duration::from_millis(10)).await;
    assert_eq!(s.jobs.counters().lost, 1, "stopped at the fence");
}

#[tokio::test(start_paused = true)]
async fn a_claim_that_hangs_does_not_stop_renewals_or_the_shutdown() {
    let (s, faulty) = setup_faulty(Act::Work(secs(20), false), fast());
    let (stop, worker) = spawn(s.jobs.worker(test_http()).visibility(secs(9)));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    // The store stops answering claims while the job runs, which holds the
    // worker's loop in the call for the next job.
    faulty
        .claim_hangs
        .store(true, std::sync::atomic::Ordering::Relaxed);
    s.jobs.enqueue_as::<Probe>("y".into()).await.unwrap();
    s.clock.sleep(secs(18)).await;
    assert_eq!(s.jobs.counters().lost, 0, "the claim was renewed meanwhile");
    s.clock.sleep(secs(4)).await;
    assert_eq!(s.jobs.counters().done, 1, "the job finished");
    stop.send(()).unwrap();
    tokio::time::timeout(secs(10), worker)
        .await
        .expect("the worker stops")
        .unwrap();
    assert_eq!(s.runs().len(), 1);
}

/// Notes the level of each warning and error.
#[cfg(any(feature = "framework", feature = "telemetry"))]
#[derive(Default)]
struct Levels(Arc<Mutex<Vec<tracing::Level>>>);

#[cfg(any(feature = "framework", feature = "telemetry"))]
impl tracing::Subscriber for Levels {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        self.0.lock().unwrap().push(*event.metadata().level());
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[cfg(any(feature = "framework", feature = "telemetry"))]
#[test]
fn a_worker_whose_claims_are_refused_logs_errors_and_goes_on() {
    use rda_store::StoreErrorKind;

    for (kind, level) in [
        (StoreErrorKind::Unavailable, tracing::Level::WARN),
        (StoreErrorKind::Invalid, tracing::Level::ERROR),
    ] {
        let levels = Levels::default();
        let logged = Arc::clone(&levels.0);
        crate::test_logs::with_default(levels, || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .start_paused(true)
                .build()
                .unwrap();
            runtime.block_on(async {
                let (s, faulty) = setup_faulty(Act::Succeed, fast());
                *faulty.claim_fails.lock().unwrap() = Some(kind);
                let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
                s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
                s.clock.sleep(secs(5)).await;
                assert!(s.runs().is_empty());
                *faulty.claim_fails.lock().unwrap() = None;
                s.clock.sleep(secs(60)).await;
                assert_eq!(s.runs().len(), 1, "the job runs once claims work");
            });
        });
        let logged = logged.lock().unwrap();
        assert!(!logged.is_empty(), "{kind:?}");
        assert!(logged.iter().all(|seen| *seen == level), "{logged:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn an_error_at_shutdown_is_kept_without_using_an_attempt() {
    let s = setup(Act::Work(secs(60), true), fast());
    let (stop, worker) = spawn(s.jobs.worker(test_http()));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    stop.send(()).unwrap();
    worker.await.unwrap();
    assert_eq!(s.queued().await[0].attempt, 0);
    let queues = Arc::clone(s.jobs.store().queues());
    let claimed = queues.claim(QUEUE, "test", 1, secs(30)).await.unwrap();
    let error = claimed[0].last_error.as_ref().expect("the error is kept");
    assert!(error.message.contains("stopped"), "{error:?}");
}

#[tokio::test(start_paused = true)]
async fn shutdown_waits_for_running_jobs() {
    let s = setup(Act::Work(secs(3), false), fast());
    let (stop, worker) = spawn(s.jobs.worker(test_http()));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    stop.send(()).unwrap();
    worker.await.unwrap();
    assert_eq!(s.clock.wall().as_unix_millis() - START, 3000);
    assert!(s.queued().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn shutdown_puts_back_unfinished_jobs_without_using_an_attempt() {
    for listens in [false, true] {
        let s = setup(Act::Work(secs(60), listens), fast());
        let (stop, worker) = spawn(s.jobs.worker(test_http()).shutdown_grace(secs(5)));
        s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
        s.clock.sleep(secs(1)).await;
        stop.send(()).unwrap();
        worker.await.unwrap();
        let queued = s.queued().await;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].attempt, 0, "the attempt was refunded");
        assert!(matches!(
            queued[0].state,
            rda_store::queue::JobState::Waiting { .. }
        ));
    }
}

#[tokio::test(start_paused = true)]
async fn a_job_that_finishes_while_the_shutdown_grace_runs_out_is_done() {
    let (s, faulty) = setup_faulty(Act::Work(secs(5), false), fast());
    let worker = s
        .jobs
        .worker(test_http())
        .visibility(secs(12))
        .shutdown_grace(secs(5));
    let (stop, worker) = spawn(worker);
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(Duration::from_millis(500)).await;
    // Renewals now take two seconds: the job finishes (at 5 s) while the
    // worker waits for the one sent at 4.5 s (answered at 6.5 s, before
    // the fence at 7.2 s), and the grace (until 5.5 s) runs out meanwhile.
    *faulty.heartbeat_delay.lock().unwrap() = secs(2);
    stop.send(()).unwrap();
    worker.await.unwrap();
    assert_eq!(s.runs(), [(1, 0)]);
    assert!(
        s.queued().await.is_empty(),
        "the finished job was not put back"
    );
    assert_eq!(s.jobs.counters().done, 1);
}

#[tokio::test(start_paused = true)]
async fn a_job_claimed_again_while_it_runs_is_not_started_twice() {
    let s = setup(Act::Work(secs(30), false), fast());
    let (_stop, _worker) = spawn(
        s.jobs
            .worker(test_http())
            .visibility(secs(9))
            .concurrency(4),
    );
    s.jobs.enqueue_as::<Probe>("long".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    // The wall clock jumps past the claim, and a new job wakes the worker
    // before its next heartbeat: its claim returns the running job too.
    s.clock.jump_wall(JumpKind::Forward, secs(60));
    s.jobs.enqueue_as::<Probe>("short".into()).await.unwrap();
    s.clock.sleep(secs(60)).await;
    let names: Vec<String> = s.log.lock().unwrap().iter().map(|e| e.0.clone()).collect();
    assert_eq!(
        names,
        ["long", "short"],
        "the running job was not started again"
    );
    // The run finished under the adopted claim, so the job completed.
    assert!(s.queued().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_job_whose_runs_never_finished_uses_up_its_attempts() {
    let s = setup(Act::Succeed, fast().max_attempts(2));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    // Two runs that took their process down: claimed, never settled.
    let queues = s.jobs.store().queues();
    for _ in 0..2 {
        assert_eq!(
            queues
                .claim(QUEUE, "crashed", 1, secs(10))
                .await
                .unwrap()
                .len(),
            1
        );
        s.clock.sleep(secs(11)).await;
    }
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.clock.sleep(secs(5)).await;
    assert!(s.runs().is_empty(), "a third attempt did not run");
    assert!(s.queued().await.is_empty(), "the job left the queue");
    let dead = dead_jobs(&s.jobs).await;
    assert_eq!(
        (dead[0].attempt, &dead[0].reason),
        (3, &DeadReason::AttemptsExhausted)
    );
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_job_is_put_back_with_its_checkpoint() {
    let s = setup(Act::Interruptible(secs(60), true), fast());
    let (stop, worker) = spawn(s.jobs.worker(test_http()));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    stop.send(()).unwrap();
    worker.await.unwrap();
    let queued = s.queued().await;
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].attempt, 0, "the attempt was refunded");
    let claimed = s
        .jobs
        .store()
        .queues()
        .claim(QUEUE, "next", 1, secs(10))
        .await
        .unwrap();
    assert_eq!(claimed[0].checkpoint.as_deref(), Some(&br#""halfway""#[..]));
}

#[tokio::test(start_paused = true)]
async fn a_job_that_returns_ok_at_shutdown_is_done() {
    let s = setup(Act::Interruptible(secs(60), false), fast());
    let (stop, worker) = spawn(s.jobs.worker(test_http()));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    stop.send(()).unwrap();
    worker.await.unwrap();
    assert!(s.queued().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn oversized_checkpoints_are_refused() {
    let s = setup(Act::BigCheckpoint, fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    let log = s.log.lock().unwrap();
    assert!(log[1].0.contains("allowed"), "{}", log[1].0);
}

#[tokio::test(start_paused = true)]
async fn the_worker_purges_expired_store_entries() {
    use rda_store::{Expect, Kv, Memory};

    let clock = TestClock::new(Wall::from_unix_millis(START));
    let memory = Memory::new(Arc::new(clock.clone()));
    let jobs = Jobs::new(Store::new(memory.clone(), Arc::new(clock.clone())));
    memory
        .put("old", b"x".to_vec(), Some(secs(60)), Expect::Any)
        .await
        .unwrap();
    let (_stop, _worker) = spawn(jobs.worker(test_http()));
    clock.sleep(secs(3601)).await;
    assert_eq!(
        memory.purge_expired().await.unwrap(),
        0,
        "the worker purged it already"
    );
}

#[tokio::test(start_paused = true)]
async fn cancelled_jobs_do_not_run() {
    let s = setup(Act::Succeed, fast());
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    let id = s
        .jobs
        .enqueue_as::<Probe>("x".into())
        .after(secs(10))
        .await
        .unwrap();
    assert!(s.jobs.cancel(id.id()).await.unwrap());
    s.clock.sleep(secs(20)).await;
    assert!(s.runs().is_empty());
}

#[tokio::test(start_paused = true)]
async fn unregistered_jobs_cannot_be_enqueued() {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let jobs = Jobs::new(Store::in_memory_with_clock(Arc::new(clock)));
    let error = jobs.enqueue_as::<Probe>("x".into()).await.unwrap_err();
    assert!(error.to_string().contains("not registered"), "{error}");
}

#[tokio::test(start_paused = true)]
async fn enqueues_are_counted_per_job_name_in_an_attached_sink() {
    let s = setup(Act::Succeed, fast());
    let registry = Arc::new(rda_base::metrics::Registry::new());
    assert!(s.jobs.attach_metrics(registry.clone()));
    assert!(
        !s.jobs.attach_metrics(registry.clone()),
        "only the first sink is attached"
    );
    let name = rda_base::metrics::JOBS_ENQUEUED_TOTAL;
    s.jobs
        .enqueue_as::<Probe>("a".into())
        .unique("k")
        .await
        .unwrap();
    // Returns the existing job: nothing new was saved.
    s.jobs
        .enqueue_as::<Probe>("a".into())
        .unique("k")
        .await
        .unwrap();
    s.jobs
        .clone()
        .enqueue_as::<Probe>("b".into())
        .await
        .unwrap();
    assert_eq!(registry.value(name, &[Probe::NAME]), Some(2.0));
    assert_eq!(s.jobs.counters().enqueued, 2);
}

#[tokio::test(start_paused = true)]
async fn runs_record_their_duration_lag_and_attempts() {
    use rda_base::metrics::{JOB_ATTEMPTS, JOB_DURATION_SECONDS, JOB_SCHEDULE_LAG_SECONDS};

    let s = setup(Act::Work(secs(3), false), fast());
    let registry = Arc::new(rda_base::metrics::Registry::new());
    assert!(s.jobs.attach_metrics(registry.clone()));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    // Due now, claimed 10 seconds later.
    s.clock.sleep(secs(10)).await;
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.clock.sleep(secs(5)).await;
    assert_eq!(s.jobs.counters().done, 1);
    assert_eq!(registry.value(JOB_DURATION_SECONDS, &["probe"]), Some(1.0));
    assert_eq!(
        registry.value(JOB_SCHEDULE_LAG_SECONDS, &[DEFAULT_QUEUE]),
        Some(1.0)
    );
    assert_eq!(registry.value(JOB_ATTEMPTS, &["probe"]), Some(1.0));
    let text = registry.render();
    for line in [
        "rda_job_duration_seconds_sum{kind=\"probe\"} 3\n",
        "rda_job_schedule_lag_seconds_sum{queue=\"default\"} 10\n",
        "rda_job_attempts_sum{kind=\"probe\"} 1\n",
    ] {
        assert!(text.contains(line), "{line} missing from\n{text}");
    }
}

#[tokio::test(start_paused = true)]
async fn attempts_are_observed_once_when_a_job_ends() {
    let s = setup(Act::FailUntil(3), fast());
    let registry = Arc::new(rda_base::metrics::Registry::new());
    assert!(s.jobs.attach_metrics(registry.clone()));
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(30)).await;
    assert_eq!(s.runs().len(), 3);
    let durations = rda_base::metrics::JOB_DURATION_SECONDS;
    assert_eq!(registry.value(durations, &["probe"]), Some(3.0));
    let attempts = rda_base::metrics::JOB_ATTEMPTS;
    assert_eq!(registry.value(attempts, &["probe"]), Some(1.0));
    assert!(
        registry
            .render()
            .contains("rda_job_attempts_sum{kind=\"probe\"} 3\n")
    );
}

#[test]
fn envelopes_round_trip() {
    let mut bytes = envelope::encode("remind", 1, None, br#"{"a":1}"#);
    assert_eq!(bytes, br#"{"k":"remind","v":1,"a":{"a":1}}"#);
    let (name, version, payload) = envelope::decode(&mut bytes).unwrap();
    assert_eq!(
        (name.as_str(), version, &*payload),
        ("remind", 1, &br#"{"a":1}"#[..])
    );
    let mut newer = br#"{"k":"x","v":12,"a":1}"#.to_vec();
    assert_eq!(envelope::decode(&mut newer).map(|(_, v, _)| v), Some(12));
    assert!(envelope::decode(&mut br#"{"k":"x","v":0,"a":1}"#.to_vec()).is_none());
    assert!(envelope::decode(&mut b"garbage".to_vec()).is_none());
    assert_eq!(envelope::partition(&bytes), None);

    let mut partitioned = envelope::encode("remind", 2, Some(81_384_788_765_712_384), b"[1]");
    assert_eq!(
        partitioned,
        br#"{"k":"remind","v":2,"p":81384788765712384,"a":[1]}"#
    );
    assert_eq!(
        envelope::partition(&partitioned),
        Some(81_384_788_765_712_384)
    );
    let (name, version, payload) = envelope::decode(&mut partitioned).unwrap();
    assert_eq!(
        (name.as_str(), version, &*payload),
        ("remind", 2, &b"[1]"[..])
    );
    assert!(envelope::decode(&mut br#"{"k":"x","v":1,"p":,"a":1}"#.to_vec()).is_none());
    assert!(
        envelope::decode(&mut br#"{"k":"x","v":1,"p":99999999999999999999,"a":1}"#.to_vec())
            .is_none()
    );
}

#[tokio::test(start_paused = true)]
async fn jobs_of_an_unknown_type_move_to_the_dead_set_after_a_day() {
    let s = setup(Act::Succeed, fast());
    let unknown = envelope::encode("retired", 1, None, b"1");
    let queues = s.jobs.store().queues();
    queues.enqueue(QUEUE, NewJob::new(unknown)).await.unwrap();
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.clock.sleep(secs(23 * 3600)).await;
    let queued = s.queued().await;
    assert_eq!(queued.len(), 1, "put back while another worker may know it");
    assert_eq!(queued[0].attempt, 0);
    assert!(dead_jobs(&s.jobs).await.is_empty());
    s.clock.sleep(secs(3600 + 120)).await;
    let dead = dead_jobs(&s.jobs).await;
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].reason, DeadReason::UnknownKind);
    assert_eq!(dead[0].name.as_deref(), Some("retired"));
}

#[tokio::test(start_paused = true)]
async fn the_day_of_an_unknown_job_counts_across_worker_restarts() {
    let s = setup(Act::Succeed, fast());
    let unknown = envelope::encode("retired", 1, None, b"1");
    let queues = s.jobs.store().queues();
    queues.enqueue(QUEUE, NewJob::new(unknown)).await.unwrap();
    let (stop, worker) = spawn(s.jobs.worker(test_http()));
    s.clock.sleep(secs(12 * 3600)).await;
    stop.send(()).unwrap();
    worker.await.unwrap();
    let queued = s.queued().await;
    assert_eq!(queued.len(), 1);
    let notes: Vec<_> = queued[0].errors.iter().map(|e| e.at).collect();
    assert_eq!(
        notes,
        [Wall::from_unix_millis(START)],
        "the first sighting is noted once"
    );

    // A new worker (a restart) moves it after the rest of the day.
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()));
    s.clock.sleep(secs(11 * 3600)).await;
    assert!(dead_jobs(&s.jobs).await.is_empty());
    s.clock.sleep(secs(3600 + 120)).await;
    let dead = dead_jobs(&s.jobs).await;
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].reason, DeadReason::UnknownKind);
}

#[tokio::test(start_paused = true)]
async fn drains_move_unknown_jobs_to_the_dead_set_after_a_day() {
    let s = setup(Act::Succeed, fast());
    let unknown = envelope::encode("retired", 1, None, b"1");
    let queues = s.jobs.store().queues();
    queues.enqueue(QUEUE, NewJob::new(unknown)).await.unwrap();
    for _ in 0..24 {
        s.jobs.drain(test_http()).run().await.unwrap();
        assert!(dead_jobs(&s.jobs).await.is_empty());
        s.clock.sleep(secs(3600)).await;
    }
    let report = s.jobs.drain(test_http()).run().await.unwrap();
    assert_eq!(report.handled, 1);
    assert_eq!(report.next_due, None, "the queue is empty");
    let dead = dead_jobs(&s.jobs).await;
    assert_eq!(dead.len(), 1);
    assert_eq!(dead[0].reason, DeadReason::UnknownKind);

    // Put back by hand while still unknown, it gets a new day.
    s.jobs.retry_dead(dead[0].id).await.unwrap();
    s.jobs.drain(test_http()).run().await.unwrap();
    assert_eq!(s.queued().await.len(), 1);
    assert!(dead_jobs(&s.jobs).await.is_empty());
}

#[test]
fn backoff_doubles_up_to_the_cap() {
    let backoff = Backoff::exponential(secs(5), secs(60));
    let ceilings: Vec<_> = (1..=6).map(|n| backoff.ceiling(n).as_secs()).collect();
    assert_eq!(ceilings, [5, 10, 20, 40, 60, 60]);
    assert_eq!(backoff.ceiling(u32::MAX), secs(60));
    for random in [0, 7, u64::MAX] {
        assert!(backoff.delay(3, random) <= secs(20));
    }
    assert_eq!(backoff.without_jitter().delay(3, 7), secs(20));
    assert_eq!(backoff.without_jitter_if(true), backoff.without_jitter());
    assert_eq!(backoff.without_jitter().without_jitter_if(false), backoff);
}

#[test]
fn job_names_are_checked() {
    assert!(valid_name("remind"));
    assert!(valid_name("ticket:close-v2.1"));
    assert!(!valid_name(""));
    assert!(!valid_name("with space"));
    assert!(!valid_name(r#"quote""#));
    assert!(!valid_name(&"x".repeat(65)));
}

/// A second job type, for filtering by name.
struct Other;

impl JobHandler for Other {
    type Payload = u32;
    const NAME: &'static str = "other";

    fn run(&self, _ctx: JobCtx, _payload: u32) -> BoxFuture<'static, Result> {
        Box::pin(async { Ok(()) })
    }
}

/// Every ID of the pages of `filter`, following `next`.
async fn all_pages(jobs: &Jobs, mut filter: JobFilter) -> Vec<JobId> {
    let mut ids = Vec::new();
    loop {
        let page = jobs.list(&filter).await.unwrap();
        assert!(page.items.len() <= 2, "a page keeps to its limit");
        ids.extend(page.items.iter().map(|job| job.id));
        let Some(next) = page.next else { break ids };
        filter = filter.after(next);
    }
}

#[tokio::test(start_paused = true)]
async fn jobs_are_listed_by_name_and_state_and_counted() {
    let s = setup(Act::Succeed, fast());
    let jobs = s.jobs.clone().register(Other);
    let mut ids = Vec::new();
    for text in ["a", "b", "c"] {
        ids.push(jobs.enqueue_as::<Probe>(text.into()).await.unwrap().id());
    }
    let later = jobs.enqueue_as::<Probe>("later".into()).after(secs(60));
    ids.push(later.await.unwrap().id());
    for n in [1, 2] {
        ids.push(jobs.enqueue(Other, n).await.unwrap().id());
    }

    let everything = jobs.list(&JobFilter::new()).await.unwrap();
    assert_eq!(everything.items.len(), 6);
    assert_eq!(everything.next, None);
    assert_eq!(all_pages(&jobs, JobFilter::new().limit(2)).await, ids);
    let probes = all_pages(&jobs, JobFilter::new().name("probe").limit(2)).await;
    assert_eq!(probes, ids[..4]);

    let scheduled = JobFilter::new().name("probe").state(JobState::Scheduled);
    let scheduled = jobs.list(&scheduled).await.unwrap().items;
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0].payload_as::<String>().unwrap(), "later");
    assert_eq!(scheduled[0].name.as_deref(), Some("probe"));
    assert_eq!(scheduled[0].due_at.as_unix_millis(), START + 60_000);
    let other = jobs.list(&JobFilter::new().name("other")).await.unwrap();
    assert_eq!(other.items[1].payload_as::<u32>().unwrap(), 2);

    s.clock.advance(secs(5)).await;
    let stats = jobs.stats().await.unwrap();
    assert_eq!(
        (stats.scheduled, stats.due, stats.running, stats.dead),
        (1, 5, 0, 0)
    );
    assert_eq!(stats.oldest_due_lag, Some(secs(5)));
    assert_eq!(jobs.counters().enqueued, 6);
    assert!(jobs.cancel(ids[0]).await.unwrap());
    assert_eq!(s.jobs.counters().cancelled, 1, "clones share the counters");
}

#[tokio::test(start_paused = true)]
async fn dead_jobs_page_and_are_retried_together() {
    let s = setup(Act::GiveUp, fast());
    let (stop, worker) = spawn(s.jobs.worker(test_http()));
    for text in ["a", "b", "c"] {
        s.jobs.enqueue_as::<Probe>(text.into()).await.unwrap();
    }
    s.clock.sleep(secs(5)).await;
    stop.send(()).unwrap();
    worker.await.unwrap();

    let first = s.jobs.list_dead(&JobFilter::new().limit(2)).await.unwrap();
    assert_eq!(first.items.len(), 2);
    let next = first.next.expect("a full page has a next one");
    let rest = JobFilter::new().limit(2).after(next);
    let rest = s.jobs.list_dead(&rest).await.unwrap();
    assert_eq!(rest.items.len(), 1);
    assert_eq!(rest.next, None);
    assert_eq!(rest.items[0].payload_as::<String>().unwrap(), "c");
    assert_eq!(s.jobs.stats().await.unwrap().dead, 3);
    let counters = s.jobs.counters();
    assert_eq!(
        (counters.enqueued, counters.claimed, counters.dead),
        (3, 3, 3)
    );

    assert_eq!(
        s.jobs
            .retry_all_dead(&JobFilter::new().name("other"))
            .await
            .unwrap(),
        0
    );
    let later = timestamp(s.clock.wall().saturating_add(secs(1)));
    assert_eq!(
        s.jobs
            .retry_all_dead(&JobFilter::new().died_since(later))
            .await
            .unwrap(),
        0,
        "none died since"
    );
    let probes = JobFilter::new()
        .name("probe")
        .died_since(Timestamp::from_unix_millis(START).unwrap());
    assert_eq!(s.jobs.retry_all_dead(&probes).await.unwrap(), 3);
    assert!(dead_jobs(&s.jobs).await.is_empty());
    let due = JobFilter::new().state(JobState::Due);
    let due = s.jobs.list(&due).await.unwrap().items;
    assert_eq!(due.len(), 3);
    assert!(
        due.iter()
            .all(|job| job.attempt == 0 && job.errors.len() == 1)
    );
}

/// Probes in two queues: `probe` in the default queue, `mail` in "mail".
fn two_queues(s: &Setup) -> Jobs {
    struct Mail(Log, TestClock);
    impl JobHandler for Mail {
        type Payload = String;
        const NAME: &'static str = "mail";
        fn options(&self) -> JobOptions {
            JobOptions::new().queue("mail")
        }
        fn run(&self, ctx: JobCtx, payload: String) -> BoxFuture<'static, Result> {
            let (log, clock) = (Arc::clone(&self.0), self.1.clone());
            Box::pin(async move {
                let entry = (payload, ctx.attempt(), clock.wall(), ctx.late_by());
                log.lock().unwrap().push(entry);
                Ok(())
            })
        }
    }
    s.jobs
        .clone()
        .register(Mail(Arc::clone(&s.log), s.clock.clone()))
}

#[tokio::test(start_paused = true)]
async fn jobs_in_a_queue_nobody_uses_any_more_are_found() {
    let s = setup(Act::Succeed, fast());
    let old = two_queues(&s);
    old.recall_queues(true).await.unwrap();
    let mail = old.enqueue_by_name("mail", "letter").await;

    // The next build moved the job to another queue.
    let new = Jobs::new(s.jobs.store().clone()).register(Probe {
        clock: s.clock.clone(),
        log: Arc::clone(&s.log),
        act: Act::Succeed,
        options: fast(),
    });
    let listed = |jobs: &Jobs| {
        let jobs = jobs.clone();
        async move { jobs.list(&JobFilter::new()).await.unwrap().items.len() }
    };
    assert_eq!(listed(&new).await, 0, "not known yet");
    new.recall_queues(true).await.unwrap();
    assert_eq!(new.queue_names(), ["default"]);
    assert_eq!(new.retired_queues(), ["mail"]);
    assert_eq!(new.abandoned(), [("mail".to_owned(), None)]);
    assert_eq!(
        new.leftover("mail", None).await.unwrap(),
        Leftover::Attended
    );
    s.clock.advance(secs(61)).await;
    let unattended = Leftover::Unattended {
        jobs: 1,
        known: false,
    };
    assert_eq!(new.leftover("mail", None).await.unwrap(), unattended);
    assert_eq!(listed(&new).await, 1);
    assert!(new.cancel(mail).await.unwrap());

    // The old build never sees its own queues as retired.
    old.recall_queues(true).await.unwrap();
    assert!(old.retired_queues().is_empty());
}

#[tokio::test(start_paused = true)]
async fn shard_parts_are_looked_at_after_shard_affinity_is_gone() {
    let s = setup(Act::Succeed, fast());
    let affine = s.jobs.clone().shard_affine();
    affine.set_shard_total(2);
    affine.recall_shard_parts().await.unwrap();
    s.jobs.recall_queues(true).await.unwrap();
    let parts: Vec<Option<u32>> = s
        .jobs
        .abandoned()
        .into_iter()
        .map(|(_, part)| part)
        .collect();
    assert_eq!(parts, [Some(0), Some(1)]);
}

/// [`Probe`] under a new name.
struct Renamed(Probe);

impl JobHandler for Renamed {
    type Payload = String;
    const NAME: &'static str = "renamed";
    const FORMER_NAMES: &'static [&'static str] = &["older", "probe"];

    fn options(&self) -> JobOptions {
        self.0.options
    }

    fn run(&self, ctx: JobCtx, payload: String) -> BoxFuture<'static, Result> {
        self.0.run(ctx, payload)
    }
}

#[tokio::test(start_paused = true)]
async fn jobs_saved_under_a_former_name_run_as_the_renamed_job() {
    let s = setup(Act::Succeed, fast());
    s.jobs.enqueue_as::<Probe>("old".into()).await.unwrap();
    let probe = || Probe {
        clock: s.clock.clone(),
        log: Arc::clone(&s.log),
        act: Act::Succeed,
        options: fast(),
    };
    let jobs = Jobs::new(s.jobs.store().clone()).register(Renamed(probe()));
    jobs.enqueue_as::<Renamed>("new".into()).await.unwrap();
    let (_stop, _worker) = spawn(jobs.worker(test_http()));
    s.clock.sleep(secs(1)).await;
    let mut ran: Vec<String> = s.log.lock().unwrap().iter().map(|e| e.0.clone()).collect();
    ran.sort_unstable();
    assert_eq!(ran, ["new", "old"]);

    // Both cannot be registered: the old jobs would have two owners.
    for first in [true, false] {
        let base = Jobs::new(s.jobs.store().clone());
        let (one, two) = (probe(), Renamed(probe()));
        let twice = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            if first {
                base.register(one).register(two)
            } else {
                base.register(two).register(one)
            }
        }));
        assert!(twice.is_err());
    }
}

/// Counts in its checkpoint, saved as a `T`.
struct Counting<T>(Log, std::marker::PhantomData<fn() -> T>);

impl<T> JobHandler for Counting<T>
where
    T: rda_model::json::Serialize
        + rda_model::json::DeserializeOwned
        + Default
        + Send
        + Sync
        + 'static,
{
    type Payload = String;
    const NAME: &'static str = "counting";

    fn options(&self) -> JobOptions {
        fast().max_attempts(1)
    }

    fn run(&self, ctx: JobCtx, payload: String) -> BoxFuture<'static, Result> {
        let log = Arc::clone(&self.0);
        Box::pin(async move {
            let saved = ctx.saved::<T>()?;
            ctx.checkpoint(&T::default()).await?;
            let now = ctx.jobs().store().clock().wall();
            let from = if saved.is_some() { "saved" } else { "start" };
            log.lock()
                .unwrap()
                .push((from.to_owned(), 0, now, Duration::ZERO));
            if payload == "fail" && saved.is_none() {
                return Err(Error::internal("stopped half-way"));
            }
            Ok(())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_job_with_an_unreadable_checkpoint_can_start_over() {
    let s = setup(Act::Succeed, fast());
    let store = s.jobs.store().clone();
    let old = Jobs::new(store.clone()).register(Counting::<String>(
        Arc::clone(&s.log),
        std::marker::PhantomData,
    ));
    let id = old
        .enqueue_as::<Counting<String>>("fail".into())
        .await
        .unwrap()
        .id();
    {
        let (stop, worker) = spawn(old.worker(test_http()));
        s.clock.sleep(secs(1)).await;
        stop.send(()).unwrap();
        worker.await.unwrap();
    }
    assert_eq!(dead_jobs(&old).await.len(), 1);

    let new = Jobs::new(store).register(Counting::<Vec<u32>>(
        Arc::clone(&s.log),
        std::marker::PhantomData,
    ));
    let (_stop, _worker) = spawn(new.worker(test_http()));
    new.retry_dead(id).await.unwrap();
    s.clock.sleep(secs(1)).await;
    let dead = dead_jobs(&new).await;
    let error = &dead[0].errors.last().unwrap().message;
    assert!(
        error.contains("the checkpoint of job `counting`") && error.contains("restart_dead"),
        "{error}"
    );

    s.log.lock().unwrap().clear();
    assert_eq!(
        new.restart_dead(id).await.unwrap(),
        Some(Enqueued::Created(id))
    );
    s.clock.sleep(secs(1)).await;
    let ran: Vec<String> = s.log.lock().unwrap().iter().map(|e| e.0.clone()).collect();
    assert_eq!(ran, ["start"]);
    assert!(new.delete_dead(id).await.unwrap());
    assert_eq!(new.restart_dead(id).await.unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn each_queue_has_its_own_workers() {
    let s = setup(Act::Succeed, fast());
    let jobs = two_queues(&s);
    assert_eq!(jobs.queue_names(), ["default", "mail"]);
    let (_stop, _worker) = spawn(jobs.worker(test_http()));
    jobs.enqueue_as::<Probe>("probe".into()).await.unwrap();
    let mail = jobs.enqueue_by_name("mail", "letter").await;
    s.clock.sleep(secs(1)).await;
    let names = || -> Vec<String> { s.log.lock().unwrap().iter().map(|e| e.0.clone()).collect() };
    assert_eq!(
        names(),
        ["probe"],
        "the default queue's worker leaves mail alone"
    );
    // Management sees every queue.
    let page = jobs.list(&JobFilter::new()).await.unwrap();
    assert_eq!(page.items.iter().map(|j| j.id).collect::<Vec<_>>(), [mail]);
    assert!(
        jobs.list(&JobFilter::new().queue("default"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(jobs.stats().await.unwrap().due, 1);
    assert_eq!(jobs.queue_stats("mail").await.unwrap().due, 1);
    assert_eq!(jobs.queue_stats("default").await.unwrap().due, 0);
    // A worker of the mail queue runs it.
    let (_stop, _mail_worker) = spawn(jobs.worker(test_http()).queue("mail"));
    s.clock.sleep(secs(1)).await;
    assert_eq!(names(), ["probe", "letter"]);
    // Cancelling finds a job in any queue.
    let later = jobs.enqueue_by_name("mail", "later").await;
    assert!(jobs.cancel(later).await.unwrap());
    assert!(!jobs.cancel(later).await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn shard_affine_jobs_run_where_their_shard_runs() {
    let s = setup(Act::Succeed, fast());
    let guild = rda_model::id::GuildId::new(7 << 22).unwrap(); // shard 1 of 2
    // Without shard affinity, a guild changes nothing.
    s.jobs
        .enqueue_as::<Probe>("anywhere".into())
        .guild(guild)
        .await
        .unwrap();
    assert_eq!(s.queued().await.len(), 1);

    let jobs = s.jobs.clone().shard_affine();
    jobs.set_shard_total(2);
    assert_eq!(
        (
            jobs.queue_workers(&test_http()).len(),
            jobs.part_workers(0, &test_http()).len()
        ),
        (1, 1),
        "the queue and shard 0's part"
    );
    let (_stop, _worker) = spawn(jobs.worker(test_http()));
    let (_stop, _shard_0) = spawn(jobs.worker(test_http()).shard(0));
    jobs.enqueue_as::<Probe>("shard 1".into())
        .guild(guild)
        .await
        .unwrap();
    s.clock.sleep(secs(1)).await;
    let names = || -> Vec<String> { s.log.lock().unwrap().iter().map(|e| e.0.clone()).collect() };
    assert_eq!(names(), ["anywhere"], "shard 1 runs elsewhere");
    assert_eq!(
        jobs.stats().await.unwrap().due,
        1,
        "listed with the shard parts"
    );
    let (_stop, _shard_1) = spawn(jobs.worker(test_http()).shard(1));
    s.clock.sleep(secs(1)).await;
    assert_eq!(names(), ["anywhere", "shard 1"]);
}

impl Jobs {
    /// Enqueues a `mail` job (registered by [`two_queues`]).
    async fn enqueue_by_name(&self, name: &str, payload: &str) -> JobId {
        assert_eq!(name, "mail");
        let job = NewJob::new(envelope::encode(
            name,
            1,
            None,
            format!("\"{payload}\"").as_bytes(),
        ));
        let queue = queues::store_queue("mail", None);
        let id = self
            .store()
            .queues()
            .enqueue(&queue, job)
            .await
            .unwrap()
            .id();
        self.shared.wake(&queue).notify_one();
        id
    }
}

#[tokio::test(start_paused = true)]
async fn a_global_limit_holds_across_workers() {
    let s = setup(Act::Work(secs(10), false), fast());
    let jobs = s.jobs.clone().global_limit(DEFAULT_QUEUE, 1);
    assert_eq!(jobs.global_limit_of(DEFAULT_QUEUE), Some(1));
    assert_eq!(jobs.global_limit_of("other"), None);
    // Two processes' workers, each allowed four jobs at once.
    let (_stop, _a) = spawn(jobs.worker(test_http()).concurrency(4));
    let (_stop, _b) = spawn(jobs.worker(test_http()).concurrency(4));
    for n in 0..3 {
        jobs.enqueue_as::<Probe>(format!("job {n}")).await.unwrap();
    }
    s.clock.sleep(secs(1)).await;
    assert_eq!(s.log.lock().unwrap().len(), 1, "one job runs at a time");
    s.clock.sleep(secs(40)).await;
    let starts: Vec<i64> = s.runs().into_iter().map(|(_, at)| at).collect();
    assert_eq!(starts.len(), 3, "{starts:?}");
    assert!(
        starts.windows(2).all(|w| w[1] - w[0] >= 10),
        "a job starts only after the one before ended: {starts:?}"
    );
    assert!(
        jobs.store()
            .leases()
            .current("rda:jobs:limit:default:0")
            .await
            .unwrap()
            .is_none(),
        "the slot is given back"
    );
}

#[tokio::test(start_paused = true)]
async fn a_slot_whose_renewal_hangs_is_given_up_at_the_fence() {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
    let leases = Arc::new(FlakyLeases::new(
        Arc::clone(store.leases()),
        Arc::new(clock.clone()),
    ));
    let store = store.with_leases(Arc::clone(&leases) as Arc<dyn rda_store::LeaseStore>);
    let s = setup_on(store, clock, Act::Work(secs(100), false), fast());
    let jobs = s.jobs.clone().global_limit(DEFAULT_QUEUE, 1);
    let (_stop, _worker) = spawn(jobs.worker(test_http()).visibility(secs(9)));
    jobs.enqueue_as::<Probe>("x".into()).await.unwrap();
    s.clock.sleep(secs(1)).await;
    assert_eq!(s.runs(), [(1, 0)]);
    // From now on the store never answers a slot renewal. The slot, taken
    // at 0 s, is renewed at 3 s and its lease lapses at 9 s.
    leases.answer(LeaseCall::Renew, LeaseAnswer::Never);
    s.clock.sleep(secs(4)).await;
    assert_eq!(s.jobs.counters().lost, 0, "the fence is at 5.4 s");
    // The hanging renewal is given up at 3/5 of the lease, and with it the
    // slot: the job is stopped, so it cannot run on after another worker
    // took the slot.
    s.clock.sleep(secs(1)).await;
    assert_eq!(s.jobs.counters().lost, 1, "stopped at the fence");
    // The worker loop was not held up: once the job's claim (renewed at
    // 5.4 s) lapses, the job takes the free slot again and runs anew.
    s.clock.sleep(secs(10)).await;
    let runs = s.runs();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert_eq!(runs[1].0, 2, "{runs:?}");
}

/// Runs `limited` jobs on two `Jobs` built on separate connections to one
/// real store: a named queue with a global limit of 1 holds across both.
#[cfg(any(feature = "redis", feature = "postgres"))]
async fn a_global_limit_holds_on(one: Store, two: Store) {
    use rda_base::time::Mono;

    type Spans = Arc<Mutex<Vec<(Mono, Mono)>>>;
    struct Slow(Spans, &'static str);
    impl JobHandler for Slow {
        type Payload = u32;
        const NAME: &'static str = "slow";
        fn options(&self) -> JobOptions {
            JobOptions::new().queue(self.1)
        }
        fn run(&self, ctx: JobCtx, _: u32) -> BoxFuture<'static, Result> {
            let spans = Arc::clone(&self.0);
            Box::pin(async move {
                let clock = ctx.jobs().store().clock();
                let start = clock.mono();
                clock.sleep(Duration::from_millis(300)).await;
                spans.lock().unwrap().push((start, clock.mono()));
                Ok(())
            })
        }
    }
    let clock = Arc::clone(one.clock());
    let queue: &'static str = Box::leak(
        format!(
            "limited-{}-{}",
            std::process::id(),
            clock.wall().as_unix_millis()
        )
        .into_boxed_str(),
    );
    let spans = Spans::default();
    let build = |store: Store| {
        Jobs::new(store)
            .register(Slow(Arc::clone(&spans), queue))
            .global_limit(queue, 1)
    };
    let (a, b) = (build(one), build(two));
    assert_eq!(a.queue_names(), [DEFAULT_QUEUE, queue]);
    let (_stop_a, _a) = spawn(a.worker(test_http()).queue(queue).concurrency(4));
    let (_stop_b, _b) = spawn(b.worker(test_http()).queue(queue).concurrency(4));
    for n in 0..3 {
        a.enqueue_as::<Slow>(n).await.unwrap();
    }
    for _ in 0..200 {
        if spans.lock().unwrap().len() == 3 {
            break;
        }
        clock.sleep(Duration::from_millis(100)).await;
    }
    let mut spans = spans.lock().unwrap().clone();
    assert_eq!(spans.len(), 3, "all jobs ran");
    spans.sort();
    assert!(
        spans.windows(2).all(|w| w[1].0 >= w[0].1),
        "the runs do not overlap: {spans:?}"
    );
    // The handler records its span before the worker marks the job done,
    // so the last job can still count as running for a moment.
    let mut stats = b.queue_stats(queue).await.unwrap();
    for _ in 0..50 {
        if stats == JobStats::default() {
            break;
        }
        clock.sleep(Duration::from_millis(100)).await;
        stats = b.queue_stats(queue).await.unwrap();
    }
    assert_eq!(stats, JobStats::default());
}

#[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
#[tokio::test]
async fn a_global_limit_holds_on_postgres() {
    let Ok(url) = std::env::var("RDA_TEST_POSTGRES_URL") else {
        return;
    };
    let connect = || async {
        let store = rda_postgres::PostgresStore::builder(&url)
            .schema("rda_test_jobs")
            .connect()
            .await
            .unwrap();
        Store::from_postgres(store)
    };
    a_global_limit_holds_on(connect().await, connect().await).await;
}

#[cfg(all(feature = "redis", not(target_arch = "wasm32")))]
#[tokio::test]
async fn a_global_limit_holds_on_redis() {
    let Some(url) = crate::test_redis::url() else {
        return;
    };
    let prefix = crate::test_redis::prefix("jobs");
    let connect = || async {
        let store = rda_redis::RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        Store::from_redis(store)
    };
    a_global_limit_holds_on(connect().await, connect().await).await;
    crate::test_redis::delete_keys(&url, &prefix).await;
}

/// Handles items 0..10 in chunks of 3, one second each; the chunk at 6
/// fails on its first try. Logs the cursor each chunk starts at.
struct Batch {
    clock: TestClock,
    starts: Arc<Mutex<Vec<Option<u32>>>>,
}

impl JobHandler for Batch {
    type Payload = ();
    const NAME: &'static str = "batch";
    fn options(&self) -> JobOptions {
        fast().priority(JobPriority::Bulk)
    }
    fn run(&self, ctx: JobCtx, (): ()) -> BoxFuture<'static, Result> {
        let (clock, starts) = (self.clock.clone(), Arc::clone(&self.starts));
        Box::pin(async move {
            let progress = ctx
                .bulk(Some(10), |cursor: Option<u32>| {
                    let (clock, starts) = (clock.clone(), Arc::clone(&starts));
                    async move {
                        let first_try = !starts.lock().unwrap().contains(&cursor);
                        starts.lock().unwrap().push(cursor);
                        clock.sleep(secs(1)).await;
                        let start = cursor.unwrap_or(0);
                        if start == 6 && first_try {
                            return Err(Error::internal("chunk failed"));
                        }
                        let end = (start + 3).min(10);
                        let done = u64::from(end - start);
                        Ok(if end == 10 {
                            Chunk::finished(done)
                        } else {
                            Chunk::next(end, done)
                        })
                    }
                })
                .await?;
            assert_eq!((progress.done, progress.total), (10, Some(10)));
            Ok(())
        })
    }
}

#[tokio::test(start_paused = true)]
async fn bulk_jobs_resume_from_their_last_chunk() {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let starts = Arc::default();
    let jobs = Jobs::new(Store::in_memory_with_clock(Arc::new(clock.clone()))).register(Batch {
        clock: clock.clone(),
        starts: Arc::clone(&starts),
    });
    let (stop, worker) = spawn(jobs.worker(test_http()).shutdown_grace(secs(5)));
    jobs.enqueue_as::<Batch>(()).await.unwrap();
    clock.sleep(Duration::from_millis(1500)).await;
    let listed = jobs.list(&JobFilter::new()).await.unwrap().items;
    let progress = listed[0].progress().unwrap();
    assert_eq!((progress.done, progress.total), (3, Some(10)));
    assert_eq!(progress.fraction(), Some(0.3));
    let saved: BulkProgress<u32> = listed[0].bulk_progress().unwrap().unwrap();
    assert_eq!(saved.cursor, Some(3));
    assert_eq!(listed[0].checkpoint.as_deref(), Some(&b"[3,10,3]"[..]));
    let raw: (u64, u64, u32) = listed[0].checkpoint_as().unwrap().unwrap();
    assert_eq!(raw, (3, 10, 3));

    // A shutdown between chunks saves the position.
    stop.send(()).unwrap();
    worker.await.unwrap();
    let listed = jobs.list(&JobFilter::new()).await.unwrap().items;
    assert_eq!(listed[0].attempt, 0, "an interrupted run uses no attempt");
    assert_eq!(listed[0].progress().unwrap().done, 6);

    // The next worker continues at 6; the failed chunk is retried, the
    // finished ones are not.
    let (_stop, _worker) = spawn(jobs.worker(test_http()));
    clock.sleep(secs(30)).await;
    assert_eq!(
        *starts.lock().unwrap(),
        [None, Some(3), Some(6), Some(6), Some(9)]
    );
    assert!(jobs.list(&JobFilter::new()).await.unwrap().items.is_empty());
    assert_eq!(jobs.counters().done, 1);
}

#[test]
fn bulk_progress_round_trips_and_counts_read_without_the_cursor() {
    let progress = BulkProgress {
        cursor: Some(vec!["a,b]".to_owned()]),
        done: 7,
        total: None,
    };
    let saved = progress.encode().unwrap();
    assert_eq!(
        BulkProgress::<Vec<String>>::decode(&saved).unwrap(),
        progress
    );
    let counts = JobProgress::decode(&saved).unwrap();
    assert_eq!(
        (counts.done, counts.total, counts.fraction()),
        (7, None, None)
    );
    assert_eq!(JobProgress::decode(b"\"halfway\""), None);
    assert_eq!(JobProgress::decode(b"[1,2"), None);
}

#[cfg(all(feature = "tokio-postgres-07", not(target_arch = "wasm32")))]
#[tokio::test]
async fn a_job_exists_only_when_its_postgres_transaction_commits() {
    let Ok(url) = std::env::var("RDA_TEST_POSTGRES_URL") else {
        return;
    };
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let postgres = rda_postgres::PostgresStore::builder(&url)
        .schema("rda_test_jobs_tx")
        .clock(Arc::new(clock.clone()))
        .connect()
        .await
        .unwrap();
    let store = Store::from_postgres(postgres.clone());
    let probe = |log: &Log| Probe {
        clock: clock.clone(),
        log: Arc::clone(log),
        act: Act::Succeed,
        options: fast(),
    };
    let log = Log::default();
    let jobs = Jobs::new(store).register(probe(&log));
    // Left over from an earlier run.
    let _ = jobs.purge_dead(Duration::ZERO).await;
    for job in jobs
        .list(&JobFilter::new().limit(MAX_PAGE))
        .await
        .unwrap()
        .items
    {
        jobs.cancel(job.id).await.unwrap();
    }

    let (mut client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    let transactional = |text: &str| {
        jobs.enqueue_as::<Probe>(text.into())
            .unique(text)
            .priority(JobPriority::High)
            .transactional(&postgres)
            .unwrap()
    };

    // Rolled back: no job.
    let transaction = client.transaction().await.unwrap();
    let job = transactional("rolled back");
    assert!(matches!(
        job.execute(&transaction).await.unwrap(),
        Enqueued::Created(_)
    ));
    transaction.rollback().await.unwrap();
    assert!(jobs.list(&JobFilter::new()).await.unwrap().items.is_empty());

    // Committed: the job is there, in the form the workers read, and runs.
    let transaction = client.transaction().await.unwrap();
    let id = transactional("committed")
        .execute(&transaction)
        .await
        .unwrap()
        .id();
    assert!(
        jobs.list(&JobFilter::new()).await.unwrap().items.is_empty(),
        "not visible before the commit"
    );
    transaction.commit().await.unwrap();
    let listed = jobs.list(&JobFilter::new()).await.unwrap().items;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, id);
    assert_eq!(listed[0].name.as_deref(), Some("probe"));
    assert_eq!(listed[0].priority, JobPriority::High);
    assert_eq!(listed[0].payload_as::<String>().unwrap(), "committed");
    // Its unique key holds against jobs enqueued the usual way.
    assert_eq!(
        jobs.enqueue_as::<Probe>("again".into())
            .unique("committed")
            .await
            .unwrap(),
        Enqueued::Existing(id)
    );

    let (stop, worker) = spawn(jobs.worker(test_http()));
    for _ in 0..100 {
        if !log.lock().unwrap().is_empty() {
            break;
        }
        rda_rt::tokio::RealClock::new()
            .sleep(Duration::from_millis(50))
            .await;
    }
    stop.send(()).unwrap();
    worker.await.unwrap();
    let ran: Vec<String> = log
        .lock()
        .unwrap()
        .iter()
        .map(|run| run.0.clone())
        .collect();
    assert_eq!(ran, ["committed"]);

    // An unregistered job type fails before the transaction is touched.
    let other = Jobs::new(jobs.store().clone());
    let error = other
        .enqueue_as::<Probe>("x".into())
        .transactional(&postgres)
        .unwrap_err();
    assert!(error.to_string().contains("not registered"), "{error}");
}

/// A job that does nothing, named after `N`.
struct Noop<const N: u8>;

impl<const N: u8> JobHandler for Noop<N> {
    type Payload = ();
    const NAME: &'static str = ["first", "second", "third"][N as usize];

    fn run(&self, _ctx: JobCtx, (): ()) -> BoxFuture<'static, Result> {
        Box::pin(async { Ok(()) })
    }
}

fn names(jobs: &Jobs) -> Vec<&'static str> {
    let mut names: Vec<_> = jobs.registry.keys().copied().collect();
    names.sort_unstable();
    names
}

#[test]
fn jobs_come_one_by_one_in_tuples_or_as_registries() {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let store = Store::in_memory_with_clock(Arc::new(clock));
    let registry = Jobs::new(store.clone())
        .register(Noop::<2>)
        .shard_affine()
        .global_limit("default", 3);
    let jobs = (Noop::<0>, (Noop::<1>, registry)).add_to(Jobs::new(store));
    assert_eq!(names(&jobs), ["first", "second", "third"]);
    assert!(jobs.settings.shard_affine);
    assert_eq!(jobs.global_limit_of("default"), Some(3));
    assert!(!jobs.clone().shard_affine_if(false).settings.shard_affine);
    assert!(
        jobs.shard_affine_if(false)
            .shard_affine_if(true)
            .settings
            .shard_affine
    );
}

#[test]
fn unbound_jobs_take_the_store_of_a_merged_registry() {
    let clock = Arc::new(TestClock::new(Wall::from_unix_millis(START)));
    let store = Store::in_memory_with_clock(clock.clone());
    let registry = Jobs::new(store.clone()).register(Noop::<1>);
    let jobs = Noop::<0>.add_to(Jobs::unbound(clock.clone()));
    assert!(!jobs.is_bound());
    let jobs = registry.add_to(jobs);
    assert!(jobs.is_bound());
    assert!(Arc::ptr_eq(jobs.store().kv(), store.kv()));
    assert_eq!(names(&jobs), ["first", "second"]);

    let bound = Noop::<2>.add_to(Jobs::unbound(clock)).bind(store.clone());
    assert!(bound.is_bound());
    assert!(Arc::ptr_eq(bound.store().kv(), store.kv()));
    assert_eq!(names(&bound), ["third"]);
}

#[test]
#[should_panic(expected = "two jobs are named `first`")]
fn merging_a_taken_name_panics() {
    let store =
        Store::in_memory_with_clock(Arc::new(TestClock::new(Wall::from_unix_millis(START))));
    let _ = (Noop::<0>, Jobs::new(store.clone()).register(Noop::<0>)).add_to(Jobs::new(store));
}

mod drain {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn runs_due_jobs_and_reports_the_next_one() {
        let Setup { clock, jobs, log } = setup(Act::Succeed, fast());
        jobs.enqueue_as::<Probe>("now".into()).await.unwrap();
        jobs.enqueue_as::<Probe>("later".into())
            .after(mins(5))
            .await
            .unwrap();
        let report = jobs.drain(test_http()).run().await.unwrap();
        assert_eq!((report.handled, report.more), (1, false));
        assert_eq!(
            report.next_due,
            Some(timestamp(clock.wall().saturating_add(mins(5))))
        );
        assert_eq!(log.lock().unwrap().len(), 1);

        clock.advance(mins(5)).await;
        let report = jobs.drain(test_http()).run().await.unwrap();
        assert_eq!((report.handled, report.next_due), (1, None));
        assert_eq!(jobs.counters().done, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn retries_with_backoff_and_buries_after_the_last_attempt() {
        let Setup { clock, jobs, log } = setup(Act::FailUntil(9), fast().max_attempts(2));
        jobs.enqueue_as::<Probe>("job".into()).await.unwrap();
        let report = jobs.drain(test_http()).run().await.unwrap();
        // The first failure waits one second (the backoff without jitter).
        assert_eq!(
            report.next_due,
            Some(timestamp(clock.wall().saturating_add(secs(1))))
        );
        assert!(dead_jobs(&jobs).await.is_empty());

        clock.advance(secs(1)).await;
        let report = jobs.drain(test_http()).run().await.unwrap();
        assert_eq!((report.handled, report.next_due), (1, None));
        let dead = dead_jobs(&jobs).await;
        assert_eq!(dead.len(), 1);
        assert_eq!(dead[0].reason, DeadReason::AttemptsExhausted);
        assert_eq!(dead[0].errors.len(), 2);
        assert_eq!(log.lock().unwrap().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn waits_for_a_slot_of_the_queues_global_limit() {
        let Setup { clock, jobs, log } = setup(Act::Succeed, fast());
        let jobs = jobs.global_limit(DEFAULT_QUEUE, 1);
        for n in 0..2 {
            jobs.enqueue_as::<Probe>(n.to_string()).await.unwrap();
        }
        // Another process runs a job of the queue.
        let leases = jobs.store().leases();
        let slot = "rda:jobs:limit:default:0";
        let taken = leases.acquire(slot, "other", mins(1)).await;
        let report = jobs.drain(test_http()).run().await.unwrap();
        assert_eq!((report.handled, report.more), (0, false));
        assert_eq!(
            report.next_due,
            Some(timestamp(clock.wall().saturating_add(secs(2))))
        );

        leases.release(&taken.unwrap().unwrap()).await.unwrap();
        let report = jobs.drain(test_http()).run().await.unwrap();
        assert_eq!((report.handled, report.next_due), (2, None));
        assert_eq!(log.lock().unwrap().len(), 2);
        assert!(leases.current(slot).await.unwrap().is_none(), "given back");
    }

    #[tokio::test(start_paused = true)]
    async fn stops_at_the_job_limit_and_says_more_are_due() {
        let Setup { jobs, log, .. } = setup(Act::Succeed, fast());
        for n in 0..3 {
            jobs.enqueue_as::<Probe>(n.to_string()).await.unwrap();
        }
        let report = jobs.drain(test_http()).max_jobs(2).run().await.unwrap();
        assert_eq!((report.handled, report.more), (2, true));
        let report = jobs.drain(test_http()).max_jobs(2).run().await.unwrap();
        assert_eq!((report.handled, report.more), (1, false));
        assert_eq!(log.lock().unwrap().len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_budget_is_measured_on_the_monotonic_clock() {
        let Setup { clock, jobs, log } = setup(Act::Work(secs(3), false), fast());
        for n in 0..3 {
            jobs.enqueue_as::<Probe>(n.to_string()).await.unwrap();
        }
        // The wall clock steps forward while the first job runs; the drain
        // still starts jobs for five seconds of its own time: the second
        // at 3 s, but not a third at 6 s.
        let jump = async {
            clock.sleep(secs(1)).await;
            clock.jump_wall(rda_base::time::JumpKind::Forward, secs(10));
        };
        let (report, ()) = tokio::join!(jobs.drain(test_http()).time_budget(secs(5)).run(), jump);
        let report = report.unwrap();
        assert_eq!((report.handled, report.more), (2, true));
        assert_eq!(log.lock().unwrap().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_backlog_in_one_queue_does_not_hold_up_another() {
        let s = setup(Act::Succeed, fast());
        let jobs = two_queues(&s);
        for n in 0..5 {
            jobs.enqueue_as::<Probe>(format!("probe {n}"))
                .await
                .unwrap();
        }
        jobs.enqueue_by_name("mail", "letter").await;
        let report = jobs.drain(test_http()).max_jobs(2).run().await.unwrap();
        assert_eq!((report.handled, report.more), (2, true));
        let names: Vec<String> = s.log.lock().unwrap().iter().map(|e| e.0.clone()).collect();
        assert_eq!(names, ["probe 0", "letter"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_past_its_timeout_is_retried() {
        let options = fast().timeout(secs(10));
        let Setup { clock, jobs, .. } = setup(Act::Work(mins(1), false), options);
        jobs.enqueue_as::<Probe>("slow".into()).await.unwrap();
        let started = clock.wall();
        let report = jobs.drain(test_http()).run().await.unwrap();
        assert_eq!(clock.wall(), started.saturating_add(secs(10)));
        assert_eq!(
            report.next_due,
            Some(timestamp(clock.wall().saturating_add(secs(1))))
        );
        assert_eq!(jobs.counters().retried, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn panics_and_give_ups_are_settled() {
        let Setup { jobs, .. } = setup(Act::Panic, fast());
        jobs.enqueue_as::<Probe>("p".into()).await.unwrap();
        jobs.drain(test_http()).run().await.unwrap();
        assert_eq!(jobs.counters().retried, 1);

        let Setup { jobs, .. } = setup(Act::GiveUp, fast());
        jobs.enqueue_as::<Probe>("g".into()).await.unwrap();
        jobs.drain(test_http()).run().await.unwrap();
        assert_eq!(dead_jobs(&jobs).await[0].reason, DeadReason::GaveUp);
    }

    #[tokio::test(start_paused = true)]
    async fn jobs_of_unknown_types_are_put_back_without_an_attempt() {
        let Setup { clock, jobs, log } = setup(Act::Succeed, fast());
        let other = Jobs::new(jobs.store().clone()).register(Noop::<0>);
        other.enqueue_as::<Noop<0>>(()).await.unwrap();
        let report = jobs.drain(test_http()).run().await.unwrap();
        assert_eq!(report.handled, 1);
        assert_eq!(
            report.next_due,
            Some(timestamp(clock.wall().saturating_add(mins(1))))
        );
        assert!(log.lock().unwrap().is_empty());
        let listed = jobs.list(&JobFilter::new()).await.unwrap();
        assert_eq!(listed.items[0].attempt, 0);
    }
}

mod tracing_spans {
    use rda_base::trace::TraceContext;

    use super::*;

    /// The enqueuer's context in these tests.
    fn enqueuer() -> TraceContext {
        TraceContext::from_traceparent("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01")
            .unwrap()
    }

    /// A job that notes the trace context it runs in.
    struct Traced(Arc<Mutex<Vec<Option<TraceContext>>>>);

    impl JobHandler for Traced {
        type Payload = ();
        const NAME: &'static str = "traced";

        fn run(&self, _ctx: JobCtx, (): ()) -> BoxFuture<'static, Result> {
            let seen = Arc::clone(&self.0);
            Box::pin(async move {
                seen.lock().unwrap().push(rda_base::trace::current());
                Ok(())
            })
        }
    }

    fn traced() -> (Jobs, Arc<Mutex<Vec<Option<TraceContext>>>>) {
        let clock = TestClock::new(Wall::from_unix_millis(START));
        let seen = Arc::default();
        let jobs = Jobs::new(Store::in_memory_with_clock(Arc::new(clock)))
            .register(Traced(Arc::clone(&seen)));
        (jobs, seen)
    }

    #[tokio::test(start_paused = true)]
    async fn an_enqueued_job_keeps_the_context_of_its_enqueue_span() {
        let (jobs, _) = traced();
        let enqueue = jobs.enqueue_as::<Traced>(()).into_future();
        enqueuer().scope(enqueue).await.unwrap();
        jobs.enqueue_as::<Traced>(()).await.unwrap();
        let queue = queues::store_queue(DEFAULT_QUEUE, None);
        let claimed = jobs
            .store()
            .queues()
            .claim(&queue, "w", 2, secs(10))
            .await
            .unwrap();
        // The enqueue span is a child of the enqueuer, in its trace.
        let inside = claimed[0].trace.expect("saved with a trace context");
        assert_eq!(inside.trace_id(), enqueuer().trace_id());
        assert_ne!(inside.span_id(), enqueuer().span_id());
        // Outside any trace it starts one of its own.
        let outside = claimed[1].trace.expect("saved with a trace context");
        assert_ne!(outside.trace_id(), enqueuer().trace_id());
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_is_a_trace_of_its_own() {
        let (jobs, seen) = traced();
        enqueuer()
            .scope(jobs.enqueue_as::<Traced>(()).into_future())
            .await
            .unwrap();
        jobs.drain(test_http()).run().await.unwrap();
        let seen = seen.lock().unwrap().clone();
        let run = seen[0].expect("the run has a trace context");
        assert_ne!(run.trace_id(), enqueuer().trace_id());
    }

    /// The spans named `job.enqueue` and `job.run` created while `work`
    /// runs on a paused runtime, in order.
    #[cfg(feature = "telemetry")]
    struct Captured(Vec<(&'static str, std::collections::HashMap<String, String>)>);

    #[cfg(feature = "telemetry")]
    impl Captured {
        /// The fields of the last span named `name`.
        fn last(&self, name: &str) -> &std::collections::HashMap<String, String> {
            let found = self.0.iter().rev().find(|(seen, _)| *seen == name);
            &found.unwrap_or_else(|| panic!("no `{name}` span")).1
        }
    }

    #[cfg(feature = "telemetry")]
    fn capture(work: impl AsyncFnOnce()) -> Captured {
        use std::collections::HashMap;
        use tracing::field::{Field, Visit};
        use tracing::span::Id;
        use tracing_subscriber::layer::{Context, SubscriberExt as _};

        type Spans = Arc<Mutex<Vec<(Id, &'static str, HashMap<String, String>)>>>;

        struct Record<'a>(&'a mut HashMap<String, String>);

        impl Visit for Record<'_> {
            fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                let text = format!("{value:?}").trim_matches('"').to_owned();
                self.0.insert(field.name().to_owned(), text);
            }
        }

        struct Capture(Spans);

        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
            fn on_new_span(
                &self,
                attrs: &tracing::span::Attributes<'_>,
                id: &Id,
                _ctx: Context<'_, S>,
            ) {
                let name = attrs.metadata().name();
                if matches!(name, "job.enqueue" | "job.run") {
                    let mut fields = HashMap::new();
                    attrs.record(&mut Record(&mut fields));
                    self.0.lock().unwrap().push((id.clone(), name, fields));
                }
            }

            fn on_record(&self, id: &Id, values: &tracing::span::Record<'_>, _ctx: Context<'_, S>) {
                // The registry reuses the IDs of closed spans: the latest
                // span with the ID is the open one.
                let mut spans = self.0.lock().unwrap();
                if let Some((_, _, fields)) = spans.iter_mut().rev().find(|(seen, ..)| seen == id) {
                    values.record(&mut Record(fields));
                }
            }
        }

        let spans = Spans::default();
        let subscriber = tracing_subscriber::registry().with(Capture(Arc::clone(&spans)));
        crate::test_logs::with_default(subscriber, || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .start_paused(true)
                .build()
                .unwrap();
            runtime.block_on(work());
        });
        let spans = std::mem::take(&mut *spans.lock().unwrap());
        Captured(
            spans
                .into_iter()
                .map(|(_, name, fields)| (name, fields))
                .collect(),
        )
    }

    /// The `job.run` span records the enqueue's trace ID and the outcome.
    #[cfg(feature = "telemetry")]
    #[test]
    fn the_run_span_names_the_linked_trace_and_the_outcome() {
        let spans = capture(async || {
            let (jobs, _) = traced();
            enqueuer()
                .scope(jobs.enqueue_as::<Traced>(()).into_future())
                .await
                .unwrap();
            jobs.drain(test_http()).run().await.unwrap();
        });
        let fields = spans.last("job.run");
        assert_eq!(
            fields["linked_trace_id"],
            "0af7651916cd43dd8448eb211c80319c"
        );
        assert_eq!(fields["otel.kind"], "consumer");
        assert_eq!(fields["name"], "traced");
        assert_eq!(fields["store"], "memory");
        assert_eq!(fields["queue"], DEFAULT_QUEUE);
        assert_eq!(fields["attempt"], "1");
        assert_eq!(fields["outcome"], "completed");
        assert_ne!(fields["trace_id"], fields["linked_trace_id"]);
        assert_eq!(
            spans.last("job.enqueue")["trace_id"],
            fields["linked_trace_id"]
        );
    }

    /// The `job.enqueue` span is a producer span in the enqueuer's trace
    /// that records the job and how saving it ended.
    #[cfg(feature = "telemetry")]
    #[test]
    fn the_enqueue_span_records_the_job_and_the_outcome() {
        let spans = capture(async || {
            let (jobs, _) = traced();
            let enqueued = enqueuer()
                .scope(jobs.enqueue_as::<Traced>(()).unique("once").into_future())
                .await
                .unwrap();
            assert!(matches!(enqueued, Enqueued::Created(_)));
        });
        let fields = spans.last("job.enqueue");
        assert_eq!(fields["otel.kind"], "producer");
        assert_eq!(fields["name"], "traced");
        assert_eq!(fields["store"], "memory");
        assert_eq!(fields["queue"], DEFAULT_QUEUE);
        assert_eq!(fields["trace_id"], "0af7651916cd43dd8448eb211c80319c");
        assert_eq!(fields["outcome"], "created");
        assert!(fields["job"].parse::<u64>().is_ok(), "{fields:?}");
        assert!(!fields.contains_key("otel.status_code"));

        // A duplicate, and a job that is not registered.
        let spans = capture(async || {
            let (jobs, _) = traced();
            jobs.enqueue_as::<Traced>(()).unique("once").await.unwrap();
            jobs.enqueue_as::<Traced>(()).unique("once").await.unwrap();
        });
        assert_eq!(spans.0.len(), 2);
        assert_eq!(spans.0[0].1["outcome"], "created");
        assert_eq!(spans.last("job.enqueue")["outcome"], "existing");
        let spans = capture(async || {
            let clock = TestClock::new(Wall::from_unix_millis(START));
            let unregistered = Jobs::new(Store::in_memory_with_clock(Arc::new(clock)));
            assert!(unregistered.enqueue_as::<Traced>(()).await.is_err());
        });
        let failed = spans.last("job.enqueue");
        assert_eq!(failed["outcome"], "failed");
        assert_eq!(failed["otel.status_code"], "ERROR");
    }
}

/// Enqueues `count` probe jobs named `<prefix><n>`, each set up by `with`,
/// and lets them become ten minutes overdue.
async fn backlog(s: &Setup, jobs: &[(&str, usize, Option<u64>)]) {
    for &(prefix, count, partition) in jobs {
        for n in 0..count {
            let mut schedule = s.jobs.enqueue_as::<Probe>(format!("{prefix}{n}"));
            if let Some(partition) = partition {
                schedule = match GuildId::new(partition) {
                    // Guilds are partitions too; use both ways.
                    Some(guild) if partition % 2 == 0 => schedule.guild(guild),
                    _ => schedule.partition(partition),
                };
            }
            schedule.await.unwrap();
        }
    }
    s.clock.sleep(mins(10)).await;
}

impl Setup {
    /// The payloads of the runs so far, in order.
    fn ran(&self) -> Vec<String> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .map(|e| e.0.clone())
            .collect()
    }

    /// Asserts that every job of `expected` ran exactly once.
    fn assert_each_ran_once(&self, expected: usize) {
        let mut ran = self.ran();
        ran.sort();
        let before = ran.len();
        ran.dedup();
        assert_eq!(ran.len(), before, "a job ran twice");
        assert_eq!(ran.len(), expected, "a job was lost");
    }
}

#[tokio::test(start_paused = true)]
async fn a_backlog_is_caught_up_at_a_paced_rate() {
    let s = setup(Act::Succeed, fast());
    backlog(&s, &[("job", 30, None)]).await;
    assert!(!s.jobs.is_catching_up());
    // The default REST budget would pace more slowly than asked here.
    assert_eq!(test_http().global_limit(), 50);
    let catch_up = CatchUp::new()
        .rate(2, secs(1))
        .burst(2)
        .follow_rest_budget(false);
    let worker = s.jobs.worker(test_http()).concurrency(8).catch_up(catch_up);
    let (_stop, _worker) = spawn(worker);
    s.clock.sleep(Duration::from_millis(10)).await;
    assert!(s.jobs.is_catching_up(), "ten minutes behind");
    assert_eq!(s.ran().len(), 2, "one burst");
    for second in 1..=10 {
        s.clock.sleep(secs(1)).await;
        let ran = s.ran().len();
        assert!(ran <= 2 + 2 * second, "{ran} runs after {second} s");
        assert!(ran + 1 >= 2 * second, "{ran} runs after {second} s");
    }
    s.clock.sleep(secs(10)).await;
    s.assert_each_ran_once(30);
    assert!(!s.jobs.is_catching_up(), "caught up");
    assert!(s.queued().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_worker_that_keeps_up_is_not_paced() {
    let s = setup(Act::Succeed, fast());
    for n in 0..30 {
        s.jobs.enqueue_as::<Probe>(format!("job{n}")).await.unwrap();
    }
    let catch_up = CatchUp::new().rate(1, secs(1)).burst(1);
    let worker = s.jobs.worker(test_http()).concurrency(8).catch_up(catch_up);
    let (_stop, _worker) = spawn(worker);
    s.clock.sleep(secs(1)).await;
    s.assert_each_ran_once(30);
    assert!(!s.jobs.is_catching_up());

    // Without catch-up, even a backlog runs at full speed.
    let s = setup(Act::Succeed, fast());
    backlog(&s, &[("job", 30, None)]).await;
    let worker = s.jobs.worker(test_http()).catch_up(CatchUp::disabled());
    let (_stop, _worker) = spawn(worker);
    s.clock.sleep(secs(1)).await;
    s.assert_each_ran_once(30);
    assert!(!s.jobs.is_catching_up());
}

/// One partition with a large backlog, enqueued (and so due) first, then
/// three small ones and jobs without a partition; run one at a time with
/// `catch_up`. Returns the setup once all have run.
async fn heavy_and_light(catch_up: CatchUp) -> Setup {
    let s = setup(Act::Succeed, fast());
    backlog(
        &s,
        &[
            ("heavy", 40, Some(1)),
            ("a", 3, Some(2)),
            ("b", 3, Some(3)),
            ("c", 3, Some(4)),
            ("none", 3, None),
        ],
    )
    .await;
    let worker = s.jobs.worker(test_http()).concurrency(1).catch_up(catch_up);
    let (stop, worker) = spawn(worker);
    s.clock.sleep(secs(30)).await;
    let _ = stop.send(());
    worker.await.unwrap();
    s.assert_each_ran_once(52);
    s
}

#[tokio::test(start_paused = true)]
async fn a_heavy_partition_does_not_starve_the_others() {
    // Without catch-up, the store's order alone: the light jobs wait for
    // all heavy ones.
    let s = heavy_and_light(CatchUp::disabled()).await;
    let first_light = s.ran().iter().position(|name| !name.starts_with("heavy"));
    assert_eq!(first_light, Some(40));

    let catch_up = CatchUp::new()
        .rate(10, secs(1))
        .burst(1)
        .follow_rest_budget(false);
    let s = heavy_and_light(catch_up).await;
    let ran = s.ran();
    // The first claim (before the worker knew it was behind) took one
    // heavy job; after that the five partitions take turns, so every
    // light job runs within the first 1 + 5 × 3 runs instead of after
    // the 40 heavy ones.
    let last_light = ran
        .iter()
        .rposition(|name| !name.starts_with("heavy"))
        .unwrap();
    assert!(last_light < 16, "{ran:?}");
    // Within a partition, jobs keep their order.
    let heavy: Vec<_> = ran
        .iter()
        .filter(|name| name.starts_with("heavy"))
        .collect();
    let expected: Vec<_> = (0..40).map(|n| format!("heavy{n}")).collect();
    assert_eq!(heavy, expected.iter().collect::<Vec<_>>());
}

#[tokio::test(start_paused = true)]
async fn claimed_jobs_waiting_to_start_go_back_unchanged_at_shutdown() {
    let s = setup(Act::Succeed, fast());
    backlog(&s, &[("job", 20, None)]).await;
    let catch_up = CatchUp::new()
        .rate(1, secs(10))
        .burst(1)
        .follow_rest_budget(false);
    let worker = s.jobs.worker(test_http()).catch_up(catch_up);
    let (stop, worker) = spawn(worker);
    // Long enough for the waiting claims to be renewed a few times.
    s.clock.sleep(secs(95)).await;
    let ran = s.ran().len();
    assert!((10..=11).contains(&ran), "{ran}");
    let _ = stop.send(());
    worker.await.unwrap();
    assert!(!s.jobs.is_catching_up());
    let queued = s.jobs.store().queues().list(QUEUE, 100).await.unwrap();
    assert_eq!(queued.len(), 20 - ran);
    for job in &queued {
        assert_eq!(job.attempt, 0, "no attempt used");
        assert!(
            matches!(job.state, rda_store::queue::JobState::Waiting { run_at, .. } if run_at == Wall::from_unix_millis(START)),
            "{:?}",
            job.state
        );
    }
    // Another worker runs the rest.
    let (_stop, _worker) = spawn(s.jobs.worker(test_http()).catch_up(CatchUp::disabled()));
    s.clock.sleep(secs(1)).await;
    s.assert_each_ran_once(20);
}

/// Notes the payload of each run.
#[cfg(all(
    any(feature = "redis", feature = "postgres"),
    not(target_arch = "wasm32")
))]
struct Named {
    seen: Arc<Mutex<Vec<String>>>,
    queue: &'static str,
}

#[cfg(all(
    any(feature = "redis", feature = "postgres"),
    not(target_arch = "wasm32")
))]
impl JobHandler for Named {
    type Payload = String;
    const NAME: &'static str = "named";

    fn options(&self) -> JobOptions {
        JobOptions::new().queue(self.queue)
    }

    fn run(&self, _ctx: JobCtx, payload: String) -> BoxFuture<'static, Result> {
        self.seen.lock().unwrap().push(payload);
        Box::pin(async { Ok(()) })
    }
}

/// A backlog of three partitions an hour overdue on `store`: a worker
/// catches up on part of it and stops, putting the claims it had not
/// started back unused; another runs the rest. Every job runs once.
#[cfg(all(
    any(feature = "redis", feature = "postgres"),
    not(target_arch = "wasm32")
))]
async fn a_backlog_catches_up_on(store: Store) {
    let clock = Arc::clone(store.clock());
    let queue: &'static str =
        Box::leak(format!("catch-up-{}", clock.wall().as_unix_millis()).into_boxed_str());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let jobs = Jobs::new(store).register(Named {
        seen: Arc::clone(&seen),
        queue,
    });
    let past = jobs.store_now().saturating_sub(hours(1));
    for partition in 1..=3 {
        for n in 0..10 {
            jobs.enqueue_as::<Named>(format!("{partition}-{n}"))
                .partition(partition)
                .at(past)
                .await
                .unwrap();
        }
    }
    let catch_up = CatchUp::new()
        .rate(20, secs(1))
        .burst(2)
        .window(16)
        .follow_rest_budget(false);
    let worker = jobs.worker(test_http()).queue(queue).concurrency(2);
    let (stop, worker) = spawn(worker.catch_up(catch_up));
    clock.sleep(Duration::from_millis(600)).await;
    assert!(jobs.is_catching_up());
    let _ = stop.send(());
    worker.await.unwrap();
    assert!(!jobs.is_catching_up());
    let ran = seen.lock().unwrap().len();
    let store_queue = queues::store_queue(queue, None);
    let left = jobs.store().queues().list(&store_queue, 100).await.unwrap();
    assert!(ran > 0 && ran < 30, "{ran}");
    assert_eq!(left.len(), 30 - ran);
    assert!(left.iter().all(|job| job.attempt == 0), "{left:?}");

    let worker = jobs.worker(test_http()).queue(queue);
    let (_stop, _worker) = spawn(worker.catch_up(CatchUp::disabled()));
    for _ in 0..100 {
        if seen.lock().unwrap().len() >= 30 {
            break;
        }
        clock.sleep(Duration::from_millis(100)).await;
    }
    let mut seen = seen.lock().unwrap().clone();
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 30, "every job ran once");
}

#[cfg(all(feature = "postgres", not(target_arch = "wasm32")))]
#[tokio::test]
async fn a_backlog_catches_up_on_postgres() {
    let Ok(url) = std::env::var("RDA_TEST_POSTGRES_URL") else {
        return;
    };
    let store = rda_postgres::PostgresStore::builder(&url)
        .schema("rda_test_jobs")
        .connect()
        .await
        .unwrap();
    a_backlog_catches_up_on(Store::from_postgres(store)).await;
}

#[cfg(all(feature = "redis", not(target_arch = "wasm32")))]
#[tokio::test]
async fn a_backlog_catches_up_on_redis() {
    let Some(url) = crate::test_redis::url() else {
        return;
    };
    let prefix = crate::test_redis::prefix("catch-up");
    let store = rda_redis::RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    a_backlog_catches_up_on(Store::from_redis(store)).await;
    crate::test_redis::delete_keys(&url, &prefix).await;
}

#[test]
fn unique_keys_stay_apart_and_short() {
    assert_eq!(unique_key("mail", "42"), "mail:42");
    assert_ne!(unique_key("a", "b:c"), unique_key("a:b", "c"));
    let long = |end: &str| unique_key("mail", &format!("{}{end}", "x".repeat(5000)));
    assert_eq!(long("a"), long("a"));
    assert_ne!(long("a"), long("b"));
    assert!(long("a").len() < 100, "{}", long("a"));
}

#[test]
fn jobs_of_the_released_version_are_read_and_written() {
    // What RDA 0.1.1 stored, with and without a partition. Jobs wait in the
    // queue for months: if the form changes, this one must still be read.
    const RELEASED: &[u8] = br#"{"k":"remind","v":2,"a":{"user":"42","note":"hello"}}"#;
    const PARTITION: &[u8] = br#"{"k":"remind","v":2,"p":41,"a":{"user":"42","note":"hello"}}"#;
    let payload = br#"{"user":"42","note":"hello"}"#;
    for (partition, released) in [(None, RELEASED), (Some(41), PARTITION)] {
        assert_eq!(envelope::encode("remind", 2, partition, payload), released);
        assert_eq!(envelope::partition(released), partition);
        let mut bytes = released.to_vec();
        let (name, version, read) = envelope::decode(&mut bytes).unwrap();
        assert_eq!((name.as_str(), version), ("remind", 2));
        assert_eq!(&*read, payload);
    }
}

#[test]
fn bulk_progress_of_the_released_version_is_read_and_written() {
    // The checkpoints RDA 0.1.1 stored: how much is done, how much there is,
    // and the cursor of the next part.
    for (total, released) in [
        (Some(90), &br#"[30,90,"member-30"]"#[..]),
        (None, &br#"[30,null,"member-30"]"#[..]),
    ] {
        let progress = BulkProgress {
            cursor: Some("member-30".to_owned()),
            done: 30,
            total,
        };
        assert_eq!(progress.encode().unwrap(), released);
        assert_eq!(BulkProgress::decode(released).unwrap(), progress);
        let counts = JobProgress::decode(released).unwrap();
        assert_eq!((counts.done, counts.total), (30, total));
    }
}

#[test]
fn a_job_state_reads_as_a_word() {
    let states = [JobState::Scheduled, JobState::Due, JobState::Running];
    assert_eq!(
        states.map(|state| state.to_string()),
        ["scheduled", "due", "running"]
    );
}
