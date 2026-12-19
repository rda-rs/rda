//! The parse pool: a few dedicated threads that parse large gateway
//! payloads off the processing tasks.
//!
//! Parsing a payload of a few hundred KiB, such as the `GUILD_CREATE` of a
//! large guild, takes long enough that doing it on an async task would hold
//! up every other task on that runtime worker. The processing task therefore
//! parses payloads of at least [`LARGE_PAYLOAD_BYTES`] on a [`ParsePool`]
//! and smaller ones itself.
//!
//! The pool is a handful of plain OS threads owned by the pool, not tokio's
//! blocking pool: `spawn_blocking` threads are shared with file IO and DNS
//! lookups and grow to hundreds, while large parses need a small, fixed
//! amount of CPU that cannot starve the runtime. How many large parses run
//! or wait at once is bounded by one permit per thread; a processing task
//! with another large payload waits for a permit, and while it waits it
//! takes no new frames, so further frames pile up against the byte budget.
//!
//! Results come back in any order, but the processing task keeps the events
//! of its shard in sequence order: an event that arrives after a large one
//! is applied to the cache and dispatched only after the large one, however
//! quickly it was parsed.
//!
//! A pool is not global: create one (usually one per bot) and give it to
//! the [`Stages`](crate::pipeline::process::Stages) of every shard that
//! should use it. It shuts down when [`ParsePool::shutdown`] is called or
//! when its last handle is dropped.

use std::fmt;
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use rda_base::time::{Clock, Mono};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot, watch};

use crate::dispatch::Payload;
use crate::pipeline::process::parse_reported;

/// The frame size, in bytes, from which the processing task parses a frame
/// on its [`ParsePool`] instead of on itself: 256 KiB.
pub const LARGE_PAYLOAD_BYTES: usize = 256 * 1024;

/// The fewest threads [`ParsePool::new`] starts.
pub const MIN_THREADS: usize = 2;

/// The most threads [`ParsePool::new`] starts.
pub const MAX_THREADS: usize = 4;

/// A parse on the pool's threads.
type Job = Box<dyn FnOnce() + Send>;

/// The result of a pooled parse: `None` if parsing panicked.
pub(crate) type Parsed = Option<(Payload, rda_model::decode::DecodeReport)>;

/// Counters of a [`ParsePool`], from [`ParsePool::stats`].
///
/// `waits` and `wait_total` are the count and sum of the
/// `large_parse_wait_seconds` metric
/// ([`LARGE_PARSE_WAIT_SECONDS`](rda_base::metrics::LARGE_PARSE_WAIT_SECONDS)):
/// how long large payloads waited, from the moment their processing task
/// took them until a pool thread started parsing them.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParsePoolStats {
    /// Payloads parsed on the pool, including ones whose parse panicked.
    pub parsed: u64,
    /// Parses that panicked (a bug in RDA's models). The processing task
    /// tries such an event once more itself and quarantines it if that
    /// panics too.
    pub panics: u64,
    /// How many waits `wait_total` and `wait_max` cover (equal to `parsed`).
    pub waits: u64,
    /// The summed wait of all parses.
    pub wait_total: Duration,
    /// The longest single wait.
    pub wait_max: Duration,
    /// Pool threads still running. Zero after [`ParsePool::shutdown`]
    /// returned.
    pub threads: usize,
}

/// Counters the threads update.
#[derive(Default)]
struct Counters {
    parsed: AtomicU64,
    panics: AtomicU64,
    wait_total_nanos: AtomicU64,
    wait_max_nanos: AtomicU64,
}

struct Inner {
    /// Closed (taken) on shutdown; the threads exit once it is gone and the
    /// queue is empty.
    sender: Mutex<Option<mpsc::Sender<Job>>>,
    /// One permit per thread: bounds the parses queued or running at once.
    permits: Arc<Semaphore>,
    counters: Arc<Counters>,
    /// The number of running threads.
    live: watch::Receiver<usize>,
    threads: usize,
    clock: Arc<dyn Clock>,
}

/// A small pool of dedicated threads that parse large gateway payloads. See
/// the [module docs](self).
///
/// Cloning gives another handle to the same pool.
#[derive(Clone)]
pub struct ParsePool {
    inner: Arc<Inner>,
}

impl ParsePool {
    /// Starts a pool sized to the machine: half the available CPU cores, at
    /// least [`MIN_THREADS`] and at most [`MAX_THREADS`]. `clock` measures
    /// how long payloads wait for a thread.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error if a thread cannot be started.
    pub fn new(clock: Arc<dyn Clock>) -> std::io::Result<Self> {
        // Counts the CPU quota of a container on Linux.
        let cores = std::thread::available_parallelism().map_or(MIN_THREADS, NonZeroUsize::get);
        let threads = (cores / 2).clamp(MIN_THREADS, MAX_THREADS);
        Self::with_threads(
            NonZeroUsize::new(threads).unwrap_or(NonZeroUsize::MIN),
            clock,
        )
    }

    /// Starts a pool with exactly `threads` threads. More than
    /// [`MAX_THREADS`] rarely helps: large payloads arrive mostly while
    /// shards start up, and the threads compete with the runtime for CPU.
    ///
    /// # Errors
    ///
    /// Returns the operating system's error if a thread cannot be started;
    /// the threads already started then exit.
    pub fn with_threads(threads: NonZeroUsize, clock: Arc<dyn Clock>) -> std::io::Result<Self> {
        let threads = threads.get();
        let (sender, receiver) = mpsc::channel::<Job>();
        let receiver = Arc::new(Mutex::new(receiver));
        let (live_sender, live) = watch::channel(0);
        let live_sender = Arc::new(live_sender);
        for index in 0..threads {
            let receiver = Arc::clone(&receiver);
            let thread_live = Arc::clone(&live_sender);
            live_sender.send_modify(|live| *live += 1);
            let spawned = std::thread::Builder::new()
                .name(format!("rda-parse-{index}"))
                .spawn(move || work(&receiver, &thread_live));
            if let Err(error) = spawned {
                live_sender.send_modify(|live| *live -= 1);
                // Dropping the sender lets the started threads exit.
                return Err(error);
            }
        }
        Ok(Self {
            inner: Arc::new(Inner {
                sender: Mutex::new(Some(sender)),
                permits: Arc::new(Semaphore::new(threads)),
                counters: Arc::default(),
                live,
                threads,
                clock,
            }),
        })
    }

    /// How many threads the pool started.
    pub fn threads(&self) -> usize {
        self.inner.threads
    }

    /// The pool's counters.
    pub fn stats(&self) -> ParsePoolStats {
        let counters = &self.inner.counters;
        let parsed = counters.parsed.load(Ordering::Relaxed);
        ParsePoolStats {
            parsed,
            panics: counters.panics.load(Ordering::Relaxed),
            waits: parsed,
            wait_total: Duration::from_nanos(counters.wait_total_nanos.load(Ordering::Relaxed)),
            wait_max: Duration::from_nanos(counters.wait_max_nanos.load(Ordering::Relaxed)),
            threads: *self.inner.live.borrow(),
        }
    }

    /// Stops the pool and waits until its threads have exited.
    ///
    /// Parses already handed to the pool still finish and deliver their
    /// results. Processing tasks still using the pool afterwards parse
    /// large payloads themselves, so no event is lost; call this after the
    /// processing tasks have stopped. Calling it again returns at once.
    pub async fn shutdown(&self) {
        self.close();
        let mut live = self.inner.live.clone();
        // An error means every thread's sender is gone: all have exited.
        let _ = live.wait_for(|live| *live == 0).await;
    }

    /// Stops taking parses; the threads exit once the queued ones are done.
    fn close(&self) {
        let sender = self
            .inner
            .sender
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        drop(sender);
        self.inner.permits.close();
    }

    /// The permits that bound the parses in flight, for
    /// [`acquire_owned`](Semaphore::acquire_owned).
    pub(crate) fn permits(&self) -> Arc<Semaphore> {
        Arc::clone(&self.inner.permits)
    }

    /// Parses `frame` on a pool thread, holding `permit` until done;
    /// `admitted_at` is when the processing task took the frame. Hands the
    /// frame back if the pool has shut down.
    pub(crate) fn parse(
        &self,
        frame: Bytes,
        permit: OwnedSemaphorePermit,
        admitted_at: Mono,
    ) -> Result<oneshot::Receiver<Parsed>, Bytes> {
        let (result, receiver) = oneshot::channel();
        let counters = Arc::clone(&self.inner.counters);
        let clock = Arc::clone(&self.inner.clock);
        let job_frame = frame.clone();
        let job: Job = Box::new(move || {
            let waited = clock.mono().saturating_duration_since(admitted_at);
            let nanos = u64::try_from(waited.as_nanos()).unwrap_or(u64::MAX);
            counters
                .wait_total_nanos
                .fetch_add(nanos, Ordering::Relaxed);
            counters.wait_max_nanos.fetch_max(nanos, Ordering::Relaxed);
            let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut report = rda_model::decode::DecodeReport::new();
                let payload = parse_reported(job_frame, &mut report);
                (payload, report)
            }))
            .ok();
            if parsed.is_none() {
                counters.panics.fetch_add(1, Ordering::Relaxed);
            }
            counters.parsed.fetch_add(1, Ordering::Relaxed);
            // The permit goes back before the result is seen, so the
            // receiver can count on getting it again.
            drop(permit);
            // A processing task that stopped no longer wants the result.
            let _ = result.send(parsed);
        });
        self.submit(job).map(|()| receiver).map_err(|_| frame)
    }

    /// Queues `job`, or hands it back if the pool has shut down.
    fn submit(&self, job: Job) -> Result<(), Job> {
        let sender = self
            .inner
            .sender
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match &*sender {
            Some(sender) => sender.send(job).map_err(|mpsc::SendError(job)| job),
            None => Err(job),
        }
    }

    /// Test hook: runs `job` on a pool thread without a permit.
    #[cfg(test)]
    pub(crate) fn run(&self, job: impl FnOnce() + Send + 'static) {
        assert!(self.submit(Box::new(job)).is_ok(), "the pool is shut down");
    }
}

impl fmt::Debug for ParsePool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ParsePool")
            .field("threads", &self.inner.threads)
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

/// Reports a thread's exit when dropped, even if the thread panics.
struct Exit<'a>(&'a watch::Sender<usize>);

impl Drop for Exit<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|live| *live -= 1);
    }
}

/// The loop of one pool thread: runs jobs until the queue is closed and
/// empty.
fn work(receiver: &Mutex<mpsc::Receiver<Job>>, live: &watch::Sender<usize>) {
    let _exit = Exit(live);
    loop {
        // The lock is held only while waiting for the next job, so one idle
        // thread waits on the queue and the others on the lock.
        let job = receiver
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv();
        match job {
            // Jobs catch their own panics.
            Ok(job) => job(),
            Err(mpsc::RecvError) => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use rda_rt::tokio::RealClock;

    use super::*;

    #[test]
    fn the_default_size_is_two_to_four_threads() {
        let pool = ParsePool::new(Arc::new(RealClock::new())).unwrap();
        assert!((MIN_THREADS..=MAX_THREADS).contains(&pool.threads()));
    }

    fn frame(seq: u64) -> Bytes {
        Bytes::from(format!(
            r#"{{"op":0,"s":{seq},"t":"GUILD_DELETE","d":{{"id":"1"}}}}"#
        ))
    }

    #[tokio::test]
    async fn a_frame_is_parsed_on_a_thread_and_its_wait_is_counted() {
        let clock = Arc::new(RealClock::new());
        let pool = ParsePool::with_threads(NonZeroUsize::MIN, clock.clone()).unwrap();
        // Hold the only thread for a while, so the parse waits.
        let (release, gate) = mpsc::channel::<()>();
        pool.run(move || {
            let _ = gate.recv();
        });
        let permit = pool.permits().try_acquire_owned().unwrap();
        assert!(
            pool.permits().try_acquire_owned().is_err(),
            "one permit per thread"
        );
        let result = pool.parse(frame(1), permit, clock.mono()).unwrap();
        clock.sleep(Duration::from_millis(30)).await;
        release.send(()).unwrap();
        let parsed = result.await.unwrap();
        assert!(matches!(
            parsed,
            Some((
                Payload::Event(rda_model::gateway::DispatchEvent::GuildDelete(_)),
                _
            ))
        ));
        let stats = pool.stats();
        assert_eq!((stats.parsed, stats.panics, stats.waits), (1, 0, 1));
        assert!(stats.wait_max >= Duration::from_millis(25), "{stats:?}");
        assert_eq!(stats.wait_total, stats.wait_max);
        assert!(
            pool.permits().try_acquire_owned().is_ok(),
            "the permit came back"
        );
    }

    #[tokio::test]
    async fn after_shutdown_frames_are_handed_back() {
        let pool =
            ParsePool::with_threads(NonZeroUsize::new(2).unwrap(), Arc::new(RealClock::new()))
                .unwrap();
        let permit = pool.permits().try_acquire_owned().unwrap();
        pool.shutdown().await;
        assert_eq!(pool.stats().threads, 0, "every thread exited");
        assert!(
            pool.permits().try_acquire_owned().is_err(),
            "permits closed"
        );
        let handed_back = pool.parse(frame(2), permit, Mono::ZERO).unwrap_err();
        assert_eq!(handed_back, frame(2));
        // A second shutdown returns at once.
        pool.shutdown().await;
    }

    #[tokio::test]
    async fn the_threads_exit_when_the_last_handle_is_dropped() {
        let pool =
            ParsePool::with_threads(NonZeroUsize::new(3).unwrap(), Arc::new(RealClock::new()))
                .unwrap();
        let mut live = pool.inner.live.clone();
        assert_eq!(*live.borrow(), 3);
        let clone = pool.clone();
        drop(pool);
        assert_eq!(*live.borrow(), 3, "a handle is left");
        drop(clone);
        let _ = live.wait_for(|live| *live == 0).await;
    }
}
