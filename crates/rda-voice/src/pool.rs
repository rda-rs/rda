//! The mixer threads of a voice manager, shared by its calls.
//!
//! A call's audio runs as a task ([`player`](crate::player)) on one of a
//! few OS threads, each with a small runtime of its own (timers only), so
//! a busy or stalled application runtime does not delay frames. A thread
//! takes up to [`calls_per_thread`](MixerPool::new) calls; the pool starts
//! threads as calls need them, up to the number of CPU cores, and then
//! puts further calls on the least busy thread. Threads stop when the
//! pool is dropped, which happens once the manager and every call it
//! started are gone.

use std::fmt;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::runtime::Handle;
use tokio::sync::oneshot;

/// The default number of calls a mixer thread takes before the pool
/// starts another one.
// From songbird's scheduler (16 mixers per thread by default): a call
// that decodes, mixes and encodes takes well under a millisecond of its
// 20 ms budget, so 16 leave room for bursts.
pub(crate) const DEFAULT_CALLS_PER_THREAD: usize = 16;

/// One mixer thread.
struct Worker {
    runtime: Handle,
    /// The calls running on the thread.
    calls: Arc<AtomicUsize>,
    /// Dropping it stops the thread.
    _stop: oneshot::Sender<()>,
}

/// The mixer threads of a voice manager.
pub(crate) struct MixerPool {
    workers: Mutex<Vec<Worker>>,
    calls_per_thread: usize,
    max_threads: usize,
}

impl fmt::Debug for MixerPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MixerPool")
            .field("threads", &self.lock().len())
            .field("calls_per_thread", &self.calls_per_thread)
            .finish_non_exhaustive()
    }
}

/// Counts a call on its thread while its task lives.
struct Running(Arc<AtomicUsize>);

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl MixerPool {
    /// A pool of at most `max_threads` threads (at least one), each taking
    /// `calls_per_thread` calls (at least one) before another starts.
    pub(crate) fn new(calls_per_thread: usize, max_threads: usize) -> Self {
        Self {
            workers: Mutex::new(Vec::new()),
            calls_per_thread: calls_per_thread.max(1),
            max_threads: max_threads.max(1),
        }
    }

    /// A pool bounded by the number of CPU cores.
    pub(crate) fn with_cores(calls_per_thread: usize) -> Self {
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        Self::new(calls_per_thread, cores)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Worker>> {
        self.workers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs a call's audio task on a mixer thread: the least busy one
    /// with room, else a new one while the pool may grow, else the least
    /// busy.
    ///
    /// # Errors
    ///
    /// When a needed thread or its runtime could not be started.
    pub(crate) fn spawn(
        &self,
        task: impl Future<Output = ()> + Send + 'static,
    ) -> std::io::Result<()> {
        let mut workers = self.lock();
        let least_busy = workers
            .iter()
            .enumerate()
            .min_by_key(|(_, worker)| worker.calls.load(Ordering::Relaxed))
            .map(|(index, worker)| (index, worker.calls.load(Ordering::Relaxed)));
        let index = match least_busy {
            Some((index, calls)) if calls < self.calls_per_thread => index,
            Some((index, _)) if workers.len() >= self.max_threads => index,
            _ => {
                let worker = start_worker(workers.len())?;
                workers.push(worker);
                workers.len() - 1
            }
        };
        let worker = &workers[index];
        worker.calls.fetch_add(1, Ordering::Relaxed);
        let running = Running(Arc::clone(&worker.calls));
        worker.runtime.spawn(async move {
            let _running = running;
            task.await;
        });
        Ok(())
    }

    /// The calls on each thread.
    #[cfg(test)]
    pub(crate) fn load(&self) -> Vec<usize> {
        self.lock()
            .iter()
            .map(|worker| worker.calls.load(Ordering::Relaxed))
            .collect()
    }
}

/// Starts mixer thread number `index`.
fn start_worker(index: usize) -> std::io::Result<Worker> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()?;
    let handle = runtime.handle().clone();
    let (stop, stopped) = oneshot::channel::<()>();
    std::thread::Builder::new()
        .name(format!("rda-voice-mixer-{index}"))
        .spawn(move || {
            // The calls' tasks run while the thread waits for its stop.
            let _ = runtime.block_on(stopped);
        })?;
    Ok(Worker {
        runtime: handle,
        calls: Arc::default(),
        _stop: stop,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fills_threads_then_grows_up_to_the_limit() {
        let pool = MixerPool::new(2, 2);
        let mut ends = Vec::new();
        let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
        for _ in 0..5 {
            let (end, ended) = oneshot::channel::<()>();
            ends.push(end);
            let started = started.clone();
            pool.spawn(async move {
                let _ = started.send(std::thread::current().name().map(str::to_owned));
                let _ = ended.await;
            })
            .unwrap();
        }
        let mut threads = Vec::new();
        for _ in 0..5 {
            threads.push(starts.recv().await.unwrap().unwrap());
        }
        threads.sort();
        threads.dedup();
        assert_eq!(threads, ["rda-voice-mixer-0", "rda-voice-mixer-1"]);
        // Two each, then the fifth on the least busy.
        let mut load = pool.load();
        load.sort_unstable();
        assert_eq!(load, [2, 3]);

        ends.clear();
        crate::fake::until("the calls to end", || pool.load() == [0, 0]).await;
    }
}
