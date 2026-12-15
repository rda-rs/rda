//! [`TimerService`]: coarse timers for very many deadlines (View timeouts,
//! cache TTLs, cooldown eviction, dedup windows).
//!
//! A timer costs a slot in a timer wheel, not a task: a service runs one
//! task per shard (one shard per CPU core by default), each with a wheel of
//! 250 ms ticks, and spreads timers over them. Deadlines are rounded up to
//! the next 250 ms tick, so timers due close together fire together. Use it
//! for deadlines where a quarter second does not matter; precise timeouts
//! (heartbeats, rate limits, request timeouts) belong in the task that owns
//! them, with [`Clock::sleep_until`].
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
//! Inserting, resetting and cancelling take a short lock on the shard's
//! wheel and never wait for the shard's task. A waiting timer costs about
//! 50 bytes in the service plus its callback; the [`TimerHandle`] is 16
//! bytes.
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

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::future::poll_fn;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;

use rda_base::time::{Clock, ClockJumps, Mono, Wall};
use tokio::sync::Notify;

use crate::tokio::TaskTracker;

/// Timer deadlines are rounded up to a multiple of this.
pub const RESOLUTION: Duration = Duration::from_millis(250);

/// [`RESOLUTION`] in nanoseconds.
const TICK_NANOS: u64 = 250_000_000;

/// When a timer fires.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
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

/// The timers of one shard.
///
/// A timer lives in a slot; its tick's bucket lists the slot. Resetting
/// a timer adds the slot to its new bucket and leaves the old entry
/// behind: an entry only fires its slot when the slot still waits for that
/// tick, so stale entries are skipped (and compacted away when they
/// outnumber the timers).
#[derive(Default)]
struct Wheel {
    slots: Vec<Slot>,
    /// Slots without a timer.
    free: Vec<u32>,
    /// Slot entries by tick.
    buckets: BTreeMap<u64, Vec<u32>>,
    /// Bucket entries, stale ones included.
    entries: usize,
    /// Waiting timers.
    live: usize,
    /// The wall deadlines of [`Deadline::Wall`] timers, by slot.
    wall: HashMap<u32, Wall>,
    /// The tick the shard's task sleeps until; `None` when it has nothing
    /// to wait for.
    armed: Option<u64>,
    /// The service has shut down.
    closed: bool,
}

#[derive(Default)]
struct Slot {
    callback: Option<Callback>,
    /// The tick the timer waits for.
    tick: u64,
    /// Bumped whenever the slot is freed, so handles of earlier timers in
    /// it do nothing.
    generation: u32,
    wall: bool,
}

impl Wheel {
    /// Puts a timer into a slot and returns the slot and its generation;
    /// gives the callback back once the service shut down (or in the
    /// impossible case of four billion waiting timers in one shard).
    fn insert(
        &mut self,
        tick: u64,
        wall: Option<Wall>,
        callback: Callback,
    ) -> Result<(u32, u32), Callback> {
        if self.closed {
            return Err(callback);
        }
        let index = match self.free.pop() {
            Some(index) => index,
            None => {
                let Ok(index) = u32::try_from(self.slots.len()) else {
                    return Err(callback);
                };
                self.slots.push(Slot::default());
                index
            }
        };
        let slot = &mut self.slots[index as usize];
        slot.callback = Some(callback);
        slot.wall = wall.is_some();
        let generation = slot.generation;
        if let Some(wall) = wall {
            self.wall.insert(index, wall);
        }
        self.live += 1;
        self.schedule(index, tick);
        Ok((index, generation))
    }

    /// The slot of a waiting timer, if `generation` is still its timer.
    fn waiting(&mut self, index: u32, generation: u32) -> Option<&mut Slot> {
        self.slots
            .get_mut(index as usize)
            .filter(|slot| slot.generation == generation && slot.callback.is_some())
    }

    /// Makes the timer in `index` wait for `tick`.
    fn schedule(&mut self, index: u32, tick: u64) {
        self.slots[index as usize].tick = tick;
        self.buckets.entry(tick).or_default().push(index);
        self.entries += 1;
        if self.entries > 2 * self.live + 1024 {
            self.compact();
        }
    }

    /// Takes the timer out of `index` and frees the slot.
    fn take(&mut self, index: u32) -> Option<Callback> {
        let slot = &mut self.slots[index as usize];
        let callback = slot.callback.take()?;
        slot.generation = slot.generation.wrapping_add(1);
        if std::mem::take(&mut slot.wall) {
            self.wall.remove(&index);
        }
        self.free.push(index);
        self.live -= 1;
        Some(callback)
    }

    /// Rebuilds the buckets from the slots, dropping stale entries.
    fn compact(&mut self) {
        self.buckets.clear();
        for (index, slot) in self.slots.iter().enumerate() {
            if slot.callback.is_some()
                && let Ok(index) = u32::try_from(index)
            {
                self.buckets.entry(slot.tick).or_default().push(index);
            }
        }
        self.entries = self.live;
    }

    /// Moves the callbacks due at `tick` into `due`.
    fn expire(&mut self, tick: u64, due: &mut Vec<Callback>) {
        while let Some(bucket) = self.buckets.first_entry()
            && *bucket.key() <= tick
        {
            let (at, indices) = bucket.remove_entry();
            self.entries -= indices.len();
            for index in indices {
                if self.slots[index as usize].tick == at
                    && let Some(callback) = self.take(index)
                {
                    due.push(callback);
                }
            }
        }
    }
}

/// One shard: a wheel and the task that fires it.
struct Shard {
    clock: Arc<dyn Clock>,
    wheel: Mutex<Wheel>,
    /// Wakes the task when a timer is due before the tick it sleeps until.
    wake: Notify,
}

impl Shard {
    fn lock(&self) -> MutexGuard<'_, Wheel> {
        // Callbacks run outside the lock, so a poisoned lock only means a
        // panic between two consistent states.
        self.wheel.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The tick `at` fires at.
    fn tick(&self, at: Deadline) -> u64 {
        let now = self.clock.mono();
        let mono = match at {
            Deadline::Mono(at) => at,
            Deadline::Wall(at) => {
                let remaining = at
                    .checked_duration_since(self.clock.wall())
                    .unwrap_or_default();
                now.saturating_add(remaining)
            }
        };
        tick(mono, now)
    }

    /// Wakes the task if `tick` is earlier than what it waits for. Call
    /// with the lock held; returns whether to notify after releasing it.
    fn arm(wheel: &mut Wheel, tick: u64) -> bool {
        let earlier = wheel.armed.is_none_or(|armed| tick < armed);
        if earlier {
            wheel.armed = Some(tick);
        }
        earlier
    }

    async fn run(&self, mut jumps: Option<ClockJumps>) {
        let mut due = Vec::new();
        loop {
            let now = self.clock.mono().as_nanos() / TICK_NANOS;
            let next = {
                let mut wheel = self.lock();
                wheel.expire(now, &mut due);
                let next = wheel.buckets.keys().next().copied();
                wheel.armed = next;
                next
            };
            for callback in due.drain(..) {
                // A panicking callback must not take the other timers with
                // it.
                let _ = catch_unwind(AssertUnwindSafe(callback));
            }
            let sleep = next.map(|tick| {
                self.clock
                    .sleep_until(Mono::from_nanos(tick.saturating_mul(TICK_NANOS)))
            });
            let mut sleep = std::pin::pin!(sleep);
            let notified = self.wake.notified();
            let mut notified = std::pin::pin!(notified);
            let jumped = poll_fn(|cx| {
                if notified.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(false);
                }
                if let Some(sleep) = sleep.as_mut().as_pin_mut()
                    && sleep.poll(cx).is_ready()
                {
                    return Poll::Ready(false);
                }
                if let Some(watch) = &mut jumps {
                    match watch.poll_jump(cx) {
                        Poll::Ready(Some(_)) => return Poll::Ready(true),
                        Poll::Ready(None) => jumps = None,
                        Poll::Pending => {}
                    }
                }
                Poll::Pending
            })
            .await;
            if jumped {
                self.rearm_wall();
            }
        }
    }

    /// Re-evaluates the wall timers after a clock jump.
    fn rearm_wall(&self) {
        let mut wheel = self.lock();
        let walls: Vec<(u32, Wall)> = wheel.wall.iter().map(|(&i, &w)| (i, w)).collect();
        for (index, at) in walls {
            let tick = self.tick(Deadline::Wall(at));
            if wheel.slots[index as usize].tick != tick {
                wheel.schedule(index, tick);
            }
        }
    }

    /// Discards every timer: the service shut down.
    fn close(&self) {
        let callbacks: Vec<Callback> = {
            let mut wheel = self.lock();
            wheel.closed = true;
            let wheel = &mut *wheel;
            let callbacks = wheel
                .slots
                .iter_mut()
                .filter_map(|slot| slot.callback.take())
                .collect();
            *wheel = Wheel {
                closed: true,
                ..Wheel::default()
            };
            callbacks
        };
        // Dropped outside the lock: a callback's drop may use the service.
        drop(callbacks);
    }
}

/// The tick a timer due at `deadline` fires at when inserted at `now`:
/// the deadline rounded up to the next tick, or the current tick (due at
/// once) when the deadline has passed.
fn tick(deadline: Mono, now: Mono) -> u64 {
    if deadline <= now {
        now.as_nanos() / TICK_NANOS
    } else {
        deadline.as_nanos().div_ceil(TICK_NANOS)
    }
}

struct Inner {
    shards: Vec<Arc<Shard>>,
    next_shard: AtomicUsize,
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
        let shards = (0..shards.max(1))
            .map(|_| {
                let shard = Arc::new(Shard {
                    clock: Arc::clone(&clock),
                    wheel: Mutex::default(),
                    wake: Notify::new(),
                });
                let task = Arc::clone(&shard);
                let jumps = clock.subscribe_jumps();
                let cancellation = tracker.cancellation().child();
                drop(tracker.spawn(async move {
                    cancellation
                        .run_until_cancelled(task.run(Some(jumps)))
                        .await;
                    task.close();
                }));
                shard
            })
            .collect();
        Self {
            inner: Arc::new(Inner {
                shards,
                next_shard: AtomicUsize::new(0),
            }),
        }
    }

    /// Runs `callback` once at `at` (rounded up to the next 250 ms). A
    /// deadline in the past fires at once.
    ///
    /// Dropping the returned handle cancels the timer. If the service has
    /// shut down, the timer never fires.
    pub fn insert(&self, at: Deadline, callback: impl FnOnce() + Send + 'static) -> TimerHandle {
        let next = self.inner.next_shard.fetch_add(1, Ordering::Relaxed);
        let shard = Arc::clone(&self.inner.shards[next % self.inner.shards.len()]);
        let tick = shard.tick(at);
        let wall = match at {
            Deadline::Wall(wall) => Some(wall),
            Deadline::Mono(_) => None,
        };
        let mut wheel = shard.lock();
        let inserted = wheel.insert(tick, wall, Box::new(callback));
        let notify = inserted.is_ok() && Shard::arm(&mut wheel, tick);
        drop(wheel);
        if notify {
            shard.wake.notify_one();
        }
        let (index, generation) = match inserted {
            Ok(slot) => slot,
            // The service shut down: the callback is dropped (outside the
            // lock) and the handle does nothing.
            Err(callback) => {
                drop(callback);
                (u32::MAX, 0)
            }
        };
        TimerHandle {
            shard,
            index,
            generation,
        }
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
    shard: Arc<Shard>,
    index: u32,
    generation: u32,
}

impl TimerHandle {
    /// Moves the timer to `at`, as if it had been inserted with it. Does
    /// nothing once the timer has fired.
    pub fn reset(&self, at: Deadline) {
        let tick = self.shard.tick(at);
        let mut wheel = self.shard.lock();
        let Some(slot) = wheel.waiting(self.index, self.generation) else {
            return;
        };
        let was_wall = std::mem::replace(&mut slot.wall, matches!(at, Deadline::Wall(_)));
        match at {
            Deadline::Wall(wall) => {
                wheel.wall.insert(self.index, wall);
            }
            Deadline::Mono(_) if was_wall => {
                wheel.wall.remove(&self.index);
            }
            Deadline::Mono(_) => {}
        }
        wheel.schedule(self.index, tick);
        let notify = Shard::arm(&mut wheel, tick);
        drop(wheel);
        if notify {
            self.shard.wake.notify_one();
        }
    }

    /// Cancels the timer; the same as dropping the handle. Does nothing once
    /// the timer has fired.
    pub fn cancel(self) {}
}

impl Drop for TimerHandle {
    fn drop(&mut self) {
        let mut wheel = self.shard.lock();
        let callback = match wheel.waiting(self.index, self.generation) {
            Some(_) => wheel.take(self.index),
            None => None,
        };
        drop(wheel);
        // Dropped outside the lock: a callback's drop may use the service.
        drop(callback);
    }
}

impl fmt::Debug for TimerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TimerHandle")
            .field("index", &self.index)
            .field("generation", &self.generation)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noop() -> Callback {
        Box::new(|| {})
    }

    fn insert(wheel: &mut Wheel, tick: u64) -> (u32, u32) {
        match wheel.insert(tick, None, noop()) {
            Ok(slot) => slot,
            Err(_) => panic!("the wheel refused the timer"),
        }
    }

    #[test]
    fn deadlines_round_up_to_the_next_tick_and_past_ones_are_due_now() {
        let at = Mono::from_nanos;
        assert_eq!(tick(at(1), at(0)), 1);
        assert_eq!(tick(at(TICK_NANOS), at(0)), 1);
        assert_eq!(tick(at(TICK_NANOS + 1), at(0)), 2);
        // Due at once: the current tick, which the shard fires now.
        assert_eq!(tick(at(TICK_NANOS + 1), at(TICK_NANOS + 1)), 1);
        assert_eq!(tick(at(5), at(3 * TICK_NANOS + 7)), 3);
        assert_eq!(RESOLUTION.as_nanos(), u128::from(TICK_NANOS));
    }

    #[test]
    fn a_reset_leaves_a_stale_entry_that_never_fires_the_timer_early() {
        let mut wheel = Wheel::default();
        let (index, _) = insert(&mut wheel, 4);
        wheel.schedule(index, 8);
        let mut due = Vec::new();
        wheel.expire(4, &mut due);
        assert!(due.is_empty(), "the timer moved to tick 8");
        wheel.expire(8, &mut due);
        assert_eq!(due.len(), 1);
        assert_eq!((wheel.live, wheel.entries), (0, 0));
    }

    #[test]
    fn freed_slots_are_reused_and_old_handles_do_nothing() {
        let mut wheel = Wheel::default();
        let (first, generation) = insert(&mut wheel, 3);
        assert!(wheel.take(first).is_some());
        let (second, newer) = insert(&mut wheel, 5);
        assert_eq!(first, second);
        assert!(wheel.waiting(first, generation).is_none());
        assert!(wheel.waiting(second, newer).is_some());
        // The first timer's entry at tick 3 is stale for the new timer.
        let mut due = Vec::new();
        wheel.expire(3, &mut due);
        assert!(due.is_empty());
    }

    #[test]
    fn stale_entries_are_compacted() {
        let mut wheel = Wheel::default();
        let (index, _) = insert(&mut wheel, 1);
        for tick in 2..5000 {
            wheel.schedule(index, tick);
        }
        assert!(wheel.entries <= 2 * wheel.live + 1024);
        let mut due = Vec::new();
        wheel.expire(4998, &mut due);
        assert!(due.is_empty());
        wheel.expire(4999, &mut due);
        assert_eq!(due.len(), 1);
    }

    #[test]
    fn a_closed_wheel_takes_no_timers() {
        let mut wheel = Wheel {
            closed: true,
            ..Wheel::default()
        };
        assert!(wheel.insert(1, None, noop()).is_err());
    }
}
