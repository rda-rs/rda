//! [`Waiting`]: the requests that wait for a permit, in lines by route.
//!
//! The limiter task asks it which route comes next. Every answer comes from
//! an ordered index, so its cost does not grow with the number of routes
//! that wait: a bot that wrote to thousands of channels at once would
//! otherwise look at all of them for each response.
//!
//! A route with waiters is in one of two places. It is *ready* when nothing
//! but the global limit is known to stand in the way of its first waiter,
//! and set aside until *later* when its bucket is empty or not known yet.

use std::collections::{BTreeMap, HashMap, VecDeque};

use rda_base::time::Mono;

use super::actor::Reply;
use crate::client::Priority;
use crate::route::{Major, RouteKey, RouteKind};
use crate::sync::Sender;

/// Every priority, the first to go first.
const PRIORITIES: [Priority; 4] = [
    Priority::Interaction,
    Priority::Realtime,
    Priority::Background,
    Priority::Bulk,
];

/// A request that waits for its permit.
pub(super) struct Waiter {
    pub(super) kind: RouteKind,
    pub(super) priority: Priority,
    /// Arrival order across all routes, for fairness within a priority.
    pub(super) seq: u64,
    pub(super) deadline: Mono,
    pub(super) reply: Sender<Reply>,
}

impl Waiter {
    /// Whether the request counts against the global limit.
    pub(super) fn is_gated(&self) -> bool {
        self.kind == RouteKind::Standard
    }
}

/// Where a route is, with what finds it in the index again.
#[derive(Clone, Copy)]
enum Place {
    /// In `free` or, if `gated`, in `gated` and `deadlines`.
    Ready {
        gated: bool,
        priority: Priority,
        seq: u64,
        deadline: Mono,
    },
    /// In `later`.
    Later { at: Mono, seq: u64 },
}

/// The waiters of one route, oldest first.
#[derive(Default)]
struct Line {
    waiters: VecDeque<Waiter>,
    /// `None` only while the limiter looks at the route.
    place: Option<Place>,
}

/// The waiting requests. See the [module docs](self).
///
/// Each index holds a route under the arrival number of its first waiter,
/// which is unique.
#[derive(Default)]
pub(super) struct Waiting {
    lines: HashMap<RouteKey, Line>,
    /// The routes of `lines` by major parameter. Buckets are never shared
    /// across major parameters, so a response concerns only the routes of
    /// its own; there are at most as many as Discord has route templates.
    by_major: HashMap<Major, Vec<RouteKey>>,
    /// Ready routes whose first waiter ignores the global limit.
    free: BTreeMap<(Priority, u64), RouteKey>,
    /// Ready routes whose first waiter needs a place in the global window.
    gated: BTreeMap<(Priority, u64), RouteKey>,
    /// The routes of `gated` by the deadline of their first waiter.
    deadlines: BTreeMap<(Mono, u64), RouteKey>,
    /// The routes of the waiters that are not the first of their line, by
    /// deadline: the first one may wait much longer than they can.
    behind: BTreeMap<(Mono, u64), RouteKey>,
    /// The routes to look at again, by when.
    later: BTreeMap<(Mono, u64), RouteKey>,
}

impl Waiting {
    /// Whether nobody waits.
    pub(super) fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Whether a new request on `key` has no other to let go first at `now`:
    /// none on its own route, and on the others none that could go.
    pub(super) fn has_nobody_before(&self, key: RouteKey, now: Mono) -> bool {
        self.free.is_empty()
            && self.gated.is_empty()
            && self.next_due().is_none_or(|due| due > now)
            && !self.lines.contains_key(&key)
    }

    /// Adds a request to the end of its route's line. The caller
    /// [`take_out`](Self::take_out)s the route and finds its place next.
    pub(super) fn push(&mut self, key: RouteKey, waiter: Waiter) {
        let line = self.lines.entry(key).or_insert_with(|| {
            self.by_major.entry(key.major).or_default().push(key);
            Line::default()
        });
        if !line.waiters.is_empty() {
            self.behind.insert((waiter.deadline, waiter.seq), key);
        }
        line.waiters.push_back(waiter);
    }

    /// Takes `key` out of the indexes, to look at it, and returns the
    /// arrival number it had there. It has to be put back with
    /// [`put_ready`](Self::put_ready) or [`put_later`](Self::put_later)
    /// while it has waiters.
    pub(super) fn take_out(&mut self, key: RouteKey) -> Option<u64> {
        match self.lines.get_mut(&key)?.place.take()? {
            Place::Ready {
                gated: true,
                priority,
                seq,
                deadline,
            } => {
                self.gated.remove(&(priority, seq));
                self.deadlines.remove(&(deadline, seq));
                Some(seq)
            }
            Place::Ready { priority, seq, .. } => {
                self.free.remove(&(priority, seq));
                Some(seq)
            }
            Place::Later { at, seq } => {
                self.later.remove(&(at, seq));
                Some(seq)
            }
        }
    }

    /// The first waiter of `key` whose caller is still there; abandoned ones
    /// before it are dropped. Without one the route is forgotten. The route
    /// has to be [taken out](Self::take_out).
    pub(super) fn first(&mut self, key: RouteKey) -> Option<&Waiter> {
        let waiters = &mut self.lines.get_mut(&key)?.waiters;
        while let Some(first) = waiters.front() {
            self.behind.remove(&(first.deadline, first.seq));
            if !first.reply.is_closed() {
                break;
            }
            waiters.pop_front();
        }
        if waiters.is_empty() {
            self.forget(key);
            return None;
        }
        self.lines.get(&key)?.waiters.front()
    }

    /// Takes the first waiter of `key` out of its line, after
    /// [`first`](Self::first) named it.
    pub(super) fn pop(&mut self, key: RouteKey) -> Option<Waiter> {
        self.lines.get_mut(&key)?.waiters.pop_front()
    }

    /// Takes out a waiter whose deadline has come while others are still
    /// before it in its line.
    pub(super) fn pop_overdue(&mut self, now: Mono) -> Option<Waiter> {
        while self.next_deadline().is_some_and(|deadline| deadline <= now) {
            let ((_, seq), key) = self.behind.pop_first()?;
            let Some(line) = self.lines.get_mut(&key) else {
                continue;
            };
            if let Ok(index) = line.waiters.binary_search_by_key(&seq, |waiter| waiter.seq) {
                return line.waiters.remove(index);
            }
        }
        None
    }

    /// The next deadline of a waiter that is not the first of its line.
    pub(super) fn next_deadline(&self) -> Option<Mono> {
        self.behind.first_key_value().map(|(&(at, _), _)| at)
    }

    fn forget(&mut self, key: RouteKey) {
        self.lines.remove(&key);
        if let Some(routes) = self.by_major.get_mut(&key.major) {
            routes.retain(|route| *route != key);
            if routes.is_empty() {
                self.by_major.remove(&key.major);
            }
        }
    }

    /// Makes `key` ready, in the order of its first waiter.
    pub(super) fn put_ready(&mut self, key: RouteKey) {
        let Some(line) = self.lines.get_mut(&key) else {
            return;
        };
        let Some(first) = line.waiters.front() else {
            return;
        };
        let (gated, priority, seq, deadline) =
            (first.is_gated(), first.priority, first.seq, first.deadline);
        line.place = Some(Place::Ready {
            gated,
            priority,
            seq,
            deadline,
        });
        if gated {
            self.gated.insert((priority, seq), key);
            self.deadlines.insert((deadline, seq), key);
        } else {
            self.free.insert((priority, seq), key);
        }
    }

    /// Sets `key` aside until `at`.
    pub(super) fn put_later(&mut self, key: RouteKey, at: Mono) {
        let Some(line) = self.lines.get_mut(&key) else {
            return;
        };
        let Some(seq) = line.waiters.front().map(|first| first.seq) else {
            return;
        };
        line.place = Some(Place::Later { at, seq });
        self.later.insert((at, seq), key);
    }

    /// A route set aside until `now` or earlier.
    pub(super) fn due(&self, now: Mono) -> Option<RouteKey> {
        let (&(at, _), &key) = self.later.first_key_value()?;
        (at <= now).then_some(key)
    }

    /// When the next route set aside is due.
    pub(super) fn next_due(&self) -> Option<Mono> {
        self.later.first_key_value().map(|(&(at, _), _)| at)
    }

    /// A ready route whose first waiter cannot wait until the global gate
    /// `opens`.
    pub(super) fn too_late(&self, opens: Mono) -> Option<RouteKey> {
        let (&(deadline, _), &key) = self.deadlines.first_key_value()?;
        (deadline < opens).then_some(key)
    }

    /// Whether a ready route waits only for the global gate.
    pub(super) fn waits_for_gate(&self) -> bool {
        !self.gated.is_empty()
    }

    /// The priorities of the routes that may go now, the first to go first;
    /// `open` says whether the global gate is.
    pub(super) fn priorities(&self, open: bool) -> Vec<Priority> {
        PRIORITIES
            .into_iter()
            .filter(|priority| self.oldest(*priority, open).is_some())
            .collect()
    }

    /// The ready route of `priority` that has waited longest, of those that
    /// may go now.
    pub(super) fn oldest(&self, priority: Priority, open: bool) -> Option<RouteKey> {
        let first = |index: &BTreeMap<(Priority, u64), RouteKey>| {
            index
                .range((priority, 0)..=(priority, u64::MAX))
                .next()
                .map(|(&(_, seq), &key)| (seq, key))
        };
        let free = first(&self.free);
        let gated = if open { first(&self.gated) } else { None };
        free.into_iter()
            .chain(gated)
            .min_by_key(|(seq, _)| *seq)
            .map(|(_, key)| key)
    }

    /// The routes set aside that a response on a route of `major` may
    /// concern: those that can share its bucket.
    pub(super) fn set_aside_with(&self, major: Major) -> Vec<RouteKey> {
        let Some(routes) = self.by_major.get(&major) else {
            return Vec::new();
        };
        let is_later = |key: &RouteKey| {
            self.lines
                .get(key)
                .is_some_and(|line| matches!(line.place, Some(Place::Later { .. })))
        };
        routes.iter().copied().filter(is_later).collect()
    }
}
