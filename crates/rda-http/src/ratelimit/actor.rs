//! [`RateLimiter`]: one task that hands out permits to send requests.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use rda_base::rt::{Runtime, TaskHandle};
use rda_base::time::{Clock, Mono};

use super::headers::{RateLimitHeaders, TooMany};
use super::state::{Decision, Limiter};
use crate::client::Priority;
use crate::route::{Route, RouteKey, RouteKind};
use crate::sync::{Mailbox, Sender, oneshot};

/// Discord's default global limit, requests per second.
// discord: discord-api-docs topics/rate-limits.mdx (Global Rate Limit: 50 requests per second)
pub const DEFAULT_GLOBAL_PER_SECOND: u32 = 50;

/// Why [`RateLimiter::acquire`] gave no permit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AcquireError {
    /// The request would have had to wait longer than its `max_wait`.
    RateLimited {
        /// When the request could have gone.
        retry_after: Duration,
    },
    /// The rate limiter task is gone (it was shut down or crashed).
    Unavailable,
}

impl fmt::Display for AcquireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RateLimited { retry_after } => write!(
                f,
                "rate limited for {retry_after:?}, longer than the request may wait; \
                 retry later or raise its max_wait"
            ),
            Self::Unavailable => f.write_str(
                "the rate limiter is not running; the client is shutting down or restarting it",
            ),
        }
    }
}

impl std::error::Error for AcquireError {}

enum Reply {
    Granted(Grant),
    Rejected(Duration),
}

/// A grant on its way to the caller. If it is dropped undelivered (the
/// caller's future went away between the grant and its next poll), its
/// slots go back to the limiter: the request was never sent.
struct Grant {
    key: RouteKey,
    kind: RouteKind,
    mailbox: Option<Mailbox<Message>>,
}

impl Grant {
    /// Takes the grant over: the caller will send the request.
    fn accept(mut self) {
        self.mailbox = None;
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        if let Some(mailbox) = self.mailbox.take() {
            // A closed mailbox means the limiter is gone; nothing to give back.
            let _ = mailbox.push(Message::Refund {
                key: self.key,
                kind: self.kind,
            });
        }
    }
}

enum Message {
    Acquire {
        key: RouteKey,
        kind: RouteKind,
        priority: Priority,
        max_wait: Duration,
        reply: Sender<Reply>,
    },
    Complete {
        key: RouteKey,
        kind: RouteKind,
        headers: Option<RateLimitHeaders>,
        too_many: Option<TooMany>,
    },
    /// A grant was never delivered: give its slots back.
    Refund { key: RouteKey, kind: RouteKind },
}

/// Hands out permits to send REST requests within Discord's rate limits.
///
/// All requests of a client ask one task for a permit, which keeps the
/// bucket state in one place: it learns buckets from response headers, lets
/// only one request through on a route whose bucket is unknown, applies the
/// global limit and releases waiters in order, with one timer per route.
///
/// Cloning gives another handle to the same limiter. The task ends when the
/// last handle and the last permit are dropped; waiting requests then fail
/// with [`AcquireError::Unavailable`].
#[derive(Clone)]
pub struct RateLimiter {
    mailbox: Mailbox<Message>,
}

impl RateLimiter {
    /// Starts the limiter task on `runtime`, timing with `clock`, allowing
    /// `global_per_second` ordinary requests per second.
    pub fn spawn(
        runtime: &dyn Runtime,
        clock: Arc<dyn Clock>,
        global_per_second: u32,
    ) -> (Self, TaskHandle) {
        let mailbox = Mailbox::new();
        let task = Actor {
            mailbox: mailbox.clone(),
            clock,
            limiter: Limiter::new(global_per_second),
            queues: HashMap::new(),
            next_seq: 0,
            shares: Shares::default(),
            timers: HashMap::new(),
        };
        let handle = runtime.spawn(Box::pin(task.run()));
        (Self { mailbox }, handle)
    }

    /// Waits for a permit to send a request on `route`.
    ///
    /// Requests on one route are granted in the order they asked. When
    /// requests on several routes wait for the global limit, `priority`
    /// decides who goes first (see [`Priority`]). Dropping the returned future
    /// before it resolves gives its place up.
    ///
    /// # Errors
    ///
    /// [`AcquireError::RateLimited`] when the permit would come later than
    /// `max_wait` from now (a `max_wait` of zero never waits);
    /// [`AcquireError::Unavailable`] when the limiter task is gone.
    pub async fn acquire(
        &self,
        route: &Route,
        priority: Priority,
        max_wait: Duration,
    ) -> Result<Permit, AcquireError> {
        let (reply, response) = oneshot();
        let message = Message::Acquire {
            key: route.key(),
            kind: route.kind(),
            priority,
            max_wait,
            reply,
        };
        if self.mailbox.push(message).is_err() {
            return Err(AcquireError::Unavailable);
        }
        match response.await {
            Some(Reply::Granted(grant)) => {
                grant.accept();
                Ok(Permit {
                    key: Some(route.key()),
                    kind: route.kind(),
                    mailbox: self.mailbox.clone(),
                })
            }
            Some(Reply::Rejected(retry_after)) => Err(AcquireError::RateLimited { retry_after }),
            None => Err(AcquireError::Unavailable),
        }
    }
}

impl fmt::Debug for RateLimiter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RateLimiter").finish_non_exhaustive()
    }
}

/// Permission to send one request. Report its response with
/// [`complete`](Self::complete).
///
/// Dropping a permit without completing it tells the limiter the response is
/// unknown (for example after a network error); the slot is not given back,
/// because the request may have reached Discord.
#[must_use = "a permit is for sending a request and reporting its response"]
pub struct Permit {
    key: Option<RouteKey>,
    kind: RouteKind,
    mailbox: Mailbox<Message>,
}

impl Permit {
    /// Reports the response: its rate limit headers and, for a 429, its
    /// classification.
    pub fn complete(mut self, headers: Option<RateLimitHeaders>, too_many: Option<TooMany>) {
        if let Some(key) = self.key.take() {
            // A closed mailbox means the limiter is gone; nothing to tell.
            let _ = self.mailbox.push(Message::Complete {
                key,
                kind: self.kind,
                headers,
                too_many,
            });
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let _ = self.mailbox.push(Message::Complete {
                key,
                kind: self.kind,
                headers: None,
                too_many: None,
            });
        }
    }
}

impl fmt::Debug for Permit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Permit")
            .field("route", &self.key.map(|key| key.template))
            .finish()
    }
}

struct Waiter {
    kind: RouteKind,
    priority: Priority,
    /// Arrival order across all routes, for fairness within a priority.
    seq: u64,
    deadline: Mono,
    reply: Sender<Reply>,
}

/// Smooth weighted round robin over the priorities that have waiters: each
/// pick adds every candidate's weight to its credit, takes the one with the
/// most credit and charges it the candidates' total, so picks follow the
/// weights closely even over short runs.
#[derive(Default)]
struct Shares {
    credit: [i64; 3],
}

impl Shares {
    /// Picks one of `candidates` (non-interaction priorities).
    fn pick(&mut self, candidates: &[Priority]) -> Option<Priority> {
        let index = |p: Priority| match p {
            Priority::Background => 1,
            Priority::Bulk => 2,
            _ => 0,
        };
        let total: i64 = candidates.iter().map(|p| i64::from(p.weight())).sum();
        for &p in candidates {
            self.credit[index(p)] += i64::from(p.weight());
        }
        let chosen = *candidates
            .iter()
            .max_by_key(|p| (self.credit[index(**p)], std::cmp::Reverse(**p)))?;
        self.credit[index(chosen)] -= total;
        Some(chosen)
    }
}

struct Actor {
    mailbox: Mailbox<Message>,
    clock: Arc<dyn Clock>,
    limiter: Limiter,
    queues: HashMap<RouteKey, VecDeque<Waiter>>,
    next_seq: u64,
    shares: Shares,
    /// When each waiting route should be looked at again.
    timers: HashMap<RouteKey, Mono>,
}

impl Actor {
    async fn run(mut self) {
        let mut sleep = self.clock.sleep_until(Mono::from_nanos(u64::MAX));
        loop {
            let message = poll_fn(|cx| {
                if let Poll::Ready(message) = self.mailbox.poll_recv(cx) {
                    return Poll::Ready(Some(message));
                }
                if self.mailbox.is_last() {
                    return Poll::Ready(None);
                }
                Pin::new(&mut sleep).poll(cx).map(|()| None)
            })
            .await;
            if message.is_none() && self.mailbox.is_last() {
                // No handle or permit is left: stop, failing whoever still waits.
                self.mailbox.close();
                return;
            }
            let now = self.clock.mono();
            let mut due: Vec<RouteKey> = self
                .timers
                .iter()
                .filter(|(_, at)| **at <= now)
                .map(|(key, _)| *key)
                .collect();
            match message {
                Some(Message::Acquire {
                    key,
                    kind,
                    priority,
                    max_wait,
                    reply,
                }) => {
                    self.next_seq += 1;
                    let waiter = Waiter {
                        kind,
                        priority,
                        seq: self.next_seq,
                        deadline: now + max_wait,
                        reply,
                    };
                    self.queues.entry(key).or_default().push_back(waiter);
                    due.push(key);
                }
                Some(Message::Complete {
                    key,
                    kind,
                    headers,
                    too_many,
                }) => {
                    self.limiter
                        .update(key, kind, headers.as_ref(), too_many, now);
                    // A response can open the route, its bucket or the global gate.
                    due.extend(self.queues.keys().copied());
                }
                Some(Message::Refund { key, kind }) => {
                    self.limiter.refund(key, kind);
                    // The slot may be the route's, its bucket's or a global one.
                    due.extend(self.queues.keys().copied());
                }
                None => {}
            }
            for key in &due {
                self.timers.remove(key);
            }
            self.pump(due, now);
            let next = self
                .timers
                .values()
                .min()
                .copied()
                .unwrap_or(Mono::from_nanos(u64::MAX));
            sleep.reset(next);
        }
    }

    /// Serves the waiters of the `due` routes one grant at a time, so that
    /// when the global limit runs out mid-way, the grants went by priority:
    /// interactions first, then the others by weight, oldest first within a
    /// priority. A route leaves the round once it cannot grant more.
    fn pump(&mut self, mut due: Vec<RouteKey>, now: Mono) {
        let mut seen = HashSet::new();
        due.retain(|key| seen.insert(*key));
        loop {
            due.retain(|key| self.queues.contains_key(key));
            let heads: Vec<(RouteKey, Priority, u64)> = due
                .iter()
                .filter_map(|key| {
                    let waiter = self.queues.get(key)?.front()?;
                    Some((*key, waiter.priority, waiter.seq))
                })
                .collect();
            let wanted = if heads.iter().any(|(_, p, _)| *p == Priority::Interaction) {
                Priority::Interaction
            } else {
                let mut classes: Vec<Priority> = heads.iter().map(|(_, p, _)| *p).collect();
                classes.sort_unstable();
                classes.dedup();
                match self.shares.pick(&classes) {
                    Some(priority) => priority,
                    None => return,
                }
            };
            let Some((key, _, _)) = heads
                .iter()
                .filter(|(_, p, _)| *p == wanted)
                .min_by_key(|(_, _, seq)| *seq)
                .copied()
            else {
                return;
            };
            if !self.step(key, now) {
                due.retain(|other| *other != key);
            }
        }
    }

    /// Grants the first live waiter of `key` if it may go now, rejecting or
    /// dropping waiters ahead of it that cannot; returns whether one was
    /// granted. Otherwise schedules the route's next look.
    fn step(&mut self, key: RouteKey, now: Mono) -> bool {
        let Some(queue) = self.queues.get_mut(&key) else {
            return false;
        };
        let mut granted = false;
        while let Some(waiter) = queue.front() {
            if waiter.reply.is_closed() {
                queue.pop_front();
                continue;
            }
            match self.limiter.check(key, waiter.kind, now) {
                Decision::Go => {
                    if let Some(waiter) = queue.pop_front() {
                        let grant = Grant {
                            key,
                            kind: waiter.kind,
                            mailbox: Some(self.mailbox.clone()),
                        };
                        match waiter.reply.send(Reply::Granted(grant)) {
                            Ok(()) => granted = true,
                            Err(Reply::Granted(grant)) => {
                                grant.accept();
                                self.limiter.refund(key, waiter.kind);
                            }
                            Err(Reply::Rejected(_)) => {}
                        }
                    }
                    if granted {
                        break;
                    }
                }
                Decision::Until(at) if at > waiter.deadline => {
                    if let Some(waiter) = queue.pop_front() {
                        let _ = waiter.reply.send(Reply::Rejected(at - now));
                    }
                }
                Decision::Until(at) => {
                    self.timers.insert(key, at);
                    break;
                }
                Decision::AfterResponse if now >= waiter.deadline => {
                    if let Some(waiter) = queue.pop_front() {
                        let _ = waiter.reply.send(Reply::Rejected(Duration::ZERO));
                    }
                }
                Decision::AfterResponse => {
                    self.timers.insert(key, waiter.deadline);
                    break;
                }
            }
        }
        if queue.is_empty() {
            self.queues.remove(&key);
        }
        granted
    }
}
