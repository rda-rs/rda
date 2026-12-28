//! Guild barriers: the state machine that lets a guild-wide event
//! (`GUILD_DELETE`, the first `GUILD_CREATE` of a guild) run only after the
//! guild's earlier events finished, and hold the later ones until it is done.
//!
//! It never blocks. The dispatcher [`admit`](Gates::admit)s each event of a
//! guild and gets back what may run now; everything else is parked in arrival
//! order. When an admitted event finishes (or is dropped), the caller reports
//! it with [`finish`](Gates::finish) and runs what that releases. A barrier
//! waits for at most a deadline: if an earlier event is stuck, [`expire`]
//! (Gates::expire) detaches it and lets the barrier run anyway, so a handler
//! that never returns cannot hold a guild forever.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::time::Mono;

use super::lanes::Weigh;

/// How long a barrier waits for the guild's earlier events.
pub(crate) const BARRIER_TIMEOUT: Duration = Duration::from_secs(10);

/// Proof that an event was admitted, handed back with [`Gates::finish`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pass {
    generation: u64,
    barrier: bool,
}

impl Pass {
    /// Whether the pass belongs to a barrier.
    pub(crate) fn is_barrier(self) -> bool {
        self.barrier
    }
}

/// Events that may run now, and whether a barrier started waiting.
#[derive(Debug)]
#[must_use]
pub(crate) struct Released<E> {
    /// Run these, in order, each with its pass.
    pub(crate) run: Vec<(E, Pass)>,
    /// A barrier started waiting for earlier events: call
    /// [`Gates::expire`] with this generation at the deadline.
    pub(crate) waiting: Option<(u64, Mono)>,
    /// The oldest parked events of the guild, removed because it had too
    /// much parked. The caller records them as abandoned.
    pub(crate) abandoned: Vec<E>,
}

impl<E> Released<E> {
    fn none() -> Self {
        Self {
            run: Vec::new(),
            waiting: None,
            abandoned: Vec::new(),
        }
    }
}

enum State<E> {
    /// Events run as they come.
    Open,
    /// A barrier waits for the events admitted before it.
    Draining(E),
    /// A barrier runs; everything later is parked.
    Running,
}

struct Gate<E> {
    state: State<E>,
    /// Admitted ordinary events that have not finished.
    active: usize,
    /// Replaced when a stuck event is detached, so its late finish is
    /// ignored. No other gate ever has the same (see [`Gates::next`]).
    generation: u64,
    /// Events that arrived while a barrier was pending, in order.
    parked: VecDeque<(E, bool)>,
    /// The total weight of `parked`.
    parked_bytes: usize,
}

/// The barrier gates of all guilds.
pub(crate) struct Gates<G, E> {
    gates: Mutex<HashMap<G, Gate<E>>>,
    /// The next generation of a gate. It counts for all gates together: an
    /// idle gate is removed, and an event detached from it may finish when
    /// the guild has a new one.
    next: AtomicU64,
}

impl<G: Hash + Eq + Clone, E: Weigh> Gates<G, E> {
    pub(crate) fn new() -> Self {
        Self {
            gates: Mutex::default(),
            next: AtomicU64::new(0),
        }
    }

    /// A generation no gate had before.
    fn generation(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    /// Admits `event` of `guild`; `barrier` marks a guild-wide event.
    /// Beyond `cap` bytes parked, the guild's oldest parked events are
    /// removed; barriers and the newest event are always kept.
    pub(crate) fn admit(
        &self,
        guild: G,
        event: E,
        barrier: bool,
        now: Mono,
        cap: usize,
    ) -> Released<E> {
        let mut gates = self.lock();
        let gate = gates.entry(guild).or_insert_with(|| Gate {
            state: State::Open,
            active: 0,
            generation: self.generation(),
            parked: VecDeque::new(),
            parked_bytes: 0,
        });
        if !matches!(gate.state, State::Open) || !gate.parked.is_empty() {
            gate.parked_bytes += event.weight();
            gate.parked.push_back((event, barrier));
            let mut released = Released::none();
            gate.trim(cap, &mut released.abandoned);
            return released;
        }
        let mut released = Released::none();
        gate.start(event, barrier, now, &mut released);
        released
    }

    /// Reports that an admitted event finished or was dropped; returns what
    /// that releases.
    pub(crate) fn finish(&self, guild: &G, pass: Pass, now: Mono) -> Released<E> {
        let mut gates = self.lock();
        let Some(gate) = gates.get_mut(guild) else {
            return Released::none();
        };
        let mut released = Released::none();
        if pass.barrier {
            gate.state = State::Open;
            gate.pump(now, &mut released);
        } else if pass.generation == gate.generation {
            gate.active -= 1;
            if gate.active == 0
                && let State::Draining(_) = gate.state
                && let State::Draining(barrier) = std::mem::replace(&mut gate.state, State::Running)
            {
                released.run.push((barrier, gate.pass(true)));
            }
        }
        if gate.is_idle() {
            gates.remove(guild);
        }
        released
    }

    /// The barrier of `guild` that started waiting in `generation` waited
    /// long enough: detach the events it waits for and run it.
    pub(crate) fn expire(&self, guild: &G, generation: u64) -> Released<E> {
        let mut gates = self.lock();
        let Some(gate) = gates.get_mut(guild) else {
            return Released::none();
        };
        let mut released = Released::none();
        if gate.generation == generation
            && let State::Draining(_) = gate.state
            && let State::Draining(barrier) = std::mem::replace(&mut gate.state, State::Running)
        {
            gate.generation = self.generation();
            gate.active = 0;
            released.run.push((barrier, gate.pass(true)));
        }
        released
    }

    /// Removes every gate and returns the events they held (barriers
    /// waiting to run and parked events), for a shutdown.
    pub(crate) fn take_all(&self) -> Vec<E> {
        let mut events = Vec::new();
        for (_, gate) in self.lock().drain() {
            if let State::Draining(barrier) = gate.state {
                events.push(barrier);
            }
            events.extend(gate.parked.into_iter().map(|(event, _)| event));
        }
        events
    }

    /// How many guilds have a gate (events in flight or parked).
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.lock().len()
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<G, Gate<E>>> {
        self.gates.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<E: Weigh> Gate<E> {
    /// Moves the oldest parked events to `abandoned` until at most `cap`
    /// bytes are parked.
    fn trim(&mut self, cap: usize, abandoned: &mut Vec<E>) {
        let mut oldest = 0;
        while self.parked_bytes > cap && oldest + 1 < self.parked.len() {
            if self.parked[oldest].1 {
                oldest += 1;
            } else if let Some((event, _)) = self.parked.remove(oldest) {
                self.parked_bytes -= event.weight();
                abandoned.push(event);
            }
        }
    }

    fn pass(&self, barrier: bool) -> Pass {
        Pass {
            generation: self.generation,
            barrier,
        }
    }

    /// Starts `event` on an open gate.
    fn start(&mut self, event: E, barrier: bool, now: Mono, released: &mut Released<E>) {
        if !barrier {
            self.active += 1;
            released.run.push((event, self.pass(false)));
        } else if self.active == 0 {
            self.state = State::Running;
            released.run.push((event, self.pass(true)));
        } else {
            self.state = State::Draining(event);
            released.waiting = Some((self.generation, now.saturating_add(BARRIER_TIMEOUT)));
        }
    }

    /// Starts parked events until one is a barrier that has to wait or run
    /// alone.
    fn pump(&mut self, now: Mono, released: &mut Released<E>) {
        while matches!(self.state, State::Open) {
            let Some((event, barrier)) = self.parked.pop_front() else {
                return;
            };
            self.parked_bytes -= event.weight();
            self.start(event, barrier, now, released);
        }
    }

    fn is_idle(&self) -> bool {
        matches!(self.state, State::Open) && self.active == 0 && self.parked.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Mono = Mono::from_nanos(0);

    impl Weigh for &'static str {
        fn weight(&self) -> usize {
            self.len()
        }
    }

    fn names(released: &Released<&'static str>) -> Vec<&'static str> {
        released.run.iter().map(|(event, _)| *event).collect()
    }

    #[test]
    fn a_barrier_waits_for_earlier_events_and_holds_later_ones() {
        let gates = Gates::new();
        let first = gates.admit(1, "message", false, NOW, usize::MAX);
        assert_eq!(names(&first), ["message"]);
        let delete = gates.admit(1, "delete", true, NOW, usize::MAX);
        assert!(delete.run.is_empty());
        assert_eq!(
            delete.waiting,
            Some((0, NOW.saturating_add(BARRIER_TIMEOUT)))
        );
        assert!(
            gates
                .admit(1, "later", false, NOW, usize::MAX)
                .run
                .is_empty(),
            "parked"
        );
        assert_eq!(
            names(&gates.admit(2, "other guild", false, NOW, usize::MAX)),
            ["other guild"]
        );

        let (_, pass) = first.run[0];
        let released = gates.finish(&1, pass, NOW);
        assert_eq!(names(&released), ["delete"]);
        let (_, barrier) = released.run[0];
        assert_eq!(names(&gates.finish(&1, barrier, NOW)), ["later"]);
    }

    #[test]
    fn a_guild_parks_only_so_much() {
        let gates = Gates::new();
        let create = gates.admit(1, "create", true, NOW, 8);
        let admit = |event, barrier| gates.admit(1, event, barrier, NOW, 8).abandoned;
        assert!(admit("a...", false).is_empty());
        assert!(admit("gone", true).is_empty());
        assert_eq!(admit("b...", false), ["a..."]);
        assert_eq!(admit("c...", false), ["b..."], "never the barrier");
        assert_eq!(admit("larger than all", false), ["c..."]);
        let next = gates.finish(&1, create.run[0].1, NOW);
        assert_eq!(names(&next), ["gone"]);
        let last = gates.finish(&1, next.run[0].1, NOW);
        assert_eq!(names(&last), ["larger than all"]);
        assert!(gates.finish(&1, last.run[0].1, NOW).run.is_empty());
        assert_eq!(gates.len(), 0);
    }

    #[test]
    fn parked_barriers_run_one_at_a_time_and_idle_gates_go_away() {
        let gates = Gates::new();
        let create = gates.admit(1, "create", true, NOW, usize::MAX);
        assert_eq!(names(&create), ["create"], "nothing earlier: runs at once");
        assert!(gates.admit(1, "a", false, NOW, usize::MAX).run.is_empty());
        assert!(
            gates
                .admit(1, "delete", true, NOW, usize::MAX)
                .run
                .is_empty()
        );
        assert!(gates.admit(1, "b", false, NOW, usize::MAX).run.is_empty());

        let after_create = gates.finish(&1, create.run[0].1, NOW);
        assert_eq!(
            names(&after_create),
            ["a"],
            "the next barrier waits for `a`"
        );
        assert!(after_create.waiting.is_some());
        let after_a = gates.finish(&1, after_create.run[0].1, NOW);
        assert_eq!(names(&after_a), ["delete"]);
        let after_delete = gates.finish(&1, after_a.run[0].1, NOW);
        assert_eq!(names(&after_delete), ["b"]);
        let _ = gates.finish(&1, after_delete.run[0].1, NOW);
        assert_eq!(gates.len(), 0);
    }

    #[test]
    fn a_stuck_event_is_detached_when_the_barrier_times_out() {
        let gates = Gates::new();
        let stuck = gates.admit(1, "stuck", false, NOW, usize::MAX);
        let delete = gates.admit(1, "delete", true, NOW, usize::MAX);
        let (generation, _) = delete.waiting.unwrap();
        assert!(
            gates.expire(&1, generation + 1).run.is_empty(),
            "a stale deadline does nothing"
        );
        let expired = gates.expire(&1, generation);
        assert_eq!(names(&expired), ["delete"]);
        // The stuck event finishing late changes nothing.
        assert!(gates.finish(&1, stuck.run[0].1, NOW).run.is_empty());
        let _ = gates.finish(&1, expired.run[0].1, NOW);
        assert_eq!(gates.len(), 0);
    }

    #[test]
    fn a_detached_event_does_not_end_one_of_a_later_gate() {
        let gates = Gates::new();
        let stuck = gates.admit(1, "stuck", false, NOW, usize::MAX);
        let delete = gates.admit(1, "delete", true, NOW, usize::MAX);
        let expired = gates.expire(&1, delete.waiting.unwrap().0);
        let _ = gates.finish(&1, expired.run[0].1, NOW);
        assert_eq!(gates.len(), 0, "the idle gate is gone");

        // The bot is back in the guild, and the event is still running.
        let running = gates.admit(1, "message", false, NOW, usize::MAX);
        let next = gates.admit(1, "next delete", true, NOW, usize::MAX);
        assert!(next.run.is_empty(), "it waits for the message");
        assert!(gates.finish(&1, stuck.run[0].1, NOW).run.is_empty());
        let released = gates.finish(&1, running.run[0].1, NOW);
        assert_eq!(names(&released), ["next delete"]);
    }
}
