//! The job workers the client runs: one per queue, and for shard-affine
//! jobs one per queue and shard part this process works on, which change
//! when the bot reshards. Queues that no job uses any more get a worker
//! while they still hold jobs.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_http::client::Http;
use rda_rt::tokio::{Cancellation, TaskTracker};

use crate::config::ShardRange;
use crate::interaction::ctx::States;
use crate::jobs::{Jobs, Leftover, Worker};

/// How often the queues that no registered job uses any more are looked at:
/// a job in them may be scheduled for much later, and a process of an older
/// version may still add some.
const ABANDONED_CHECK: Duration = Duration::from_secs(60);

/// The running job workers of a client.
pub(super) struct JobWorkers {
    jobs: Jobs,
    http: Http,
    states: States,
    tracker: TaskTracker,
    /// The client's cancellation: every worker stops with it.
    stop: Cancellation,
    parts: Mutex<Parts>,
    /// The longest grace period of the workers started so far.
    grace: Mutex<Duration>,
}

/// Which shard parts of the queues this process works on.
struct Parts {
    /// The shards this process runs; empty when it runs none of the
    /// current generation.
    shards: Range<u32>,
    /// The number of shards of all processes.
    total: u32,
    /// What stops the workers of each part, by part.
    running: BTreeMap<u32, Cancellation>,
}

impl JobWorkers {
    /// Starts the workers of `jobs` for a process that runs the shards of
    /// `range`.
    pub(super) fn start(
        jobs: Jobs,
        http: Http,
        states: States,
        tracker: TaskTracker,
        stop: Cancellation,
        range: ShardRange,
    ) -> Arc<Self> {
        let workers = Arc::new(Self {
            jobs,
            http,
            states,
            tracker,
            stop,
            parts: Mutex::new(Parts {
                shards: range.shards(),
                total: range.total(),
                running: BTreeMap::new(),
            }),
            grace: Mutex::default(),
        });
        for worker in workers.jobs.queue_workers(&workers.http) {
            workers.spawn(worker, workers.stop.clone());
        }
        workers.follow(range.shards(), range.total());
        let this = Arc::clone(&workers);
        let _ = workers.tracker.spawn(async move {
            this.stop.run_until_cancelled(this.watch_abandoned()).await;
        });
        workers
    }

    /// Runs the jobs left in queues that no registered job names any more,
    /// and in shard parts after the jobs stopped being shard-affine.
    async fn watch_abandoned(&self) {
        let mut places = BTreeMap::new();
        let clock = Arc::clone(self.jobs.store().clock());
        loop {
            if let Err(error) = self.look_at_abandoned(&mut places).await {
                tracing::warn!(%error, "could not look for jobs in queues that are not used any more");
            }
            clock.sleep(ABANDONED_CHECK).await;
        }
    }

    /// Starts a worker for each abandoned queue whose jobs nobody works on,
    /// and stops it once the queue is empty. `places` has the queues found so
    /// far, with what stops their worker, if they have one.
    async fn look_at_abandoned(
        &self,
        places: &mut BTreeMap<(String, Option<u32>), Option<Cancellation>>,
    ) -> Result<(), rda_store::StoreError> {
        self.jobs.recall_queues(true).await?;
        for place in self.jobs.abandoned() {
            let (queue, part) = (&place.0, place.1);
            if !part.is_none_or(|part| self.owns(part)) {
                // The shard moved to another process, which works on it now.
                if let Some(Some(stop)) = places.remove(&place) {
                    stop.cancel();
                }
                continue;
            }
            match self.jobs.leftover(queue, part).await? {
                Leftover::Empty => {
                    if let Some(Some(stop)) = places.remove(&place) {
                        stop.cancel();
                    }
                }
                Leftover::Attended => {}
                Leftover::Unattended { jobs, known } => {
                    if places.contains_key(&place) {
                        continue;
                    }
                    let worker = known.then(|| {
                        tracing::warn!(
                            queue,
                            shard = part,
                            jobs,
                            "jobs wait in a queue that no registered job uses any more; a \
                             worker runs them now"
                        );
                        let stop = self.stop.child();
                        let worker = self.jobs.abandoned_worker(queue, part, &self.http);
                        self.spawn(worker, stop.clone());
                        stop
                    });
                    if worker.is_none() {
                        tracing::warn!(
                            queue,
                            shard = part,
                            jobs,
                            "jobs wait in a queue that no registered job uses, and their types \
                             are not registered either; register them, or remove the jobs with \
                             `rda jobs`"
                        );
                    }
                    places.insert(place, worker);
                }
            }
        }
        Ok(())
    }

    /// Whether shard part `part` belongs to this process.
    fn owns(&self, part: u32) -> bool {
        let parts = self.parts.lock().unwrap_or_else(PoisonError::into_inner);
        parts.shards.contains(&(part % parts.total.max(1)))
    }

    /// Works on the shard parts that belong to `shards` (of `total`) from
    /// now on: starts the workers of the new ones and stops those of parts
    /// that belong to another process now. The plain queues do not depend
    /// on the shards.
    pub(super) fn follow(self: &Arc<Self>, shards: Range<u32>, total: u32) {
        self.jobs.set_shard_total(total);
        if !self.jobs.is_shard_affine() {
            return;
        }
        self.apply(Some((shards, total)));
        // The parts of a former, higher shard count may still hold jobs.
        // Reading that count must not hold up the shards.
        let this = Arc::clone(self);
        let _ = self.tracker.spawn(async move {
            let read = this
                .stop
                .run_until_cancelled(this.jobs.recall_shard_parts())
                .await;
            match read {
                Some(Ok(())) => this.apply(None),
                Some(Err(error)) => tracing::warn!(
                    %error,
                    "could not read the highest shard count the job queues were used with; jobs \
                     of shards beyond the current count wait until the next start"
                ),
                None => {}
            }
        });
    }

    /// Starts and stops part workers until the running ones are those of
    /// the shards `now` of a total (the last ones without it).
    fn apply(&self, now: Option<(Range<u32>, u32)>) {
        if self.stop.is_cancelled() {
            return;
        }
        let mut parts = self.parts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((shards, total)) = now {
            (parts.shards, parts.total) = (shards, total);
        }
        let (shards, total) = (parts.shards.clone(), parts.total.max(1));
        let owned = |part: u32| shards.contains(&(part % total));
        parts.running.retain(|&part, stop| {
            let keep = owned(part);
            if !keep {
                stop.cancel();
            }
            keep
        });
        for part in (0..self.jobs.shard_parts()).filter(|&part| owned(part)) {
            if parts.running.contains_key(&part) {
                continue;
            }
            let stop = self.stop.child();
            for worker in self.jobs.part_workers(part, &self.http) {
                self.spawn(worker, stop.clone());
            }
            parts.running.insert(part, stop);
        }
    }

    /// The longest [grace period](Worker::shutdown_grace) of the workers:
    /// how long their jobs may run once the client stops.
    pub(super) fn grace(&self) -> Duration {
        *self.grace.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn spawn(&self, worker: Worker, stop: Cancellation) {
        {
            let mut grace = self.grace.lock().unwrap_or_else(PoisonError::into_inner);
            *grace = worker.grace().max(*grace);
        }
        let worker = worker.states(self.states.clone());
        // Tracked: shutdown waits for the running jobs.
        let _ = self
            .tracker
            .spawn(async move { worker.run(stop.cancelled()).await });
    }
}

#[cfg(test)]
mod tests {
    use rda_base::time::{Clock as _, Wall};
    use rda_rt::test::TestClock;

    use super::*;

    fn parts(workers: &JobWorkers) -> Vec<u32> {
        let parts = workers.parts.lock().unwrap();
        parts.running.keys().copied().collect()
    }

    /// A job named `letter` that counts its runs, in a queue of choice.
    struct Letter(&'static str, Arc<Mutex<Vec<String>>>);

    impl crate::jobs::JobHandler for Letter {
        type Payload = String;
        const NAME: &'static str = "letter";

        fn options(&self) -> crate::jobs::JobOptions {
            crate::jobs::JobOptions::new().queue(self.0)
        }

        fn run(
            &self,
            _ctx: crate::jobs::JobCtx,
            text: String,
        ) -> rda_base::rt::BoxFuture<'static, crate::error::Result> {
            self.1.lock().unwrap().push(text);
            Box::pin(async { Ok(()) })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn jobs_left_in_a_former_queue_still_run() {
        let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
        let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
        let http = Http::new(rda_model::secret::Token::new("token").unwrap());
        let ran = Arc::new(Mutex::new(Vec::new()));
        let start = |jobs: Jobs| {
            let (tracker, stop) = (TaskTracker::new(), Cancellation::new());
            let range = "0..1/1".parse::<ShardRange>().unwrap();
            let states = States::default();
            let workers =
                JobWorkers::start(jobs, http.clone(), states, tracker, stop.clone(), range);
            (workers, stop)
        };
        let secs = std::time::Duration::from_secs;
        let jobs = |queue| Jobs::new(store.clone()).register(Letter(queue, Arc::clone(&ran)));
        let old = jobs("mail");
        let (_workers, stop) = start(old.clone());
        clock.sleep(secs(1)).await;
        stop.cancel();
        clock.sleep(secs(1)).await;
        let letter = |text: &str| old.enqueue_as::<Letter>(text.to_owned());
        letter("due").await.unwrap();
        letter("later").after(secs(3600)).await.unwrap();

        // A process that has other jobs only leaves them alone.
        let (_other, stop_other) = start(Jobs::new(store.clone()));
        clock.sleep(secs(300)).await;
        assert!(ran.lock().unwrap().is_empty());
        stop_other.cancel();

        let (_new, _stop) = start(jobs("post"));
        clock.sleep(secs(5)).await;
        assert_eq!(*ran.lock().unwrap(), ["due"]);
        clock.sleep(secs(3700)).await;
        assert_eq!(*ran.lock().unwrap(), ["due", "later"]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_longest_grace_of_the_workers_is_known() {
        let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
        let store = crate::store::Store::in_memory_with_clock(Arc::new(clock));
        let http = Http::new(rda_model::secret::Token::new("token").unwrap());
        let ran = Arc::new(Mutex::new(Vec::new()));
        let jobs = Jobs::new(store)
            .register(Letter("render", ran))
            .configure_workers(|queue, worker| match queue {
                "render" => worker.shutdown_grace(Duration::from_secs(30)),
                _ => worker,
            });
        let range = "0..1/1".parse::<ShardRange>().unwrap();
        let (tracker, stop) = (TaskTracker::new(), Cancellation::new());
        let workers = JobWorkers::start(jobs, http, States::default(), tracker, stop, range);
        assert_eq!(workers.grace(), Duration::from_secs(30));
    }

    #[tokio::test(start_paused = true)]
    async fn part_workers_follow_the_shards_of_the_process() {
        let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
        let store = crate::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
        let http = Http::new(rda_model::secret::Token::new("token").unwrap());
        let start = |range: ShardRange| {
            let (tracker, stop) = (TaskTracker::new(), Cancellation::new());
            JobWorkers::start(
                Jobs::new(store.clone()).shard_affine(),
                http.clone(),
                States::default(),
                tracker,
                stop,
                range,
            )
        };
        let range = |text: &str| text.parse::<ShardRange>().unwrap();
        // Two processes with one shard each, going to two of four.
        let (a, b) = (start(range("0..1/2")), start(range("1..2/2")));
        assert_eq!((parts(&a), parts(&b)), (vec![0], vec![1]));
        a.follow(0..2, 4);
        b.follow(2..4, 4);
        clock.sleep(std::time::Duration::from_secs(1)).await;
        assert_eq!((parts(&a), parts(&b)), (vec![0, 1], vec![2, 3]));
        assert_eq!(a.jobs.shard_total(), 4);
        // A generation with too few shards for both: one runs none of it
        // and leaves all the parts to the other.
        a.follow(0..1, 1);
        b.follow(0..0, 1);
        clock.sleep(std::time::Duration::from_secs(1)).await;
        assert_eq!((parts(&a), parts(&b)), (vec![0, 1, 2, 3], vec![]));
        // A later start with fewer shards still works on the old parts.
        let (a, b) = (start(range("0..1/2")), start(range("1..2/2")));
        clock.sleep(std::time::Duration::from_secs(1)).await;
        assert_eq!((parts(&a), parts(&b)), (vec![0, 2], vec![1, 3]));
    }
}
