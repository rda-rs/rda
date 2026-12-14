use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda_base::time::{Clock, Wall, secs};
use rda_rt::test::TestClock;
use tokio::sync::oneshot;

use super::*;
use crate::error::Error;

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

async fn runs_of(options: TaskOptions, work: Duration, for_: Duration) -> Vec<i64> {
    let clock = clock();
    let log = Log::default();
    let tasks = Tasks::new().add("probe", options, probe(&clock, &log, work));
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone())));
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
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone())));
    clock.sleep(secs(25)).await;
    assert_eq!(*count.lock().unwrap(), 3);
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
            .runner(Arc::new(clock.clone()))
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
    let (stop, runner) = spawn(tasks.runner(Arc::new(clock.clone())));
    clock.sleep(secs(1)).await;
    stop.send(()).unwrap();
    runner.await.unwrap();
    let message = outcome.lock().unwrap().clone().unwrap();
    assert!(message.contains("stopping"), "{message}");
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
        let panic = std::panic::catch_unwind(|| Tasks::new().add(name, options, run)).unwrap_err();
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
            TaskOptions::every(secs(60)).singleton(),
            singleton_probe(clock, process, seen, ended),
        )
        .runner(Arc::new(clock.clone()))
        .store(store.clone())
}

#[tokio::test(start_paused = true)]
async fn a_singleton_runs_in_one_process_and_moves_on_shutdown() {
    let clock = clock();
    let store = crate::store::Store::memory(Arc::new(clock.clone()));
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
    let store = crate::store::Store::memory(Arc::new(clock.clone()));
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
    let store = crate::store::Store::memory(Arc::new(clock.clone()));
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
        TaskOptions::every(secs(10)).singleton(),
        probe(&clock, &log, secs(1)),
    );
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone())));
    clock.sleep(secs(30)).await;
    assert!(seconds(&log).is_empty());
}
