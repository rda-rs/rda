use std::sync::{Arc, Mutex};

use rda_base::time::{Clock, secs};

use super::super::tests::{Log, START, clock, probe, seconds, spawn, test_http};
use super::super::{TaskCtx, TaskOptions, TaskScope, Tasks, Trigger};
use super::TaskControlError;
use crate::context::Context;

#[tokio::test(start_paused = true)]
async fn paused_tasks_skip_their_ticks_until_resumed() {
    let clock = clock();
    let log = Log::default();
    let tasks = Tasks::new().add(
        "probe",
        TaskOptions::every(secs(10)),
        probe(&clock, &log, secs(1)),
    );
    let control = tasks.get("probe").unwrap();
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(15)).await;
    let next = control.next_run().unwrap();
    assert_eq!(next.as_unix_millis() - START, 20_000);
    control.pause().unwrap();
    assert!(control.is_paused());
    assert_eq!(control.next_run(), None);
    clock.sleep(secs(20)).await;
    control.resume().unwrap();
    clock.sleep(secs(20)).await;
    assert_eq!(seconds(&log), [0, 10, 40, 50]);
    assert_eq!(control.runs(), 4);
}

#[tokio::test(start_paused = true)]
async fn run_now_adds_a_run_and_waits_for_a_running_one() {
    let clock = clock();
    let log = Log::default();
    let tasks = Tasks::new().add(
        "probe",
        TaskOptions::every(secs(60)),
        probe(&clock, &log, secs(20)),
    );
    let control = tasks.get("probe").unwrap();
    assert_eq!(control.run_now(), Err(TaskControlError::NotRunning));
    let (stop, runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(10)).await;
    // A run is going: the extra one waits for it, and requests merge.
    control.run_now().unwrap();
    control.run_now().unwrap();
    clock.sleep(secs(35)).await;
    // Idle: it starts at once, even when paused.
    control.pause().unwrap();
    control.run_now().unwrap();
    clock.sleep(secs(1)).await;
    assert_eq!(seconds(&log), [0, 20, 45]);
    stop.send(()).unwrap();
    runner.await.unwrap();
    assert_eq!(control.run_now(), Err(TaskControlError::NotRunning));
    assert_eq!(control.next_run(), None);
}

#[tokio::test(start_paused = true)]
async fn a_new_period_counts_from_the_last_tick() {
    let clock = clock();
    let log = Log::default();
    let tasks = Tasks::new().add(
        "probe",
        TaskOptions::every(secs(60)),
        probe(&clock, &log, secs(1)),
    );
    let control = tasks.get("probe").unwrap();
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(5)).await;
    control.set_every(secs(10)).unwrap();
    assert_eq!(control.schedule(), Trigger::Every(secs(10)));
    clock.sleep(secs(30)).await;
    // A period that has passed already runs at once.
    control.set_every(secs(3)).unwrap();
    clock.sleep(secs(1)).await;
    assert_eq!(seconds(&log), [0, 10, 20, 30, 35]);
    assert_eq!(
        control.set_every(secs(0)),
        Err(TaskControlError::ZeroPeriod)
    );
}

#[tokio::test(start_paused = true)]
async fn fixed_delay_tasks_keep_their_kind_with_a_new_delay() {
    let clock = clock();
    let log = Log::default();
    let tasks = Tasks::new().add(
        "probe",
        TaskOptions::fixed_delay(secs(10)),
        probe(&clock, &log, secs(2)),
    );
    let control = tasks.get("probe").unwrap();
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(1)).await;
    control.set_every(secs(20)).unwrap();
    assert_eq!(control.schedule(), Trigger::FixedDelay(secs(20)));
    clock.sleep(secs(40)).await;
    assert_eq!(seconds(&log), [0, 22]);
    #[cfg(feature = "cron")]
    assert_eq!(
        control.set_cron(super::super::Cron::new("* * * * *", "UTC").unwrap()),
        Err(TaskControlError::FixedDelay)
    );
}

#[cfg(feature = "cron")]
#[tokio::test(start_paused = true)]
async fn fixed_rate_tasks_can_follow_a_cron_pattern() {
    let clock = clock();
    let log = Log::default();
    let tasks = Tasks::new().add(
        "probe",
        TaskOptions::every(secs(3600)),
        probe(&clock, &log, secs(1)),
    );
    let control = tasks.get("probe").unwrap();
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(1)).await;
    // START is 08:00:00 UTC; every full minute from now on.
    control
        .set_cron(super::super::Cron::new("* * * * *", "UTC").unwrap())
        .unwrap();
    clock.sleep(secs(130)).await;
    assert_eq!(seconds(&log), [0, 60, 120]);
}

#[test]
fn cluster_tasks_cannot_be_controlled_from_one_process() {
    let tasks = Tasks::new().add(
        "report",
        TaskOptions::every(secs(3600)).scope(TaskScope::Cluster),
        async |_ctx: TaskCtx| Ok(()),
    );
    let control = tasks.get("report").unwrap();
    assert_eq!(control.pause(), Err(TaskControlError::Cluster));
    assert_eq!(control.run_now(), Err(TaskControlError::Cluster));
    assert_eq!(control.set_every(secs(60)), Err(TaskControlError::Cluster));
    assert!(!control.is_paused());
    assert!(tasks.get("missing").is_none());
}

#[tokio::test(start_paused = true)]
async fn runs_reach_the_controls_of_their_tasks() {
    let clock = clock();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let tasks = Tasks::new().add(
        "count",
        TaskOptions::every(secs(10)),
        move |ctx: TaskCtx| {
            let record = Arc::clone(&record);
            async move {
                let control = ctx.tasks().get(ctx.name()).unwrap();
                record.lock().unwrap().push(control.runs());
                if control.runs() == 2 {
                    control.pause()?;
                }
                Ok(())
            }
        },
    );
    let (_stop, _runner) = spawn(tasks.runner(Arc::new(clock.clone()), test_http()));
    clock.sleep(secs(45)).await;
    assert_eq!(*seen.lock().unwrap(), [1, 2]);
    assert!(tasks.get("count").unwrap().is_paused());
}
