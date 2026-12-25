//! The tokio runtime pieces: clock, tracker, cancellation, jump detection.
#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rda_base::rt::Runtime;
use rda_base::time::{Clock, secs};
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};

#[tokio::test(start_paused = true)]
async fn real_clock_follows_tokio_time() {
    let clock = RealClock::new();
    let start = clock.mono();
    clock.sleep(secs(5)).await;
    assert_eq!(clock.mono() - start, secs(5));
    assert!(
        clock.wall().as_unix_millis() > 1_700_000_000_000,
        "wall time is the system time"
    );
    assert_eq!(clock.epoch().get(), 0);
}

#[tokio::test(start_paused = true)]
async fn sleep_can_be_reset() {
    let clock = RealClock::new();
    let mut sleep = clock.sleep(secs(10));
    sleep.reset(clock.mono() + secs(1));
    sleep.await;
    assert_eq!(clock.mono(), rda_base::time::Mono::ZERO + secs(1));
}

#[tokio::test(start_paused = true)]
async fn shutdown_cancels_and_waits_for_tasks() {
    let clock = RealClock::new();
    let tracker = TaskTracker::new();
    let stopped = Arc::new(AtomicBool::new(false));
    let (flag, cancellation) = (stopped.clone(), tracker.cancellation().child());
    drop(tracker.spawn(async move {
        cancellation.cancelled().await;
        flag.store(true, Ordering::SeqCst);
    }));
    assert_eq!(tracker.len(), 1);
    tracker.shutdown(&clock, secs(5)).await.unwrap();
    assert!(stopped.load(Ordering::SeqCst));
    assert!(tracker.is_empty());
}

#[tokio::test(start_paused = true)]
async fn shutdown_reports_tasks_that_ignore_cancellation() {
    let clock = Arc::new(RealClock::new());
    let tracker = TaskTracker::new();
    let runtime: Arc<dyn Runtime> = Arc::new(TokioRuntime::new(tracker.clone()));
    let sleeper = clock.clone();
    let handle = runtime.spawn(Box::pin(async move { sleeper.sleep(secs(60)).await }));
    let start = clock.mono();
    let error = tracker.shutdown(&*clock, secs(5)).await.unwrap_err();
    assert_eq!(error.remaining, 1);
    assert!(
        error.to_string().contains("1 task(s) did not stop"),
        "{error}"
    );
    assert_eq!(clock.mono() - start, secs(5));
    handle.abort();
    tokio::task::yield_now().await;
    assert!(handle.is_finished());
}

#[tokio::test(start_paused = true)]
async fn the_detector_runs_until_cancelled_without_false_jumps() {
    let clock = RealClock::new();
    let tracker = TaskTracker::new();
    clock.watch(&tracker);
    // Paused tokio time moves mono without moving wall time, which the detector
    // reports as backward jumps; only check that it runs and stops.
    clock.sleep(Duration::from_millis(500)).await;
    assert_eq!(clock.epoch().get(), 0);
    tracker.shutdown(&clock, secs(1)).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn each_runtime_stall_is_reported_with_its_length() {
    use std::sync::Mutex;

    let clock = RealClock::new();
    let tracker = TaskTracker::new();
    let stalls = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&stalls);
    clock.watch_with(&tracker, move |late| seen.lock().unwrap().push(late));
    clock.sleep(Duration::from_millis(3500)).await;
    assert!(stalls.lock().unwrap().is_empty(), "every tick was on time");
    // Time passes without the detector getting its turn, as when a handler
    // blocks the thread: the tick due at 4 s runs at 8.5 s.
    tokio::time::advance(secs(5)).await;
    clock.sleep(Duration::from_millis(100)).await;
    assert_eq!(*stalls.lock().unwrap(), [Duration::from_millis(4500)]);
    assert_eq!(clock.stalls().count, 1);
    tracker.shutdown(&clock, secs(1)).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn supervised_tasks_restart_after_panics_with_backoff() {
    use rda_base::metrics::{self, Registry};
    use std::sync::Mutex;
    use std::sync::atomic::AtomicU32;

    let registry = Arc::new(Registry::new());

    let tracker = TaskTracker::new();
    let clock = Arc::new(RealClock::new());
    let runs = Arc::new(AtomicU32::new(0));
    let reports = Arc::new(Mutex::new(Vec::new()));
    let (counter, seen) = (runs.clone(), reports.clone());
    let _handle = rda_rt::tokio::Supervised::new("worker")
        .backoff(Duration::from_millis(100), secs(1))
        .metrics(registry.clone())
        .on_panic(move |report| {
            seen.lock()
                .unwrap()
                .push((report.panics, report.restart_in, report.message.clone()))
        })
        .spawn(&tracker, clock.clone(), move |cancellation| {
            let run = counter.fetch_add(1, Ordering::SeqCst);
            async move {
                assert!(run >= 2, "run {run} failed");
                cancellation.cancelled().await;
            }
        });
    clock.sleep(secs(1)).await;
    assert_eq!(runs.load(Ordering::SeqCst), 3);
    assert_eq!(
        registry.value(metrics::TASK_RESTARTS_TOTAL, &["worker"]),
        Some(2.0)
    );
    let reports = reports.lock().unwrap().clone();
    assert_eq!(reports.len(), 2);
    assert_eq!(
        (reports[0].0, reports[0].1),
        (1, Duration::from_millis(100))
    );
    assert_eq!(
        (reports[1].0, reports[1].1),
        (2, Duration::from_millis(200))
    );
    assert!(reports[0].2.contains("run 0 failed"), "{:?}", reports[0].2);
    tracker.shutdown(&*clock, secs(1)).await.unwrap();
}
