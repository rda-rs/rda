//! Handlers that panic again and again are left out for a while.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rda_base::time::Mono;

pub(super) const BREAKER_PANICS: usize = 20;

const BREAKER_WINDOW: Duration = Duration::from_secs(60);

const BREAKER_BASE: Duration = Duration::from_secs(30);

const BREAKER_MAX: Duration = Duration::from_secs(15 * 60);

/// How long after a trip the breaker remembers it: a handler that ran an
/// hour without tripping starts again from the shortest cooldown.
const BREAKER_MEMORY: Duration = Duration::from_secs(60 * 60);

/// The panic breakers of a route: one for each subcommand of a group, so
/// that one that panics does not take the others with it. Made at the first
/// panic.
#[derive(Default)]
pub(super) struct Breakers(Mutex<HashMap<String, Breaker>>);

impl Breakers {
    pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Breaker>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the breaker of `path` is open at `now`, and whether this
    /// call closed the last open one of the route.
    pub(super) fn check(&self, path: &str, now: Mono) -> (bool, bool) {
        let mut breakers = self.lock();
        let Some(breaker) = breakers.get_mut(path) else {
            return (false, false);
        };
        let closed = breaker.close_if_over(now);
        let open = breaker.is_open(now);
        let last = closed && !breakers.values().any(|breaker| breaker.is_open(now));
        (open, last)
    }

    /// Records a panic at `path` of the handler labelled `label`. When that
    /// opened the breaker, returns until when.
    pub(super) fn record_panic(&self, path: &str, now: Mono, label: &str) -> Option<Mono> {
        let mut breakers = self.lock();
        let breaker = breakers.entry(path.to_owned()).or_default();
        breaker
            .record_panic(now, label)
            .then_some(breaker.open_until)
            .flatten()
    }
}

#[derive(Default)]
pub(super) struct Breaker {
    panics: VecDeque<Mono>,
    pub(super) open_until: Option<Mono>,
    trips: u32,
    /// When the breaker last opened.
    last_trip: Option<Mono>,
    /// The handler's `handler` metric label, from the first trip on: the
    /// breaker reports `rda_handler_circuit_open` under it.
    pub(super) label: Option<String>,
}

impl Breaker {
    pub(super) fn is_open(&self, now: Mono) -> bool {
        self.open_until.is_some_and(|until| now < until)
    }

    /// Forgets a cooldown that is over; `true` if there was one, so the
    /// breaker just closed.
    pub(super) fn close_if_over(&mut self, now: Mono) -> bool {
        if self.open_until.is_some_and(|until| now >= until) {
            self.open_until = None;
            return true;
        }
        false
    }

    /// Records a panic of the handler labelled `label`; `true` if it
    /// opened the breaker.
    pub(super) fn record_panic(&mut self, now: Mono, label: &str) -> bool {
        while self
            .panics
            .front()
            .is_some_and(|&at| now.saturating_duration_since(at) >= BREAKER_WINDOW)
        {
            self.panics.pop_front();
        }
        self.panics.push_back(now);
        if self.panics.len() >= BREAKER_PANICS {
            self.panics.clear();
            // Each trip doubles the cooldown, but not for ever: one burst
            // of panics long ago must not keep a command off for the
            // longest cooldown for the rest of the process's life.
            if self
                .last_trip
                .is_some_and(|at| now.saturating_duration_since(at) >= BREAKER_MEMORY)
            {
                self.trips = 0;
            }
            self.last_trip = Some(now);
            let cooldown = BREAKER_BASE
                .saturating_mul(1 << self.trips.min(10))
                .min(BREAKER_MAX);
            self.trips += 1;
            self.open_until = Some(now.saturating_add(cooldown));
            if self.label.is_none() {
                self.label = Some(label.to_owned());
            }
            return true;
        }
        false
    }
}
