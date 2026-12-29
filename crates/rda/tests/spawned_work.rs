//! Work that tasks and jobs start with `ctx.spawn(..)` when no client runs
//! them, and when it is told to stop.

#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda::Result;
use rda::context::Context;
use rda::jobs::{JobCtx, Jobs};
use rda::prelude::State;
use rda::store::Store;
use rda::tasks::{TaskCtx, TaskOptions, TaskScope, Tasks};
use rda_base::time::{Clock, Wall, secs};
use rda_http::client::Http;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use tokio::sync::oneshot;

const START: i64 = 1_800_000_000_000;

fn clock() -> TestClock {
    TestClock::new(Wall::from_unix_millis(START))
}

/// A REST client for runs that never reach Discord.
fn http() -> Http {
    Http::new(Token::new("token").unwrap())
}

/// What happened, with the seconds since [`START`].
#[derive(Clone)]
struct Notes {
    clock: TestClock,
    lines: Arc<Mutex<Vec<String>>>,
}

impl Notes {
    fn new(clock: &TestClock) -> Self {
        Self {
            clock: clock.clone(),
            lines: Arc::default(),
        }
    }

    fn add(&self, line: &str) {
        let at = (self.clock.wall().as_unix_millis() - START) / 1000;
        self.lines.lock().unwrap().push(format!("{at}: {line}"));
    }

    fn all(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }

    /// Spawns work of `time` that takes a second to stop when it is told to.
    fn work(&self, ctx: &impl Context, time: Duration) {
        let (notes, stop) = (self.clone(), ctx.cancelled());
        ctx.spawn(async move {
            tokio::select! {
                () = notes.clock.sleep(time) => notes.add("work done"),
                () = stop => {
                    notes.add("work told to stop");
                    notes.clock.sleep(secs(1)).await;
                    notes.add("work stopped");
                }
            }
        });
    }
}

/// A future to stop a runner with, and its other end.
fn stop() -> (
    oneshot::Sender<()>,
    impl Future<Output = ()> + Send + 'static,
) {
    let (stop, stopped) = oneshot::channel::<()>();
    (stop, async move {
        let _ = stopped.await;
    })
}

#[tokio::test(start_paused = true)]
async fn a_runner_started_by_hand_waits_for_the_work_of_its_tasks() {
    let clock = clock();
    let notes = Notes::new(&clock);
    let (kept, options) = (notes.clone(), TaskOptions::every(secs(3600)));
    let tasks = Tasks::new().add("export", options, move |ctx: TaskCtx| {
        let notes = kept.clone();
        async move {
            notes.work(&ctx, secs(600));
            notes.add("run ended");
            Ok(())
        }
    });
    let (stop, stopped) = stop();
    let runner = tasks.runner(Arc::new(clock.clone()), http());
    let runner = tokio::spawn(runner.run(stopped));
    clock.sleep(secs(30)).await;
    assert_eq!(notes.all(), ["0: run ended"], "the work outlives its run");

    stop.send(()).unwrap();
    runner.await.unwrap();
    notes.add("runner ended");
    let ended = [
        "0: run ended",
        "30: work told to stop",
        "31: work stopped",
        "31: runner ended",
    ];
    assert_eq!(notes.all(), ended);
}

#[tokio::test(start_paused = true)]
async fn a_runner_does_not_wait_longer_than_its_grace_period() {
    let clock = clock();
    let tasks = Tasks::new().add(
        "stubborn",
        TaskOptions::every(secs(3600)),
        async |ctx: TaskCtx| {
            ctx.spawn(std::future::pending());
            Ok(())
        },
    );
    let (stop, stopped) = stop();
    let runner = tasks
        .runner(Arc::new(clock.clone()), http())
        .shutdown_grace(secs(3));
    let runner = tokio::spawn(runner.run(stopped));
    clock.sleep(secs(1)).await;
    stop.send(()).unwrap();
    runner.await.unwrap();
    assert_eq!(clock.wall().as_unix_millis(), START + 4000);
}

#[tokio::test(start_paused = true)]
async fn a_lost_lease_stops_the_work_of_a_singleton() {
    let clock = clock();
    let notes = Notes::new(&clock);
    let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
    let kept = notes.clone();
    let tasks = Tasks::new().add(
        "poller",
        TaskOptions::every(secs(3600)).scope(TaskScope::Singleton),
        move |ctx: TaskCtx| {
            let notes = kept.clone();
            async move {
                notes.work(&ctx, secs(600));
                // The bot itself goes on: a message to delete later stays.
                let bot = ctx.bot_stops();
                let late = notes.clone();
                ctx.spawn(async move {
                    bot.await;
                    late.add("bot stops");
                });
                Ok(())
            }
        },
    );
    let (stop, stopped) = stop();
    let runner = tasks
        .runner(Arc::new(clock.clone()), http())
        .store(store.clone());
    let runner = tokio::spawn(runner.run(stopped));
    clock.sleep(secs(1)).await;

    // Someone else takes the lease over, as after a store failover. The
    // next renewal finds out.
    let leases = store.leases();
    let held = leases.current("rda:task:poller").await.unwrap().unwrap();
    leases.release(&held).await.unwrap();
    let thief = leases.acquire("rda:task:poller", "thief", secs(600)).await;
    assert!(thief.unwrap().is_some());
    clock.sleep(secs(30)).await;
    let lines = notes.all();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].ends_with("work told to stop"), "{lines:?}");

    stop.send(()).unwrap();
    runner.await.unwrap();
    assert_eq!(notes.all().last().unwrap(), "31: bot stops");
}

/// Spawns work as long as its payload says, in seconds.
#[rda::job]
async fn export(
    ctx: JobCtx,
    rda::jobs::Job(seconds): rda::jobs::Job<u64>,
    notes: State<Notes>,
) -> Result {
    notes.work(&ctx, secs(seconds));
    notes.add("run ended");
    Ok(())
}

fn jobs(clock: &TestClock) -> Jobs {
    Jobs::new(Store::in_memory_with_clock(Arc::new(clock.clone()))).register(export)
}

#[tokio::test(start_paused = true)]
async fn a_worker_started_by_hand_waits_for_the_work_of_its_jobs() {
    let clock = clock();
    let (notes, jobs) = (Notes::new(&clock), jobs(&clock));
    jobs.enqueue(export, 600).await.unwrap();
    let (stop, stopped) = stop();
    let worker = jobs.worker(http()).state(notes.clone());
    let worker = tokio::spawn(worker.run(stopped));
    clock.sleep(secs(20)).await;
    stop.send(()).unwrap();
    worker.await.unwrap();
    let ended = ["0: run ended", "20: work told to stop", "21: work stopped"];
    assert_eq!(notes.all(), ended);
}

#[tokio::test(start_paused = true)]
async fn a_drain_gives_the_work_of_its_jobs_its_time_budget() {
    let clock = clock();
    let (notes, jobs) = (Notes::new(&clock), jobs(&clock));
    let drain = || {
        let drain = jobs.drain(http()).state(notes.clone());
        drain.time_budget(secs(10)).run()
    };

    jobs.enqueue(export, 4).await.unwrap();
    drain().await.unwrap();
    assert_eq!(notes.all(), ["0: run ended", "4: work done"]);

    jobs.enqueue(export, 600).await.unwrap();
    drain().await.unwrap();
    let ended = ["4: run ended", "14: work told to stop", "15: work stopped"];
    assert_eq!(notes.all()[2..], ended);

    // Without spawned work there is nothing to wait for.
    drain().await.unwrap();
    assert_eq!(clock.wall().as_unix_millis(), START + 15_000);
}
