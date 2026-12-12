//! [`TimerService`]: coarse timers for very many deadlines (View timeouts,
//! cache TTLs, cooldown eviction, dedup windows).
//!
//! A timer costs an entry in a delay queue, not a task: a service runs one
//! task per shard (one shard per CPU core by default), each with a
//! [`tokio_util`] delay queue, and spreads timers over them. Deadlines are
//! rounded up to the next 250 ms, so timers due close together fire together.
//! Use it for deadlines where a quarter second does not matter; precise
//! timeouts (heartbeats, rate limits, request timeouts) belong in the task
//! that owns them, with [`Clock::sleep_until`].
//!
//! A timer runs its callback once, on the shard's task. Keep callbacks short
//! and non-blocking (send a message, flip a flag, remove a map entry): a slow
//! callback delays every timer of its shard. A panicking callback only loses
//! itself. Timers are not durable: they are discarded when the service shuts
//! down.
//!
//! [`Deadline::Wall`] timers follow the wall clock: when the clock reports a
//! jump (suspend, NTP step), they are re-evaluated against the new wall time.
//!
//! # Examples
//!
//! ```
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! use std::sync::Arc;
//! use std::time::Duration;
//!
//! use rda_base::time::Clock;
//! use rda_rt::timer::{Deadline, TimerService};
//! use rda_rt::tokio::{RealClock, TaskTracker};
//! use tokio::sync::oneshot;
//!
//! let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
//! let tracker = TaskTracker::new();
//! let timers = TimerService::new(Arc::clone(&clock), &tracker);
//!
//! let (fired, wait) = oneshot::channel();
//! let deadline = clock.mono() + Duration::from_millis(10);
//! let timer = timers.insert(Deadline::Mono(deadline), move || {
//!     let _ = fired.send(());
//! });
//! wait.await.unwrap();
//! drop(timer); // after firing, dropping the handle does nothing
//! # }
//! ```

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::poll_fn;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::Poll;
use std::time::Duration;

use rda_base::time::{Clock, ClockJumps, Mono, Wall};
use tokio::sync::mpsc;
use tokio_util::time::DelayQueue;
use tokio_util::time::delay_queue::Key;

use crate::tokio::TaskTracker;

/// Timer deadlines are rounded up to a multiple of this.
pub const RESOLUTION: Duration = Duration::from_millis(250);

/// The longest delay handed to the delay queue at once; later deadlines are
/// re-armed when this runs out (the queue cannot hold more than about two
/// years).
const MAX_DELAY: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// When a timer fires.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Deadline {
    /// When the clock's monotonic time reaches this instant. Not affected by
    /// changes of the wall clock; use it for durations ("in 15 minutes").
    Mono(Mono),
    /// When the wall clock reaches this time. Re-evaluated when the clock
    /// jumps; use it for times of day and for deadlines stored as wall time.
    Wall(Wall),
}

/// A callback waiting for its deadline.
type Callback = Box<dyn FnOnce() + Send>;

enum Command {
    Insert {
        id: u64,
        at: Deadline,
        callback: Callback,
    },
    Reset {
        id: u64,
        at: Deadline,
    },
    Cancel {
        id: u64,
    },
}

struct Inner {
    shards: Vec<mpsc::UnboundedSender<Command>>,
    next_shard: AtomicUsize,
    next_id: AtomicU64,
}

/// Coarse timers on a few shard tasks. See the [module docs](self).
///
/// Cloning gives another handle to the same service.
#[derive(Clone)]
pub struct TimerService {
    inner: Arc<Inner>,
}

impl TimerService {
    /// Starts a service with one shard per available CPU core, as tasks of
    /// `tracker`. The shards stop, discarding their timers, when the tracker
    /// is cancelled.
    ///
    /// # Panics
    ///
    /// Panics when called outside a tokio runtime with timers enabled.
    pub fn new(clock: Arc<dyn Clock>, tracker: &TaskTracker) -> Self {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        Self::with_shards(clock, tracker, cores)
    }

    /// Starts a service with `shards` shards (at least one).
    ///
    /// # Panics
    ///
    /// Panics when called outside a tokio runtime with timers enabled.
    pub fn with_shards(clock: Arc<dyn Clock>, tracker: &TaskTracker, shards: usize) -> Self {
        let senders = (0..shards.max(1))
            .map(|_| {
                let (sender, receiver) = mpsc::unbounded_channel();
                let shard = Shard::new(Arc::clone(&clock), receiver);
                let cancellation = tracker.cancellation().child();
                drop(tracker.spawn(async move {
                    cancellation.run_until_cancelled(shard.run()).await;
                }));
                sender
            })
            .collect();
        Self {
            inner: Arc::new(Inner {
                shards: senders,
                next_shard: AtomicUsize::new(0),
                next_id: AtomicU64::new(0),
            }),
        }
    }

    /// Runs `callback` once at `at` (rounded up to the next 250 ms). A
    /// deadline in the past fires at once.
    ///
    /// Dropping the returned handle cancels the timer. If the service has
    /// shut down, the timer never fires.
    pub fn insert(&self, at: Deadline, callback: impl FnOnce() + Send + 'static) -> TimerHandle {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let shard = self.inner.next_shard.fetch_add(1, Ordering::Relaxed) % self.inner.shards.len();
        let sender = self.inner.shards[shard].clone();
        // A closed shard (shut down) drops the command; the timer never fires.
        let _ = sender.send(Command::Insert {
            id,
            at,
            callback: Box::new(callback),
        });
        TimerHandle { id, sender }
    }
}

impl fmt::Debug for TimerService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimerService")
            .field("shards", &self.inner.shards.len())
            .finish_non_exhaustive()
    }
}

/// A timer of a [`TimerService`]. Dropping it cancels the timer.
#[must_use = "dropping the handle cancels the timer"]
pub struct TimerHandle {
    id: u64,
    sender: mpsc::UnboundedSender<Command>,
}

impl TimerHandle {
    /// Moves the timer to `at`, as if it had been inserted with it. Does
    /// nothing once the timer has fired.
    pub fn reset(&self, at: Deadline) {
        let _ = self.sender.send(Command::Reset { id: self.id, at });
    }

    /// Cancels the timer; the same as dropping the handle. Does nothing once
    /// the timer has fired.
    pub fn cancel(self) {}
}

impl Drop for TimerHandle {
    fn drop(&mut self) {
        let _ = self.sender.send(Command::Cancel { id: self.id });
    }
}

impl fmt::Debug for TimerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimerHandle").field("id", &self.id).finish()
    }
}

struct Entry {
    key: Key,
    at: Deadline,
    callback: Callback,
}

/// One shard: a delay queue and the timers in it.
struct Shard {
    clock: Arc<dyn Clock>,
    commands: mpsc::UnboundedReceiver<Command>,
    queue: DelayQueue<u64>,
    entries: HashMap<u64, Entry>,
    /// The IDs of [`Deadline::Wall`] entries, re-armed on a clock jump.
    wall: HashSet<u64>,
    jumps: Option<ClockJumps>,
}

/// What woke the shard.
enum Wake {
    Command(Option<Command>),
    Expired(u64),
    Jumped,
}

impl Shard {
    fn new(clock: Arc<dyn Clock>, commands: mpsc::UnboundedReceiver<Command>) -> Self {
        Self {
            jumps: Some(clock.subscribe_jumps()),
            clock,
            commands,
            queue: DelayQueue::new(),
            entries: HashMap::new(),
            wall: HashSet::new(),
        }
    }

    async fn run(mut self) {
        loop {
            match self.next().await {
                Wake::Command(None) => return,
                Wake::Command(Some(command)) => self.apply(command),
                Wake::Expired(id) => self.expired(id),
                Wake::Jumped => self.rearm_wall(),
            }
        }
    }

    async fn next(&mut self) -> Wake {
        poll_fn(|cx| {
            if let Poll::Ready(command) = self.commands.poll_recv(cx) {
                return Poll::Ready(Wake::Command(command));
            }
            if !self.queue.is_empty()
                && let Poll::Ready(Some(expired)) = self.queue.poll_expired(cx)
            {
                return Poll::Ready(Wake::Expired(expired.into_inner()));
            }
            if let Some(jumps) = &mut self.jumps {
                match jumps.poll_jump(cx) {
                    Poll::Ready(Some(_)) => return Poll::Ready(Wake::Jumped),
                    Poll::Ready(None) => self.jumps = None,
                    Poll::Pending => {}
                }
            }
            Poll::Pending
        })
        .await
    }

    fn apply(&mut self, command: Command) {
        match command {
            Command::Insert { id, at, callback } => {
                let key = self.queue.insert(id, self.delay(at));
                self.entries.insert(id, Entry { key, at, callback });
                if matches!(at, Deadline::Wall(_)) {
                    self.wall.insert(id);
                }
            }
            Command::Reset { id, at } => {
                let delay = self.delay(at);
                if let Some(entry) = self.entries.get_mut(&id) {
                    self.queue.reset(&entry.key, delay);
                    entry.at = at;
                    if matches!(at, Deadline::Wall(_)) {
                        self.wall.insert(id);
                    } else {
                        self.wall.remove(&id);
                    }
                }
            }
            Command::Cancel { id } => {
                if let Some(entry) = self.entries.remove(&id) {
                    self.queue.remove(&entry.key);
                    self.wall.remove(&id);
                }
            }
        }
    }

    fn expired(&mut self, id: u64) {
        let Some(entry) = self.entries.remove(&id) else {
            return;
        };
        // Not due yet: the delay was capped, or the wall clock moved back.
        if !self.remaining(entry.at).is_zero() {
            let key = self.queue.insert(id, self.delay(entry.at));
            self.entries.insert(id, Entry { key, ..entry });
            return;
        }
        self.wall.remove(&id);
        // A panicking callback must not take the other timers with it.
        let _ = catch_unwind(AssertUnwindSafe(entry.callback));
    }

    fn rearm_wall(&mut self) {
        for id in &self.wall {
            if let Some(entry) = self.entries.get(id) {
                let delay = delay(&*self.clock, entry.at);
                self.queue.reset(&entry.key, delay);
            }
        }
    }

    fn remaining(&self, at: Deadline) -> Duration {
        remaining(&*self.clock, at)
    }

    fn delay(&self, at: Deadline) -> Duration {
        delay(&*self.clock, at)
    }
}

/// How long until `at`, zero if it has passed.
fn remaining(clock: &dyn Clock, at: Deadline) -> Duration {
    match at {
        Deadline::Mono(at) => at.saturating_duration_since(clock.mono()),
        Deadline::Wall(at) => at.checked_duration_since(clock.wall()).unwrap_or_default(),
    }
}

/// The delay to give the queue for `at`: rounded up to [`RESOLUTION`],
/// capped at [`MAX_DELAY`].
fn delay(clock: &dyn Clock, at: Deadline) -> Duration {
    round_up(remaining(clock, at)).min(MAX_DELAY)
}

fn round_up(delay: Duration) -> Duration {
    let step = RESOLUTION.as_nanos();
    let steps = delay.as_nanos().div_ceil(step);
    Duration::from_nanos(u64::try_from(steps * step).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_round_up_to_the_resolution() {
        assert_eq!(round_up(Duration::ZERO), Duration::ZERO);
        assert_eq!(round_up(Duration::from_millis(1)), RESOLUTION);
        assert_eq!(round_up(RESOLUTION), RESOLUTION);
        assert_eq!(
            round_up(Duration::from_millis(251)),
            Duration::from_millis(500)
        );
    }
}
