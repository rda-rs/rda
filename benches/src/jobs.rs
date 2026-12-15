//! The job soak benchmark: millions of jobs through a [`QueueStore`].
//!
//! Workers enqueue jobs while at most `backlog` wait, claim them in
//! batches and complete them, until every job ran. Measured: throughput,
//! the latency of enqueue, claim (one batch) and complete, the heap the
//! in-process stores keep per waiting job, and that every job completed
//! exactly once on its first attempt.
//!
//! The in-process stores (`Memory`, `LocalStore`) run on one thread;
//! Redis and Postgres run several workers concurrently, as their cost is
//! the round trip.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::time::Clock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_store::queue::{NewJob, QueueStore};
use rda_store::{LocalStore, Memory, StoreError};
use tokio::runtime::Runtime;

use crate::measure::{self, Heap, Stopwatch};
use crate::stats::Histogram;

/// Jobs in the default in-process run.
pub const DEFAULT_JOBS: u64 = 1_000_000;
/// Jobs in the full in-process run: the soak size.
pub const FULL_JOBS: u64 = 10_000_000;
/// Jobs in the default runs against `LocalStore`, Redis and Postgres,
/// which are bound by disk writes or round trips.
pub const DEFAULT_EXTERNAL_JOBS: u64 = 20_000;

/// The most heap an in-process store may keep per waiting job (the
/// target is 200-400 B).
pub const BYTES_PER_JOB_BUDGET: u64 = 400;

/// Where the jobs are stored.
#[derive(Clone, Debug)]
pub enum Backend {
    /// The in-memory store.
    Memory,
    /// A `LocalStore` file at this path (deleted before and after).
    Local(PathBuf),
    /// A Redis server at this URL; keys under `rda-bench:`.
    Redis(String),
    /// A Postgres database at this URL; tables in the schema `rda_bench`.
    Postgres(String),
}

impl Backend {
    /// The name in reports.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Local(_) => "local",
            Self::Redis(_) => "redis",
            Self::Postgres(_) => "postgres",
        }
    }

    fn in_process(&self) -> bool {
        matches!(self, Self::Memory | Self::Local(_))
    }
}

/// How to run the benchmark.
#[derive(Clone, Debug)]
pub struct Config {
    /// Where the jobs are stored.
    pub backend: Backend,
    /// Jobs to run in total.
    pub jobs: u64,
    /// The most jobs waiting at once.
    pub backlog: u64,
    /// Jobs claimed per call.
    pub batch: usize,
    /// Concurrent workers.
    pub workers: usize,
    /// Bytes of payload per job (at least 8).
    pub payload: usize,
}

impl Config {
    /// The standard run of `jobs` jobs on `backend`: a backlog of a tenth
    /// of the jobs (at most 1,000,000), batches of 32, 64-byte payloads,
    /// one worker in process and eight against a server.
    pub fn new(backend: Backend, jobs: u64) -> Self {
        let workers = if backend.in_process() { 1 } else { 8 };
        Self {
            backend,
            jobs,
            backlog: (jobs / 10).clamp(1, 1_000_000),
            batch: 32,
            workers,
            payload: 64,
        }
    }
}

/// What the benchmark measured.
#[derive(Clone, Debug)]
pub struct Report {
    /// The configuration of the run.
    pub config: Config,
    /// Real time of the soak (filling the backlog included).
    pub real: Duration,
    /// Latency of one enqueue.
    pub enqueue: Histogram,
    /// Latency of one claim of up to a batch.
    pub claim: Histogram,
    /// Latency of one complete.
    pub complete: Histogram,
    /// Jobs completed.
    pub completed: u64,
    /// Jobs completed more than once.
    pub duplicates: u64,
    /// Jobs claimed on a later attempt than the first.
    pub retried: u64,
    /// Heap retained per waiting job after the backlog was filled
    /// (in-process stores only).
    pub bytes_per_job: Option<u64>,
    /// The most heap in use at one time (in-process stores only).
    pub heap_peak: Option<u64>,
}

impl Report {
    /// Jobs completed per second.
    pub fn throughput(&self) -> f64 {
        self.completed as f64 / self.real.as_secs_f64().max(1e-9)
    }

    /// The broken invariants and budgets; empty when the run passed.
    pub fn violations(&self) -> Vec<String> {
        let mut found = Vec::new();
        if self.completed != self.config.jobs {
            found.push(format!(
                "{} of {} jobs completed",
                self.completed, self.config.jobs
            ));
        }
        if self.duplicates > 0 {
            found.push(format!("{} jobs completed twice", self.duplicates));
        }
        if self.retried > 0 {
            found.push(format!("{} jobs were claimed again", self.retried));
        }
        if let (Backend::Memory, Some(bytes)) = (&self.config.backend, self.bytes_per_job)
            && bytes > BYTES_PER_JOB_BUDGET
        {
            found.push(format!(
                "a waiting job costs {bytes} B (budget {BYTES_PER_JOB_BUDGET} B)"
            ));
        }
        found
    }

    /// The report as JSON, for CI artifacts.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "benchmark": "jobs",
            "backend": self.config.backend.name(),
            "jobs": self.config.jobs,
            "backlog": self.config.backlog,
            "batch": self.config.batch,
            "workers": self.config.workers,
            "payload_bytes": self.config.payload,
            "real_s": self.real.as_secs_f64(),
            "jobs_per_s": self.throughput(),
            "enqueue": self.enqueue.to_json(),
            "claim": self.claim.to_json(),
            "complete": self.complete.to_json(),
            "completed": self.completed,
            "duplicates": self.duplicates,
            "retried": self.retried,
            "bytes_per_job": self.bytes_per_job,
            "heap_peak_bytes": self.heap_peak,
            "violations": self.violations(),
        })
    }
}

/// Shared progress of the workers.
struct Progress {
    enqueued: u64,
    completed: u64,
    /// One bit per job: completed.
    done: Vec<u64>,
    duplicates: u64,
    retried: u64,
    enqueue: Histogram,
    claim: Histogram,
    complete: Histogram,
}

struct Soak {
    store: Arc<dyn QueueStore>,
    queue: String,
    config: Config,
    progress: Mutex<Progress>,
}

impl Soak {
    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Enqueues jobs until `limit` wait or all are enqueued.
    async fn fill(&self, limit: u64) -> Result<(), StoreError> {
        loop {
            let index = {
                let mut progress = self.progress();
                if progress.enqueued >= self.config.jobs
                    || progress.enqueued - progress.completed >= limit
                {
                    return Ok(());
                }
                progress.enqueued += 1;
                progress.enqueued - 1
            };
            let mut payload = vec![0; self.config.payload.max(8)];
            payload[..8].copy_from_slice(&index.to_le_bytes());
            let stopwatch = Stopwatch::start();
            self.store
                .enqueue(&self.queue, NewJob::new(payload))
                .await?;
            self.progress().enqueue.record(stopwatch.elapsed());
        }
    }

    /// One worker: tops up the backlog, claims a batch and completes it,
    /// until every job completed.
    async fn work(&self, worker: String) -> Result<(), StoreError> {
        loop {
            {
                let progress = self.progress();
                if progress.completed >= self.config.jobs {
                    return Ok(());
                }
            }
            self.fill(self.config.backlog).await?;
            let stopwatch = Stopwatch::start();
            let claimed = self
                .store
                .claim(
                    &self.queue,
                    &worker,
                    self.config.batch,
                    Duration::from_secs(600),
                )
                .await?;
            self.progress().claim.record(stopwatch.elapsed());
            if claimed.is_empty() {
                tokio::task::yield_now().await;
                continue;
            }
            for job in &claimed {
                let stopwatch = Stopwatch::start();
                self.store.complete(job).await?;
                let elapsed = stopwatch.elapsed();
                let mut bytes = [0; 8];
                bytes.copy_from_slice(&job.payload[..8]);
                let index = u64::from_le_bytes(bytes);
                let mut progress = self.progress();
                progress.complete.record(elapsed);
                if job.attempt > 1 {
                    progress.retried += 1;
                }
                let (word, bit) = ((index / 64) as usize, 1 << (index % 64));
                if progress.done[word] & bit == 0 {
                    progress.done[word] |= bit;
                    progress.completed += 1;
                } else {
                    progress.duplicates += 1;
                }
            }
        }
    }
}

/// Runs the benchmark.
///
/// # Errors
///
/// [`StoreError`] when the store cannot be opened or an operation fails.
///
/// # Panics
///
/// Panics when the runtime cannot be built.
pub fn run(config: &Config) -> Result<Report, StoreError> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a current-thread runtime");
    let tracker = TaskTracker::new();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    if let Backend::Local(path) = &config.backend {
        let _ = std::fs::remove_file(path);
    }
    let store = runtime.block_on(open(&config.backend, &clock, &tracker))?;
    let soak = Arc::new(Soak {
        store,
        queue: format!("bench-{}", clock.wall().as_unix_millis()),
        config: config.clone(),
        progress: Mutex::new(Progress {
            enqueued: 0,
            completed: 0,
            done: vec![0; usize::try_from(config.jobs.div_ceil(64)).unwrap_or(0)],
            duplicates: 0,
            retried: 0,
            enqueue: Histogram::new(),
            claim: Histogram::new(),
            complete: Histogram::new(),
        }),
    });
    let stopwatch = Stopwatch::start();
    // The backlog first: what the store keeps per waiting job.
    let (filled, fill_heap) = measure::heap(|| runtime.block_on(soak.fill(config.backlog)));
    filled?;
    let (worked, work_heap) = measure::heap(|| run_workers(&runtime, &soak));
    worked?;
    let real = stopwatch.elapsed();
    tracker.cancellation().cancel();
    drop(runtime);
    if let Backend::Local(path) = &config.backend {
        let _ = std::fs::remove_file(path);
    }
    let in_process = config.backend.in_process();
    let progress = soak.progress();
    Ok(Report {
        config: config.clone(),
        real,
        enqueue: progress.enqueue.clone(),
        claim: progress.claim.clone(),
        complete: progress.complete.clone(),
        completed: progress.completed,
        duplicates: progress.duplicates,
        retried: progress.retried,
        bytes_per_job: in_process.then(|| fill_heap.retained() / config.backlog.max(1)),
        heap_peak: in_process.then(|| peak(fill_heap, work_heap)),
    })
}

fn peak(fill: Heap, work: Heap) -> u64 {
    fill.peak.max(fill.retained() + work.peak)
}

fn run_workers(runtime: &Runtime, soak: &Arc<Soak>) -> Result<(), StoreError> {
    runtime.block_on(async {
        let workers: Vec<_> = (0..soak.config.workers.max(1))
            .map(|worker| {
                let soak = Arc::clone(soak);
                tokio::spawn(async move { soak.work(format!("worker-{worker}")).await })
            })
            .collect();
        for worker in workers {
            worker
                .await
                .map_err(|error| StoreError::unavailable(format!("a worker failed: {error}")))??;
        }
        Ok(())
    })
}

async fn open(
    backend: &Backend,
    clock: &Arc<dyn Clock>,
    tracker: &TaskTracker,
) -> Result<Arc<dyn QueueStore>, StoreError> {
    Ok(match backend {
        Backend::Memory => Arc::new(Memory::new(Arc::clone(clock))),
        Backend::Local(path) => {
            let runtime: Arc<dyn rda_base::rt::Runtime> =
                Arc::new(TokioRuntime::new(tracker.clone()));
            Arc::new(LocalStore::open(path, Arc::clone(clock), runtime)?)
        }
        Backend::Redis(url) => Arc::new(
            rda_redis::RedisStore::builder(url)
                .prefix("rda-bench:")
                .clock(Arc::clone(clock))
                .connect()
                .await?,
        ),
        Backend::Postgres(url) => Arc::new(
            rda_postgres::PostgresStore::builder(url)
                .schema("rda_bench")
                .connections(8)
                .clock(Arc::clone(clock))
                .connect()
                .await?,
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_job_completes_once() {
        let mut config = Config::new(Backend::Memory, 5000);
        config.backlog = 300;
        let report = run(&config).unwrap();
        assert_eq!(report.violations(), Vec::<String>::new());
        assert_eq!(report.completed, 5000);
        assert_eq!(report.enqueue.count(), 5000);
        assert_eq!(report.complete.count(), 5000);
        assert!(report.bytes_per_job.unwrap() > 64, "the payload is stored");
        assert_eq!(report.to_json()["backend"], "memory");
    }

    #[test]
    fn several_workers_share_one_queue() {
        let mut config = Config::new(Backend::Memory, 3000);
        config.workers = 4;
        config.batch = 7;
        let report = run(&config).unwrap();
        assert_eq!(report.violations(), Vec::<String>::new());
    }
}
