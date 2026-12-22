//! The job workers the client runs: one per queue, and for shard-affine
//! jobs one per queue and shard part this process works on, which change
//! when the bot reshards.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use rda_http::client::Http;
use rda_rt::tokio::{Cancellation, TaskTracker};

use crate::config::ShardRange;
use crate::interaction::ctx::States;
use crate::jobs::{Jobs, Worker};

/// The running job workers of a client.
pub(super) struct JobWorkers {
    jobs: Jobs,
    http: Http,
    states: States,
    tracker: TaskTracker,
    /// The client's cancellation: every worker stops with it.
    stop: Cancellation,
    parts: Mutex<Parts>,
}

/// Which shard parts of the queues this process works on.
struct Parts {
    /// The shards this process runs.
    range: ShardRange,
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
                range,
                running: BTreeMap::new(),
            }),
        });
        for worker in workers.jobs.queue_workers(&workers.http) {
            workers.spawn(worker, workers.stop.clone());
        }
        workers.follow(range);
        workers
    }

    /// Works on the shard parts that belong to `range` from now on: starts
    /// the workers of the new ones and stops those of parts that belong to
    /// another process now. The plain queues do not depend on the shards.
    pub(super) fn follow(self: &Arc<Self>, range: ShardRange) {
        self.jobs.set_shard_total(range.total());
        if !self.jobs.is_shard_affine() {
            return;
        }
        self.apply(Some(range));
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
    /// `range` (the last one without it).
    fn apply(&self, range: Option<ShardRange>) {
        if self.stop.is_cancelled() {
            return;
        }
        let mut parts = self.parts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(range) = range {
            parts.range = range;
        }
        let range = parts.range;
        let total = range.total().max(1);
        let owned = |part: u32| (range.start()..range.end()).contains(&(part % total));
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

    fn spawn(&self, worker: Worker, stop: Cancellation) {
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

    #[tokio::test(start_paused = true)]
    async fn part_workers_follow_the_shards_of_the_process() {
        let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
        let store = crate::store::Store::memory(Arc::new(clock.clone()));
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
        a.follow(range("0..2/4"));
        b.follow(range("2..4/4"));
        clock.sleep(std::time::Duration::from_secs(1)).await;
        assert_eq!((parts(&a), parts(&b)), (vec![0, 1], vec![2, 3]));
        assert_eq!(a.jobs.shard_total(), 4);
        // A later start with fewer shards still works on the old parts.
        let (a, b) = (start(range("0..1/2")), start(range("1..2/2")));
        clock.sleep(std::time::Duration::from_secs(1)).await;
        assert_eq!((parts(&a), parts(&b)), (vec![0, 2], vec![1, 3]));
    }
}
