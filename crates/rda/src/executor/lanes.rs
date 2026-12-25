//! Per-key event queues: the state machine of the keyed executor, without
//! tasks or IO.
//!
//! Every key with work has a lane: a queue and exactly one drain task. The
//! dispatcher [`enqueue`](Lanes::enqueue)s; when that creates the lane, the
//! caller starts the drain task, which calls [`pop_or_retire`]
//! (Lanes::pop_or_retire) until it returns `None`. Popping the last event and
//! retiring the lane happen in one critical section: if they were two, the
//! dispatcher could enqueue between them onto a lane whose drain task has
//! already decided to stop, and that event would wait forever.
//!
//! The lanes are spread over a few independently locked shards by key hash,
//! so the dispatcher and many drain tasks rarely contend. Locks are held only
//! for a few map and queue operations; nothing runs user code under them.

use std::collections::VecDeque;
use std::collections::hash_map::{Entry, HashMap};
use std::hash::{BuildHasher, Hash, RandomState};
use std::sync::PoisonError;
#[cfg(not(all(test, rda_loom)))]
use std::sync::{Mutex, MutexGuard};

#[cfg(all(test, rda_loom))]
use loom::sync::{Mutex, MutexGuard};

/// The size of a queued item, for the per-key byte cap.
pub(crate) trait Weigh {
    /// The item's size in bytes.
    fn weight(&self) -> usize;
}

/// What [`Lanes::enqueue`] did.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub(crate) struct Enqueued<E> {
    /// The key had no lane: the caller must start its drain task.
    pub(crate) start: bool,
    /// The oldest events of the key, removed because its queue went over the
    /// per-key cap. The caller records them as abandoned.
    pub(crate) abandoned: Vec<E>,
    /// The events the key has waiting now, the new one included (an event
    /// its drain task already took out to run is not counted).
    pub(crate) depth: usize,
}

struct Lane<E> {
    queue: VecDeque<E>,
    /// The total weight of `queue`.
    bytes: usize,
}

/// One independently locked part of the lanes.
type Shard<K, E> = Mutex<HashMap<K, Lane<E>>>;

/// Per-key queues. See the [module docs](self).
pub(crate) struct Lanes<K, E> {
    shards: Box<[Shard<K, E>]>,
    hasher: RandomState,
}

impl<K: Hash + Eq + Clone, E: Weigh> Lanes<K, E> {
    /// Lanes over `shards` locks (at least one).
    pub(crate) fn new(shards: usize) -> Self {
        Self {
            shards: (0..shards.max(1))
                .map(|_| Mutex::new(HashMap::new()))
                .collect(),
            hasher: RandomState::new(),
        }
    }

    /// Queues `event` on `key`'s lane, creating the lane if the key had none.
    /// Beyond `cap` bytes queued, the key's oldest events are removed and
    /// returned; the newest event is always kept.
    pub(crate) fn enqueue(&self, key: K, event: E, cap: usize) -> Enqueued<E> {
        let weight = event.weight();
        let mut shard = self.shard(&key);
        let (lane, start) = match shard.entry(key) {
            Entry::Occupied(entry) => (entry.into_mut(), false),
            Entry::Vacant(entry) => (
                entry.insert(Lane {
                    queue: VecDeque::new(),
                    bytes: 0,
                }),
                true,
            ),
        };
        lane.queue.push_back(event);
        lane.bytes += weight;
        let mut abandoned = Vec::new();
        while lane.bytes > cap && lane.queue.len() > 1 {
            if let Some(oldest) = lane.queue.pop_front() {
                lane.bytes -= oldest.weight();
                abandoned.push(oldest);
            }
        }
        Enqueued {
            start,
            abandoned,
            depth: lane.queue.len(),
        }
    }

    /// The next event of `key`, or `None` after retiring its lane. Called
    /// only by the key's drain task; after `None` the task must stop.
    pub(crate) fn pop_or_retire(&self, key: &K) -> Option<E> {
        let mut shard = self.shard(key);
        let lane = shard.get_mut(key)?;
        match lane.queue.pop_front() {
            Some(event) => {
                lane.bytes -= event.weight();
                let capacity = lane.queue.capacity();
                if lane.queue.len() < capacity / 4 && capacity > 64 {
                    lane.queue.shrink_to(capacity / 2);
                }
                Some(event)
            }
            None => {
                shard.remove(key);
                None
            }
        }
    }

    /// Empties the queue holding the most bytes and returns its events, for
    /// the backpressure ladder. The lane stays: its drain task still runs and
    /// retires it. Returns nothing when every queue is empty.
    pub(crate) fn abandon_heaviest(&self) -> Vec<E> {
        self.abandon_heaviest_from(1, |_| true)
            .map_or_else(Vec::new, |(_, events)| events)
    }

    /// Like [`abandon_heaviest`](Self::abandon_heaviest), among the queues
    /// that hold at least `least` bytes and whose oldest event `counts`.
    /// Returns the key too, and `None` when there is no such queue.
    pub(crate) fn abandon_heaviest_from(
        &self,
        least: usize,
        counts: impl Fn(&E) -> bool,
    ) -> Option<(K, Vec<E>)> {
        let mut heaviest: Option<(usize, usize, K)> = None;
        for (index, shard) in self.shards.iter().enumerate() {
            let shard = lock(shard);
            for (key, lane) in shard.iter() {
                if lane.bytes >= least
                    && lane.bytes > heaviest.as_ref().map_or(0, |(bytes, _, _)| *bytes)
                    && lane.queue.front().is_some_and(&counts)
                {
                    heaviest = Some((lane.bytes, index, key.clone()));
                }
            }
        }
        let (_, index, key) = heaviest?;
        let mut shard = lock(&self.shards[index]);
        // Retired in between: nothing left to abandon.
        let lane = shard.get_mut(&key)?;
        lane.bytes = 0;
        let events = std::mem::take(&mut lane.queue).into();
        Some((key, events))
    }

    /// How many keys have a lane (queued or running).
    pub(crate) fn active_keys(&self) -> usize {
        self.shards.iter().map(|shard| lock(shard).len()).sum()
    }

    /// How many events wait across all keys.
    pub(crate) fn queued(&self) -> usize {
        self.shards
            .iter()
            .map(|shard| {
                lock(shard)
                    .values()
                    .map(|lane| lane.queue.len())
                    .sum::<usize>()
            })
            .sum()
    }

    fn shard(&self, key: &K) -> MutexGuard<'_, HashMap<K, Lane<E>>> {
        // Truncating the hash is fine: it only picks a shard.
        #[allow(clippy::cast_possible_truncation)]
        let index = self.hasher.hash_one(key) as usize % self.shards.len();
        lock(&self.shards[index])
    }
}

/// Locks a shard. A panic never happens under these locks (no user code
/// runs there), but recover from poison anyway rather than spread it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(all(test, not(rda_loom)))]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    struct Event(u32, usize);

    impl Weigh for Event {
        fn weight(&self) -> usize {
            self.1
        }
    }

    fn lanes() -> Lanes<u8, Event> {
        Lanes::new(4)
    }

    #[test]
    fn the_first_event_of_a_key_starts_its_lane_and_the_rest_queue() {
        let lanes = lanes();
        let first = lanes.enqueue(1, Event(1, 10), 100);
        assert!(first.start && first.depth == 1);
        let second = lanes.enqueue(1, Event(2, 10), 100);
        assert!(!second.start && second.depth == 2);
        assert!(lanes.enqueue(2, Event(3, 10), 100).start, "another key");
        assert_eq!((lanes.active_keys(), lanes.queued()), (2, 3));
        assert_eq!(lanes.pop_or_retire(&1), Some(Event(1, 10)));
        assert_eq!(lanes.pop_or_retire(&1), Some(Event(2, 10)));
        // Empty: the lane retires, so the next event starts a new drain task.
        assert_eq!(lanes.pop_or_retire(&1), None);
        assert_eq!(lanes.active_keys(), 1);
        assert!(lanes.enqueue(1, Event(4, 10), 100).start);
    }

    #[test]
    fn a_key_over_its_cap_loses_its_oldest_events_but_never_the_newest() {
        let lanes = lanes();
        for n in 0..3 {
            assert!(lanes.enqueue(1, Event(n, 30), 100).abandoned.is_empty());
        }
        // 4 × 30 bytes > 100: the oldest goes, and the depth is what is
        // left.
        let over = lanes.enqueue(1, Event(3, 30), 100);
        assert_eq!((over.abandoned, over.depth), (vec![Event(0, 30)], 3));
        assert_eq!(
            lanes.enqueue(1, Event(4, 30), 100).abandoned,
            [Event(1, 30)]
        );
        assert_eq!(lanes.queued(), 3);
        assert_eq!(lanes.pop_or_retire(&1), Some(Event(2, 30)));
        let huge = lanes.enqueue(2, Event(9, 500), 100);
        assert!(
            huge.start && huge.abandoned.is_empty(),
            "a single event is always kept"
        );
    }

    #[test]
    fn abandoning_the_heaviest_key_keeps_its_lane_running() {
        let lanes = lanes();
        let _ = lanes.enqueue(1, Event(1, 10), 100);
        let _ = lanes.enqueue(2, Event(2, 40), 100);
        let _ = lanes.enqueue(2, Event(3, 40), 100);
        assert_eq!(lanes.abandon_heaviest(), [Event(2, 40), Event(3, 40)]);
        assert_eq!(lanes.active_keys(), 2, "the drain task of key 2 retires it");
        assert_eq!(lanes.pop_or_retire(&2), None);
        assert_eq!(lanes.abandon_heaviest(), [Event(1, 10)]);
        assert_eq!(lanes.abandon_heaviest(), []);
    }
}

/// Tries every order in which the threads can run.
#[cfg(all(test, rda_loom))]
mod loom_tests {
    use loom::sync::Arc;
    use loom::thread;

    use super::*;

    impl Weigh for u32 {
        fn weight(&self) -> usize {
            1
        }
    }

    /// What a drain task does: runs the events of its key until none is left.
    fn drain(lanes: &Lanes<u8, u32>, ran: &Mutex<Vec<u32>>) {
        while let Some(event) = lanes.pop_or_retire(&1) {
            lock(ran).push(event);
        }
    }

    #[test]
    fn every_event_runs_once_and_in_order_while_lanes_retire() {
        loom::model(|| {
            let lanes = Arc::new(Lanes::new(1));
            let ran = Arc::new(Mutex::new(Vec::new()));
            let mut tasks = Vec::new();
            for event in 0..3 {
                if lanes.enqueue(1, event, 100).start {
                    let (lanes, ran) = (Arc::clone(&lanes), Arc::clone(&ran));
                    tasks.push(thread::spawn(move || drain(&lanes, &ran)));
                }
            }
            for task in tasks {
                task.join().unwrap();
            }
            assert_eq!(*lock(&ran), [0, 1, 2]);
            assert_eq!(lanes.active_keys(), 0);
        });
    }

    #[test]
    fn an_abandoned_event_does_not_run_and_the_others_do() {
        loom::model(|| {
            let lanes = Arc::new(Lanes::new(1));
            let ran = Arc::new(Mutex::new(Vec::new()));
            let started = lanes.enqueue(1, 0, 100).start && !lanes.enqueue(1, 1, 100).start;
            assert!(started);
            let task = {
                let (lanes, ran) = (Arc::clone(&lanes), Arc::clone(&ran));
                thread::spawn(move || drain(&lanes, &ran))
            };
            let mut seen = lanes.abandon_heaviest();
            task.join().unwrap();
            seen.extend(lock(&ran).iter());
            seen.sort_unstable();
            assert_eq!(seen, [0, 1]);
            assert_eq!(lanes.active_keys(), 0);
        });
    }
}
