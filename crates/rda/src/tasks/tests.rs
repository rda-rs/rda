use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda_base::time::{Clock, Mono, Wall, secs};
use rda_rt::test::TestClock;
use tokio::sync::oneshot;

use super::*;
use crate::error::Error;

/// The first page of the dead jobs.
async fn dead_jobs(jobs: &crate::jobs::Jobs) -> Vec<crate::jobs::DeadJob> {
    let page = jobs.list_dead(&crate::jobs::JobFilter::new()).await;
    page.unwrap().items
}

/// A REST client for runs that never reach Discord.
pub(super) fn test_http() -> rda_http::client::Http {
    rda_http::client::Http::new(rda_model::secret::Token::new("token").unwrap())
}

pub(super) const START: i64 = 1_800_000_000_000;

/// The start times of a task's runs, in seconds since [`START`].
pub(super) type Log = Arc<Mutex<Vec<i64>>>;

pub(super) fn seconds(log: &Log) -> Vec<i64> {
    log.lock().unwrap().clone()
}

/// A task that logs its start and then works for `work` (stopping early
/// when asked).
pub(super) fn probe(
    clock: &TestClock,
    log: &Log,
    work: Duration,
) -> impl Fn(TaskCtx) -> BoxFuture<'static, Result> + Send + Sync + 'static {
    let (clock, log) = (clock.clone(), Arc::clone(log));
    move |ctx: TaskCtx| {
        let (clock, log) = (clock.clone(), Arc::clone(&log));
        Box::pin(async move {
            log.lock()
                .unwrap()
                .push((clock.wall().as_unix_millis() - START) / 1000);
            tokio::select! {
                () = clock.sleep(work) => {}
                () = ctx.stopping() => {}
            }
            Ok(())
        })
    }
}

pub(super) fn clock() -> TestClock {
    TestClock::new(Wall::from_unix_millis(START))
}

/// Starts `runner`; send on the returned channel to stop it.
pub(super) fn spawn(runner: Runner) -> (oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
    let (stop, stopped) = oneshot::channel::<()>();
    let handle = tokio::spawn(runner.run(async move {
        let _ = stopped.await;
    }));
    (stop, handle)
}

#[test]
fn only_tasks_without_saved_state_are_renamed_for_a_plugin() {
    let every = || TaskOptions::every(secs(60));
    let merged = |first: TaskOptions, second: TaskOptions| {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let task = |options| Tasks::new().add("forget", options, async |_: TaskCtx| Ok(()));
            let tasks = task(first).merge_plugin(task(second), "music");
            tasks.names().map(str::to_owned).collect::<Vec<_>>()
        }))
        .map_err(|panic| *panic.downcast::<String>().unwrap())
    };
    assert_eq!(
        merged(every(), every()).unwrap(),
        ["forget", "music:forget"]
    );
    // Which of the two came first must not decide where one goes on.
    let cluster = || every().scope(TaskScope::Cluster);
    for (first, second) in [
        (every(), cluster()),
        (cluster(), every()),
        (every(), every().scope(TaskScope::Singleton)),
        (every().scope(TaskScope::Singleton), every()),
    ] {
        let message = merged(first, second).unwrap_err();
        assert!(
            message.contains("`forget`") && message.contains("`music`"),
            "{message}"
        );
    }
}

async fn runs_of(options: TaskOptions, work: Duration, for_: Duration) -> Vec<i64> {
    let clock = clock();
    let log = Log::default();
    let tasks = Tasks::new().add("probe", options, probe(&clock, &log, work));
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(for_).await;
    seconds(&log)
}

#[tokio::test(start_paused = true)]
async fn fixed_rate_tasks_run_at_the_start_and_every_period() {
    let runs = runs_of(TaskOptions::every(secs(10)), secs(3), secs(35)).await;
    assert_eq!(runs, [0, 10, 20, 30]);
    let runs = runs_of(
        TaskOptions::every(secs(10)).start_after(secs(5)),
        secs(3),
        secs(30),
    )
    .await;
    assert_eq!(runs, [5, 15, 25]);
}

#[tokio::test(start_paused = true)]
async fn overlap_policies_decide_what_a_busy_tick_does() {
    let every = || TaskOptions::every(secs(10));
    let skip = runs_of(every(), secs(25), secs(65)).await;
    assert_eq!(skip, [0, 30, 60], "ticks during a run are skipped");
    let queue = runs_of(every().overlap(Overlap::Queue1), secs(25), secs(60)).await;
    assert_eq!(queue, [0, 25, 50], "one tick waits for the run");
    let allow = runs_of(every().overlap(Overlap::Allow), secs(25), secs(35)).await;
    assert_eq!(allow, [0, 10, 20, 30], "runs overlap");
}

#[tokio::test(start_paused = true)]
async fn fixed_delay_tasks_wait_after_each_run() {
    let runs = runs_of(TaskOptions::fixed_delay(secs(10)), secs(3), secs(40)).await;
    assert_eq!(runs, [0, 13, 26, 39]);
}

#[tokio::test(start_paused = true)]
async fn jitter_delays_runs_within_its_bound() {
    let runs = runs_of(
        TaskOptions::every(secs(60)).jitter(secs(10)),
        secs(1),
        secs(130),
    )
    .await;
    assert_eq!(runs.len(), 3);
    for (index, start) in runs.iter().enumerate() {
        let tick = 60 * index as i64;
        assert!((tick..=tick + 10).contains(start), "{runs:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn failing_and_panicking_runs_do_not_stop_the_task() {
    let clock = clock();
    let count = Arc::new(Mutex::new(0));
    let counted = Arc::clone(&count);
    let tasks = Tasks::new().add("flaky", TaskOptions::every(secs(10)), move |_ctx| {
        let count = Arc::clone(&counted);
        async move {
            let n = {
                let mut count = count.lock().unwrap();
                *count += 1;
                *count
            };
            match n {
                1 => Err(Error::internal("first run fails")),
                2 => panic!("second run panics"),
                _ => Ok(()),
            }
        }
    });
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(25)).await;
    assert_eq!(*count.lock().unwrap(), 3);
}

#[tokio::test(start_paused = true)]
async fn failed_runs_are_repeated_and_then_reported() {
    let clock = clock();
    let log = Log::default();
    let reported = Arc::new(Mutex::new(Vec::new()));
    let (seen, now, noted) = (Arc::clone(&log), clock.clone(), Arc::clone(&reported));
    let tasks = Tasks::new()
        .add(
            "sync",
            TaskOptions::every(secs(100)).retry(2, secs(5)),
            move |_ctx| {
                let run = {
                    let mut log = seen.lock().unwrap();
                    log.push((now.wall().as_unix_millis() - START) / 1000);
                    log.len()
                };
                async move {
                    match run {
                        1 | 3 => Err(Error::internal("no answer")),
                        2 => panic!("the second run panics"),
                        // The run at 100 s works the second time.
                        4 => Err(Error::internal("once more")),
                        _ => Ok(()),
                    }
                }
            },
        )
        .on_error(move |failed: TaskErrorCtx| {
            noted
                .lock()
                .unwrap()
                .push(format!("{}: {}", failed.task(), failed.error()));
            async { Ok(()) }
        });
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(190)).await;
    assert_eq!(seconds(&log), [0, 5, 15, 100, 105]);
    assert_eq!(*reported.lock().unwrap(), ["sync: no answer"]);
}

#[tokio::test(start_paused = true)]
async fn a_run_past_its_timeout_fails_and_the_task_goes_on() {
    let clock = clock();
    let log = Log::default();
    let reported = Arc::new(Mutex::new(Vec::new()));
    let noted = Arc::clone(&reported);
    let hangs = probe(&clock, &log, secs(100_000));
    let options = TaskOptions::every(secs(10))
        .timeout(secs(25))
        .retry(1, secs(1));
    let tasks = Tasks::new()
        .add("fetch", options, hangs)
        .on_error(move |failed: TaskErrorCtx| {
            let limit = match failed.error().kind() {
                crate::error::ErrorKind::HandlerTimeout { limit } => Some(*limit),
                _ => None,
            };
            noted.lock().unwrap().push(limit);
            async { Ok(()) }
        });
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(65)).await;
    // 25 s, a pause of 1 s, 25 s again: the next tick after 51 s is at 60 s.
    assert_eq!(seconds(&log), [0, 26, 60]);
    assert_eq!(*reported.lock().unwrap(), [Some(secs(25))]);
}

#[test]
fn a_long_run_is_warned_about_less_and_less_often() {
    let mut long = super::runner::LongRun::default();
    let at = |seconds: u64| Mono::from_nanos(seconds * 1_000_000_000);
    assert_eq!(long.next(None, at(0), secs(10)), None, "nothing runs");
    assert_eq!(long.next(Some(1), at(5), secs(10)), Some(at(15)));
    assert_eq!(long.next(Some(1), at(9), secs(10)), Some(at(15)));
    assert_eq!(long.warned(at(15)), secs(10));
    assert_eq!(long.next(Some(1), at(15), secs(10)), Some(at(25)));
    assert_eq!(long.warned(at(25)), secs(20));
    assert_eq!(long.next(Some(1), at(25), secs(10)), Some(at(45)));
    // Another run started.
    assert_eq!(long.next(Some(2), at(50), secs(10)), Some(at(60)));
}

#[test]
#[should_panic(expected = "`retry`")]
fn cluster_tasks_refuse_retries() {
    let options = TaskOptions::every(secs(60))
        .scope(TaskScope::Cluster)
        .retry(1, secs(1));
    let _ = Tasks::new().add("weekly", options, |_| async { Ok(()) });
}

#[tokio::test(start_paused = true)]
async fn tasks_send_at_background_priority_by_default() {
    use rda_http::client::Priority;

    let clock = clock();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let noted = Arc::clone(&seen);
    let tasks = Tasks::new().add("note", TaskOptions::every(secs(60)), move |_ctx| {
        let noted = Arc::clone(&noted);
        async move {
            noted.lock().unwrap().push(Priority::current());
            Ok(())
        }
    });
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(1)).await;
    assert_eq!(*seen.lock().unwrap(), [Some(Priority::Background)]);
}

#[tokio::test(start_paused = true)]
async fn shutdown_signals_runs_and_drops_those_past_the_grace() {
    let clock = clock();
    let log = Log::default();
    let stubborn = Log::default();
    let finished = Arc::clone(&stubborn);
    let wall = clock.clone();
    let tasks = Tasks::new()
        .add(
            "polite",
            TaskOptions::every(secs(60)),
            probe(&clock, &log, secs(600)),
        )
        .add("stubborn", TaskOptions::every(secs(60)), move |_ctx| {
            let (finished, clock) = (Arc::clone(&finished), wall.clone());
            async move {
                clock.sleep(secs(600)).await;
                finished.lock().unwrap().push(0);
                Ok(())
            }
        });
    let (stop, runner) = spawn(
        tasks
            .runner(Arc::new(clock.clone()), test_http())
            .shutdown_grace(secs(5)),
    );
    clock.sleep(secs(1)).await;
    let before = clock.mono();
    stop.send(()).unwrap();
    runner.await.unwrap();
    let took = clock.mono().saturating_duration_since(before);
    assert_eq!(seconds(&log), [0]);
    assert!(
        took >= secs(5) && took < secs(6),
        "waited the grace: {took:?}"
    );
    assert!(
        stubborn.lock().unwrap().is_empty(),
        "the stubborn run was dropped"
    );
}

#[tokio::test(start_paused = true)]
async fn guard_fails_once_the_runner_stops() {
    let clock = clock();
    let outcome = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&outcome);
    let tasks = Tasks::new().add("loop", TaskOptions::every(secs(60)), move |ctx: TaskCtx| {
        let seen = Arc::clone(&seen);
        async move {
            ctx.guard().await?;
            ctx.stopping().await;
            let error = ctx.guard().await.unwrap_err();
            *seen.lock().unwrap() = Some(error.to_string());
            Ok(())
        }
    });
    let (stop, runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(1)).await;
    stop.send(()).unwrap();
    runner.await.unwrap();
    let message = outcome.lock().unwrap().clone().unwrap();
    assert!(message.contains("stopping"), "{message}");
}

#[tokio::test(start_paused = true)]
async fn now_reads_the_runner_clock() {
    let clock = clock();
    let seen = Arc::new(Mutex::new(None));
    let record = Arc::clone(&seen);
    let tasks = Tasks::new().add("time", TaskOptions::every(secs(60)), move |ctx: TaskCtx| {
        let record = Arc::clone(&record);
        async move {
            *record.lock().unwrap() = Some(ctx.now());
            Ok(())
        }
    });
    let (stop, runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(1)).await;
    stop.send(()).unwrap();
    runner.await.unwrap();
    let now = seen.lock().unwrap().unwrap();
    assert_eq!(now.as_unix_millis(), START);
}

#[test]
#[should_panic(expected = "two tasks are named `twice`")]
fn task_names_are_unique() {
    let run = |_ctx: TaskCtx| async { Ok(()) };
    let _ = Tasks::new()
        .add("twice", TaskOptions::every(secs(1)), run)
        .add("twice", TaskOptions::every(secs(1)), run);
}

#[test]
fn unusable_options_are_refused() {
    let run = |_ctx: TaskCtx| async { Ok(()) };
    for (name, options, message) in [
        ("bad name", TaskOptions::every(secs(1)), "is invalid"),
        ("zero", TaskOptions::every(Duration::ZERO), "period is zero"),
        (
            "delay",
            TaskOptions::fixed_delay(secs(1)).overlap(Overlap::Allow),
            "never overlaps",
        ),
    ] {
        let add = std::panic::AssertUnwindSafe(|| Tasks::new().add(name, options, run));
        let panic = std::panic::catch_unwind(add).unwrap_err();
        let text = panic.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(text.contains(message), "{text}");
    }
}

/// What a singleton probe saw: (process, seconds since start, fence).
type Seen = Arc<Mutex<Vec<(&'static str, i64, Option<u64>)>>>;

/// A singleton task that records each run with its fence, then works in
/// a guarded loop until told to stop; the reason it stopped goes to
/// `ended`.
fn singleton_probe(
    clock: &TestClock,
    process: &'static str,
    seen: &Seen,
    ended: &Arc<Mutex<Vec<String>>>,
) -> impl Fn(TaskCtx) -> BoxFuture<'static, Result> + Send + Sync + 'static {
    let (clock, seen, ended) = (clock.clone(), Arc::clone(seen), Arc::clone(ended));
    move |ctx: TaskCtx| {
        let (clock, seen, ended) = (clock.clone(), Arc::clone(&seen), Arc::clone(&ended));
        Box::pin(async move {
            let at = (clock.wall().as_unix_millis() - START) / 1000;
            seen.lock().unwrap().push((process, at, ctx.fence()));
            loop {
                if let Err(error) = ctx.guard().await {
                    ended.lock().unwrap().push(error.to_string());
                    return Ok(());
                }
                tokio::select! {
                    () = clock.sleep(secs(1)) => {}
                    () = ctx.stopping() => {}
                }
            }
        })
    }
}

fn singleton_runner(
    clock: &TestClock,
    store: &crate::store::Store,
    process: &'static str,
    seen: &Seen,
    ended: &Arc<Mutex<Vec<String>>>,
) -> Runner {
    Tasks::new()
        .add(
            "poller",
            TaskOptions::every(secs(60)).scope(TaskScope::Singleton),
            singleton_probe(clock, process, seen, ended),
        )
        .runner(Arc::new(clock.clone()), test_http())
        .store(store.clone())
}

#[tokio::test(start_paused = true)]
async fn a_singleton_runs_in_one_process_and_moves_on_shutdown() {
    let clock = clock();
    let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let (seen, ended) = (Seen::default(), Arc::default());
    let (stop_a, a) = spawn(singleton_runner(&clock, &store, "a", &seen, &ended));
    clock.sleep(secs(1)).await;
    let (_stop_b, _b) = spawn(singleton_runner(&clock, &store, "b", &seen, &ended));
    clock.sleep(secs(60)).await;
    assert_eq!(*seen.lock().unwrap(), [("a", 0, Some(1))], "b waits");
    stop_a.send(()).unwrap();
    a.await.unwrap();
    // The lease was given up: b takes it at its next try (within half a
    // TTL) and runs with a higher fence.
    clock.sleep(secs(10)).await;
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!((seen[1].0, seen[1].2), ("b", Some(2)));
    assert!((61..=70).contains(&seen[1].1), "{seen:?}");
    let lease = store.leases().current("rda:task:poller").await.unwrap();
    assert_eq!(lease.map(|lease| lease.fence), Some(2));
}

#[tokio::test(start_paused = true)]
async fn a_singleton_that_loses_its_lease_stops_its_run() {
    let clock = clock();
    let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let (seen, ended) = (Seen::default(), Arc::<Mutex<Vec<String>>>::default());
    let (_stop, _a) = spawn(singleton_runner(&clock, &store, "a", &seen, &ended));
    clock.sleep(secs(1)).await;
    // Someone else takes the lease over (as after a store failover).
    let leases = store.leases();
    let held = leases.current("rda:task:poller").await.unwrap().unwrap();
    leases.release(&held).await.unwrap();
    let thief = leases
        .acquire("rda:task:poller", "thief", secs(600))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(thief.fence, 2);
    // The holder's next renewal (a third of the TTL) fails.
    clock.sleep(secs(6)).await;
    let ended = ended.lock().unwrap().clone();
    assert_eq!(ended.len(), 1);
    assert!(ended[0].contains("lost the singleton"), "{ended:?}");
}

#[tokio::test(start_paused = true)]
async fn a_suspended_singleton_finds_out_before_acting() {
    let clock = clock();
    let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let (seen, ended) = (Seen::default(), Arc::<Mutex<Vec<String>>>::default());
    let (_stop, _a) = spawn(singleton_runner(&clock, &store, "a", &seen, &ended));
    clock.sleep(secs(2)).await;
    // The machine sleeps past the lease: the guard of the next loop step
    // fails without waiting for the renewal loop.
    clock.suspend(secs(20));
    clock.sleep(secs(1)).await;
    let ended = ended.lock().unwrap().clone();
    assert_eq!(ended.len(), 1, "{ended:?}");
    assert!(ended[0].contains("lost the singleton"), "{ended:?}");
}

#[tokio::test(start_paused = true)]
async fn singletons_without_a_store_do_not_run() {
    let clock = clock();
    let log = Log::default();
    let tasks = Tasks::new().add(
        "lonely",
        TaskOptions::every(secs(10)).scope(TaskScope::Singleton),
        probe(&clock, &log, secs(1)),
    );
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(30)).await;
    assert!(seconds(&log).is_empty());
}

/// What cluster task runs saw: (process, scheduled for, missed).
type Occurred = Arc<Mutex<Vec<(&'static str, i64, u64)>>>;

/// One simulated process of a clustered bot: a task runner and a job
/// worker on a store shared with the others.
struct Process {
    stop_runner: oneshot::Sender<()>,
    runner: tokio::task::JoinHandle<()>,
    stop_worker: oneshot::Sender<()>,
    worker: tokio::task::JoinHandle<()>,
}

impl Process {
    fn start(
        clock: &TestClock,
        store: &crate::store::Store,
        name: &'static str,
        options: TaskOptions,
        occurred: &Occurred,
    ) -> Self {
        let occurred = Arc::clone(occurred);
        let tasks = Tasks::new().add("report", options, move |ctx: TaskCtx| {
            let occurred = Arc::clone(&occurred);
            async move {
                let at = (ctx.scheduled_for().as_unix_millis() - START) / 1000;
                occurred.lock().unwrap().push((name, at, ctx.missed()));
                Ok(())
            }
        });
        let jobs = crate::jobs::Jobs::new(store.clone()).register(tasks.occurrences());
        let (stop_worker, stopped) = oneshot::channel::<()>();
        let worker = tokio::spawn(jobs.worker(test_http()).run(async move {
            let _ = stopped.await;
        }));
        let (stop_runner, runner) = spawn(
            tasks
                .runner(Arc::new(clock.clone()), test_http())
                .jobs(jobs),
        );
        Self {
            stop_runner,
            runner,
            stop_worker,
            worker,
        }
    }

    async fn stop(self) {
        self.stop_runner.send(()).unwrap();
        self.runner.await.unwrap();
        self.stop_worker.send(()).unwrap();
        self.worker.await.unwrap();
    }
}

fn cluster(every: Duration) -> TaskOptions {
    TaskOptions::every(every).scope(TaskScope::Cluster)
}

#[tokio::test(start_paused = true)]
async fn cluster_occurrences_run_once_across_processes() {
    let clock = clock();
    let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let occurred = Occurred::default();
    let a = Process::start(&clock, &store, "a", cluster(secs(60)), &occurred);
    let b = Process::start(&clock, &store, "b", cluster(secs(60)), &occurred);
    clock.sleep(secs(305)).await;
    let mut times: Vec<i64> = occurred.lock().unwrap().iter().map(|run| run.1).collect();
    times.sort_unstable();
    assert_eq!(
        times,
        [60, 120, 180, 240, 300],
        "{:?}",
        occurred.lock().unwrap()
    );
    a.stop().await;
    b.stop().await;
}

#[tokio::test(start_paused = true)]
async fn an_occurrence_whose_scheduler_died_is_not_lost() {
    let clock = clock();
    let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    clock.sleep(secs(61)).await;
    // A process claimed the occurrence at 60 s and died before it enqueued
    // the job. The task's period is shorter than the time others wait
    // before they step in.
    let record = format!("{} 0 0", START + 60_000).into_bytes();
    store
        .kv()
        .put(
            "rda:task:report:last",
            record,
            None,
            rda_store::Expect::Absent,
        )
        .await
        .unwrap();
    let occurred = Occurred::default();
    let a = Process::start(&clock, &store, "a", cluster(secs(10)), &occurred);
    let b = Process::start(&clock, &store, "b", cluster(secs(10)), &occurred);
    clock.sleep(secs(45)).await;
    let mut runs: Vec<(i64, u64)> = occurred
        .lock()
        .unwrap()
        .iter()
        .map(|run| (run.1, run.2))
        .collect();
    runs.sort_unstable();
    assert_eq!(runs, [(60, 0), (90, 2), (100, 0)], "nothing is lost");
    a.stop().await;
    b.stop().await;
}

#[tokio::test(start_paused = true)]
async fn occurrences_registered_twice_run_the_tasks_of_both() {
    let clock = clock();
    let log = Occurred::default();
    let set = |name: &'static str, tag: &'static str| {
        let log = Arc::clone(&log);
        let options = TaskOptions::every(secs(60)).scope(TaskScope::Cluster);
        Tasks::new().add(name, options, move |_ctx: TaskCtx| {
            log.lock().unwrap().push((tag, 0, 0));
            async { Ok(()) }
        })
    };
    let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let (own, other) = (set("clean-up", "own"), set("clean-up", "other"));
    let more = crate::jobs::Jobs::new(store.clone())
        .register(other.occurrences())
        .register(set("charts", "charts").occurrences());
    let jobs = crate::jobs::Jobs::new(store)
        .register(own.occurrences())
        .merge(more);
    let (_stop, stopped) = oneshot::channel::<()>();
    let _worker = tokio::spawn(jobs.worker(test_http()).run(async move {
        let _ = stopped.await;
    }));
    for name in ["clean-up", "charts"] {
        jobs.enqueue_as::<TaskOccurrences>((name.into(), START, 0))
            .await
            .unwrap();
        clock.sleep(secs(5)).await;
    }
    let ran: Vec<_> = log.lock().unwrap().iter().map(|run| run.0).collect();
    assert_eq!(ran, ["own", "charts"]);
}

#[test]
fn a_renamed_task_keeps_the_control_the_plugin_has() {
    let options = TaskOptions::every(secs(60));
    let run = async |_ctx: TaskCtx| Ok(());
    let own = Tasks::new().add("clean-up", options.clone(), run);
    let plugin = Tasks::new().add("clean-up", options, run);
    let control = plugin.get("clean-up").unwrap();
    let merged = own.merge_plugin(plugin, "music");
    control.pause().unwrap();
    assert!(merged.get("music:clean-up").unwrap().is_paused());
    assert!(!merged.get("clean-up").unwrap().is_paused());
}

#[tokio::test(start_paused = true)]
async fn an_occurrence_of_a_task_unknown_here_waits_for_a_process_that_knows_it() {
    let clock = clock();
    let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let jobs = crate::jobs::Jobs::new(store).register(Tasks::new().occurrences());
    jobs.enqueue_as::<TaskOccurrences>(("newer".into(), START, 0))
        .await
        .unwrap();
    let (_stop, stopped) = oneshot::channel::<()>();
    let _worker = tokio::spawn(jobs.worker(test_http()).run(async move {
        let _ = stopped.await;
    }));
    clock.sleep(secs(600)).await;
    let filter = crate::jobs::JobFilter::new();
    let waiting = jobs.list(&filter).await.unwrap().items;
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert!(dead_jobs(&jobs).await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn missed_cluster_occurrences_follow_the_misfire_policy() {
    for (misfire, expected) in [
        (TaskMisfire::Coalesce, vec![(60, 0), (660, 9)]),
        (TaskMisfire::Skip, vec![(60, 0), (660, 0)]),
        (
            TaskMisfire::FireAll { max: 2 },
            vec![(60, 0), (600, 0), (660, 0)],
        ),
    ] {
        let clock = clock();
        let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
        let occurred = Occurred::default();
        let options = cluster(secs(60)).misfire(misfire);
        let a = Process::start(&clock, &store, "a", options.clone(), &occurred);
        clock.sleep(secs(61)).await;
        a.stop().await;
        // Nobody runs for ten minutes; then a new process starts.
        clock.advance(secs(600)).await;
        let b = Process::start(&clock, &store, "b", options, &occurred);
        clock.sleep(secs(5)).await;
        let mut runs: Vec<(i64, u64)> = occurred
            .lock()
            .unwrap()
            .iter()
            .map(|run| (run.1, run.2))
            .collect();
        runs.sort_unstable();
        assert_eq!(runs, expected, "{misfire:?}");
        b.stop().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_changed_cluster_schedule_starts_from_now() {
    let clock = clock();
    let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let occurred = Occurred::default();
    let a = Process::start(&clock, &store, "a", cluster(secs(3600)), &occurred);
    clock.sleep(secs(600)).await;
    a.stop().await;
    // The new build runs the task every minute: the ten minutes before it
    // were never planned.
    let b = Process::start(&clock, &store, "b", cluster(secs(60)), &occurred);
    clock.sleep(secs(5)).await;
    assert!(occurred.lock().unwrap().is_empty());
    clock.sleep(secs(60)).await;
    b.stop().await;
    // The same schedule after a gap: that occurrence was missed.
    clock.advance(secs(120)).await;
    let c = Process::start(&clock, &store, "c", cluster(secs(60)), &occurred);
    clock.sleep(secs(5)).await;
    assert_eq!(*occurred.lock().unwrap(), [("b", 660, 0), ("c", 780, 1)]);
    c.stop().await;
}

#[tokio::test(start_paused = true)]
async fn cluster_tasks_without_registered_jobs_do_not_run() {
    let clock = clock();
    let log = Log::default();
    let tasks = Tasks::new().add("report", cluster(secs(10)), probe(&clock, &log, secs(1)));
    let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let jobs = crate::jobs::Jobs::new(store);
    let (_stop, _runner) = spawn(
        tasks
            .runner(Arc::new(clock.clone()), test_http())
            .jobs(jobs),
    );
    clock.sleep(secs(30)).await;
    assert!(seconds(&log).is_empty());
}

#[test]
fn cluster_options_are_checked() {
    let run = |_ctx: TaskCtx| async { Ok(()) };
    for (options, message) in [
        (
            TaskOptions::fixed_delay(secs(1)).scope(TaskScope::Cluster),
            "not `fixed_delay`",
        ),
        (cluster(secs(1)).start_after(secs(1)), "do not apply"),
    ] {
        let add = std::panic::AssertUnwindSafe(|| Tasks::new().add("cluster", options, run));
        let panic = std::panic::catch_unwind(add).unwrap_err();
        let text = panic.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(text.contains(message), "{text}");
    }
}

#[cfg(feature = "cron")]
#[tokio::test(start_paused = true)]
async fn cron_tasks_run_at_matching_wall_times() {
    // Every 20 seconds of the minute, in UTC.
    let cron = Cron::new("*/20 * * * * *", "UTC").unwrap();
    let runs = runs_of(TaskOptions::cron(cron.clone()), secs(1), secs(65)).await;
    assert_eq!(runs, [20, 40, 60]);
    // A forward wall clock step (25 s to 125 s): the times it stepped
    // over are skipped, the next one (140 s) runs on time.
    let clock = clock();
    let log = Log::default();
    let tasks = Tasks::new().add(
        "cron",
        TaskOptions::cron(cron),
        probe(&clock, &log, secs(1)),
    );
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(25)).await;
    clock.jump_wall(rda_base::time::JumpKind::Forward, secs(100));
    clock.sleep(secs(20)).await;
    assert_eq!(seconds(&log), [20, 140]);
}

#[cfg(feature = "cron")]
#[tokio::test(start_paused = true)]
async fn a_clock_set_far_back_does_not_silence_cron_tasks() {
    let every_minute = || TaskOptions::cron(Cron::new("0 * * * * *", "UTC").unwrap());
    let clock = clock();
    let log = Log::default();
    let tasks = Tasks::new().add("cron", every_minute(), probe(&clock, &log, secs(1)));
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let occurred = Occurred::default();
    let options = every_minute().scope(TaskScope::Cluster);
    let a = Process::start(&clock, &store, "a", options, &occurred);
    clock.sleep(secs(65)).await;
    // From 1:05 to an hour earlier.
    clock.jump_wall(rda_base::time::JumpKind::Backward, secs(3600));
    clock.sleep(secs(125)).await;
    assert_eq!(seconds(&log), [60, -3480, -3420]);
    let times: Vec<i64> = occurred.lock().unwrap().iter().map(|run| run.1).collect();
    assert_eq!(times, [60, -3480, -3420]);
    a.stop().await;

    // A small correction repeats no time.
    let log = Log::default();
    let clock = self::clock();
    let tasks = Tasks::new().add("cron", every_minute(), probe(&clock, &log, secs(1)));
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(65)).await;
    clock.jump_wall(rda_base::time::JumpKind::Backward, secs(10));
    clock.sleep(secs(70)).await;
    assert_eq!(seconds(&log), [60, 120]);
}

#[cfg(feature = "cron")]
#[tokio::test(start_paused = true)]
async fn cluster_cron_occurrences_run_once() {
    let clock = clock();
    let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let occurred = Occurred::default();
    let options = TaskOptions::cron(Cron::new("0 * * * * *", "Europe/Berlin").unwrap())
        .scope(TaskScope::Cluster);
    let a = Process::start(&clock, &store, "a", options.clone(), &occurred);
    let b = Process::start(&clock, &store, "b", options, &occurred);
    clock.sleep(secs(185)).await;
    let mut times: Vec<i64> = occurred.lock().unwrap().iter().map(|run| run.1).collect();
    times.sort_unstable();
    assert_eq!(times, [60, 120, 180]);
    a.stop().await;
    b.stop().await;
}

/// A task that does nothing, named `NAME`.
struct Idle<const N: u8>;

impl<const N: u8> TaskHandler for Idle<N> {
    const NAME: &'static str = ["first", "second", "third"][N as usize];

    fn options(&self) -> TaskOptions {
        TaskOptions::every(secs(60))
    }

    fn run(&self, _ctx: TaskCtx) -> BoxFuture<'static, Result> {
        Box::pin(async { Ok(()) })
    }
}

#[test]
fn tasks_come_one_by_one_in_tuples_or_as_registries() {
    let registry = Tasks::new().register(Idle::<2>);
    let tasks = (Idle::<0>, (Idle::<1>, registry)).add_to(Tasks::new());
    assert_eq!(
        tasks.names().collect::<Vec<_>>(),
        ["first", "second", "third"]
    );
}

#[test]
#[should_panic(expected = "two tasks are named `first`")]
fn merged_tasks_keep_names_unique() {
    let _ = (Idle::<0>, Tasks::new().register(Idle::<0>)).add_to(Tasks::new());
}

#[tokio::test]
async fn task_contexts_run_the_outgoing_middleware_of_their_shared_values() {
    use crate::ext::AsHttp as _;
    use crate::middleware::{self, OutgoingMiddleware, point};

    let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    let ctx = |states: crate::interaction::ctx::States| {
        let run = super::ctx::Run {
            scheduled_for: Wall::from_unix_millis(0),
            late_by: Duration::ZERO,
            missed: 0,
        };
        let stop = rda_rt::tokio::Cancellation::new();
        TaskCtx::new(
            "report".into(),
            run,
            stop,
            test_http(),
            states,
            None,
            Arc::clone(&clock),
        )
    };

    // A runner started by hand has no middleware.
    assert!(ctx(Default::default()).outgoing_middleware().is_none());

    // An empty chain is skipped like in the handler contexts.
    let empty = crate::interaction::router::Router::new(Arc::clone(&clock));
    let mut states = empty.states();
    states.insert(OutgoingMiddleware(
        empty.middleware_chain::<point::Outgoing>(),
    ));
    assert!(ctx(states).outgoing_middleware().is_none());

    let router = crate::interaction::router::Router::new(Arc::clone(&clock)).middleware(
        middleware::outgoing(async |reply: crate::builders::Reply, next| next.run(reply).await),
    );
    let mut states = router.states();
    states.insert(OutgoingMiddleware(
        router.middleware_chain::<point::Outgoing>(),
    ));
    assert!(ctx(states).outgoing_middleware().is_some());
}

#[tokio::test(start_paused = true)]
async fn counted_tasks_stop_after_their_runs_between_their_hooks() {
    let clock = clock();
    let log = Log::default();
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let (before, after) = (Arc::clone(&events), Arc::clone(&events));
    let waiting = clock.clone();
    let options = TaskOptions::every(secs(10))
        .start_after(secs(5))
        .count(3)
        .before(move |_ctx: TaskCtx| {
            let (before, waiting) = (Arc::clone(&before), waiting.clone());
            async move {
                waiting.sleep(secs(2)).await;
                before.lock().unwrap().push("before".to_owned());
                Ok(())
            }
        })
        .after(move |ctx: TaskCtx| {
            let after = Arc::clone(&after);
            async move {
                after
                    .lock()
                    .unwrap()
                    .push(format!("after, stopping: {}", ctx.is_stopping()));
                Ok(())
            }
        });
    let tasks = Tasks::new().add("probe", options, probe(&clock, &log, secs(1)));
    let control = tasks.get("probe").unwrap();
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(60)).await;
    // The schedule starts once the `before` hook returns.
    assert_eq!(seconds(&log), [7, 17, 27]);
    assert_eq!(
        *events.lock().unwrap(),
        ["before", "after, stopping: false"]
    );
    assert!(control.is_finished());
    assert_eq!(control.runs(), 3);
    assert_eq!(control.run_now(), Err(TaskControlError::NotRunning));
}

#[tokio::test(start_paused = true)]
async fn after_hooks_run_at_shutdown_and_failed_before_hooks_stop_the_task() {
    let clock = clock();
    let log = Log::default();
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let after = Arc::clone(&events);
    let tasks = Tasks::new()
        .add(
            "steady",
            TaskOptions::every(secs(10)).after(move |_ctx: TaskCtx| {
                let after = Arc::clone(&after);
                async move {
                    after.lock().unwrap().push("after".to_owned());
                    Ok(())
                }
            }),
            async |_ctx: TaskCtx| Ok(()),
        )
        .add(
            "broken",
            TaskOptions::every(secs(10))
                .before(async |_ctx: TaskCtx| Err(Error::internal("not ready"))),
            probe(&clock, &log, secs(1)),
        );
    let (stop, runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(15)).await;
    assert!(seconds(&log).is_empty(), "the broken task never runs");
    assert!(tasks.get("broken").unwrap().is_finished());
    assert!(events.lock().unwrap().is_empty());
    stop.send(()).unwrap();
    runner.await.unwrap();
    assert_eq!(*events.lock().unwrap(), ["after"]);
    assert_eq!(tasks.get("steady").unwrap().runs(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_panic_of_a_hook_counts_as_its_failure() {
    let clock = clock();
    let log = Log::default();
    // One panics when it is called, the other while it runs.
    let tasks = Tasks::new()
        .add(
            "early",
            TaskOptions::every(secs(10)).before(|_ctx: TaskCtx| {
                panic!("no such setting");
                #[allow(unreachable_code)]
                async {
                    Ok(())
                }
            }),
            probe(&clock, &log, secs(1)),
        )
        .add(
            "late",
            TaskOptions::every(secs(10)).before(async |_ctx: TaskCtx| panic!("no such file")),
            probe(&clock, &log, secs(1)),
        )
        .add(
            "steady",
            TaskOptions::every(secs(10)).after(async |_ctx: TaskCtx| panic!("no such table")),
            async |_ctx: TaskCtx| Ok(()),
        );
    let (stop, runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(15)).await;
    assert!(seconds(&log).is_empty(), "neither task runs");
    assert!(tasks.get("early").unwrap().is_finished());
    assert!(tasks.get("late").unwrap().is_finished());
    assert!(!tasks.get("steady").unwrap().is_finished());
    stop.send(()).unwrap();
    runner.await.unwrap();
}

#[test]
fn counts_and_hooks_are_checked() {
    let run = |_ctx: TaskCtx| async { Ok(()) };
    let hook = async |_ctx: TaskCtx| Ok(());
    for (options, message) in [
        (TaskOptions::every(secs(1)).count(0), "count is zero"),
        (
            TaskOptions::every(secs(60))
                .scope(TaskScope::Cluster)
                .after(hook),
            "do not apply",
        ),
    ] {
        let add = std::panic::AssertUnwindSafe(|| Tasks::new().add("checked", options, run));
        let panic = std::panic::catch_unwind(add).unwrap_err();
        let text = panic.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(text.contains(message), "{text}");
    }
}
