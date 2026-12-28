//! [`RateLimiter`]: one task that hands out permits to send requests.

use std::fmt;
use std::future::poll_fn;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use rda_base::rt::{Runtime, TaskHandle};
use rda_base::time::{Clock, Mono};

use super::headers::{RateLimitHeaders, TooMany};
use super::state::{Decision, Limiter, is_exempt};
use super::waiting::{Waiter, Waiting};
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
    #[non_exhaustive]
    RateLimited {
        /// When the request could have gone.
        retry_after: Duration,
    },
    /// The rate limiter task is gone (it was shut down), or it crashed
    /// while the request waited; it starts again then, for later requests.
    Unavailable,
}

impl AcquireError {
    /// The request would have waited `retry_after`, longer than it may.
    pub const fn rate_limited(retry_after: Duration) -> Self {
        Self::RateLimited { retry_after }
    }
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

pub(super) enum Reply {
    Granted(Grant),
    Rejected(Duration),
}

/// A grant on its way to the caller. If it is dropped undelivered (the
/// caller's future went away between the grant and its next poll), its
/// slots go back to the limiter: the request was never sent.
pub(super) struct Grant {
    key: RouteKey,
    kind: RouteKind,
    mailbox: Option<Mailbox<Message>>,
}

impl Grant {
    /// Takes the grant over: the caller will send the request, and report
    /// its response to the mailbox.
    fn accept(mut self) -> Option<Mailbox<Message>> {
        self.mailbox.take()
    }
}

impl Drop for Grant {
    fn drop(&mut self) {
        if let Some(mailbox) = self.mailbox.take() {
            // A closed mailbox means the limiter is gone; nothing to give back.
            let _ = mailbox.push_later(Message::Refund {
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
        /// When the response was reported. The limiter may read the message
        /// much later, and the window's end counts from the response.
        at: Mono,
    },
    /// A grant was never delivered: give its slots back.
    Refund { key: RouteKey, kind: RouteKind },
    /// Makes the limiter panic.
    #[cfg(test)]
    Break,
}

/// Hands out permits to send REST requests within Discord's rate limits.
///
/// All requests of a client ask one task for a permit, which keeps the
/// bucket state in one place: it learns buckets from response headers, lets
/// only one request through on a route whose bucket is unknown, applies the
/// global limit and releases waiters in order. The work for a request does
/// not grow with the number of requests that wait on other routes.
///
/// Should the task panic, which is a bug, the requests that wait fail with
/// [`AcquireError::Unavailable`] and the limiter goes on with an empty
/// state: it learns the buckets again from the next responses.
///
/// Cloning gives another handle to the same limiter. The task ends when the
/// last handle and the last permit are dropped; waiting requests then fail
/// with [`AcquireError::Unavailable`].
#[derive(Clone)]
pub struct RateLimiter {
    mailbox: Mailbox<Message>,
    clock: Arc<dyn Clock>,
}

impl RateLimiter {
    /// Starts the limiter task on `runtime`, timing with `clock`, allowing
    /// `global_per_second` ordinary requests per second (at least 1).
    pub fn spawn(
        runtime: &dyn Runtime,
        clock: Arc<dyn Clock>,
        global_per_second: u32,
    ) -> (Self, TaskHandle) {
        let mailbox = Mailbox::new();
        let task = Actor {
            mailbox: mailbox.clone(),
            clock: Arc::clone(&clock),
            global_per_second,
            limiter: Limiter::new(global_per_second),
            waiting: Waiting::default(),
            next_seq: 0,
            shares: Shares::default(),
        };
        let handle = runtime.spawn(Box::pin(task.keep_running()));
        (Self { mailbox, clock }, handle)
    }

    /// Waits for a permit to send a request on `route`.
    ///
    /// Requests on one route are granted in the order they asked. When
    /// requests on several routes wait for the global limit, `priority`
    /// decides who goes first (see [`Priority`]). Dropping the returned future
    /// before it resolves gives its place up.
    ///
    /// The first response to an interaction is under no limit of the bot,
    /// so its permit is there at once, without asking the limiter task.
    ///
    /// # Errors
    ///
    /// [`AcquireError::RateLimited`] when the permit would come later than
    /// `max_wait` from now (a `max_wait` of zero never waits), also when that
    /// is because of earlier requests on the route. Its `retry_after` is zero
    /// when nobody knows how long those take;
    /// [`AcquireError::Unavailable`] when the limiter task is gone.
    pub async fn acquire(
        &self,
        route: &Route,
        priority: Priority,
        max_wait: Duration,
    ) -> Result<Permit, AcquireError> {
        if is_exempt(route.key(), route.kind()) {
            return Ok(Permit {
                route: route.key(),
                report: None,
            });
        }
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
            Some(Reply::Granted(grant)) => Ok(Permit {
                route: route.key(),
                report: Some(Report {
                    kind: route.kind(),
                    mailbox: grant.accept().unwrap_or_else(|| self.mailbox.clone()),
                    clock: Arc::clone(&self.clock),
                }),
            }),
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
    route: RouteKey,
    /// How to tell the limiter about the response; `None` once it was told,
    /// and for a route it keeps nothing about.
    report: Option<Report>,
}

struct Report {
    kind: RouteKind,
    mailbox: Mailbox<Message>,
    clock: Arc<dyn Clock>,
}

impl Permit {
    /// Reports the response: its rate limit headers and, for a 429, its
    /// classification.
    pub fn complete(mut self, headers: Option<RateLimitHeaders>, too_many: Option<TooMany>) {
        self.tell(headers, too_many);
    }

    fn tell(&mut self, headers: Option<RateLimitHeaders>, too_many: Option<TooMany>) {
        if let Some(report) = self.report.take() {
            // While nobody waits for a permit, the response matters only to
            // the next request that asks for one, so the limiter reads both
            // together. A closed mailbox means the limiter is gone; nothing
            // to tell.
            let _ = report.mailbox.push_later(Message::Complete {
                key: self.route,
                kind: report.kind,
                headers,
                too_many,
                at: report.clock.mono(),
            });
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.tell(None, None);
    }
}

impl fmt::Debug for Permit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Permit")
            .field("route", &self.route.template)
            .finish()
    }
}

/// Smooth weighted round robin over the priorities that have waiters: each
/// pick adds every candidate's weight to its credit, takes the one with the
/// most credit and charges it the candidates' total, so picks follow the
/// weights closely even over short runs.
#[derive(Clone, Copy, Default)]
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

/// Counts a look at a waiting route in tests, which compare the work of
/// queues of different sizes.
fn look() {
    #[cfg(test)]
    tests::LOOKS.set(tests::LOOKS.get() + 1);
}

struct Actor {
    mailbox: Mailbox<Message>,
    clock: Arc<dyn Clock>,
    global_per_second: u32,
    limiter: Limiter,
    waiting: Waiting,
    next_seq: u64,
    shares: Shares,
}

/// Tells everyone who waits, and everyone who asks later, that no permit
/// comes any more: also when the task was aborted or crashed.
impl Drop for Actor {
    fn drop(&mut self) {
        drop(self.mailbox.close());
    }
}

impl Actor {
    /// Runs the limiter, starting over after a panic: every request of the
    /// client asks this task, so it must not stay down.
    async fn keep_running(mut self) {
        while !self.runs_to_its_end().await {
            // What the panic left behind may be half changed. The requests
            // that waited are told so by dropping their replies.
            self.limiter = Limiter::new(self.global_per_second);
            self.waiting = Waiting::default();
            self.shares = Shares::default();
        }
    }

    /// Whether [`run`](Self::run) returned, rather than panicked.
    async fn runs_to_its_end(&mut self) -> bool {
        let mut running = pin!(self.run());
        poll_fn(
            |cx| match catch_unwind(AssertUnwindSafe(|| running.as_mut().poll(cx))) {
                Ok(polled) => polled.map(|()| true),
                // The panic hook has reported it.
                Err(_) => Poll::Ready(false),
            },
        )
        .await
    }

    async fn run(&mut self) {
        let mut sleep = self.clock.sleep_until(Mono::from_nanos(u64::MAX));
        loop {
            let message = poll_fn(|cx| {
                // Responses change nothing for the limiter by themselves
                // while nobody waits.
                let eager = !self.waiting.is_empty();
                if let Poll::Ready(message) = self.mailbox.poll_recv(cx, eager) {
                    return Poll::Ready(Some(message));
                }
                if self.mailbox.is_finished() {
                    return Poll::Ready(None);
                }
                Pin::new(&mut sleep).poll(cx).map(|()| None)
            })
            .await;
            if message.is_none() && self.mailbox.is_finished() {
                // No handle or permit is left: stop, failing whoever still waits.
                return;
            }
            let now = self.clock.mono();
            let mut fired = false;
            match message {
                Some(Message::Acquire {
                    key,
                    kind,
                    priority,
                    max_wait,
                    reply,
                }) => {
                    // The usual case: nobody else waits, so there is no order
                    // to keep and nothing to wake up for.
                    if self.waiting.has_nobody_before(key, now)
                        && self.limiter.check(key, kind, now) == Decision::Go
                    {
                        self.grant(key, kind, reply);
                        continue;
                    }
                    self.next_seq += 1;
                    let waiter = Waiter {
                        kind,
                        priority,
                        seq: self.next_seq,
                        deadline: now + max_wait,
                        reply,
                    };
                    self.waiting.push(key, waiter);
                    self.place(key, now);
                }
                Some(Message::Complete {
                    key,
                    kind,
                    headers,
                    too_many,
                    at,
                }) => {
                    self.limiter
                        .update(key, kind, headers.as_ref(), too_many, at);
                    self.bucket_changed(key, now);
                }
                Some(Message::Refund { key, kind }) => {
                    self.limiter.refund(key, kind);
                    self.bucket_changed(key, now);
                }
                #[cfg(test)]
                Some(Message::Break) => panic!("the limiter broke"),
                None => fired = true,
            }
            if !self.waiting.is_empty() {
                while let Some(key) = self.waiting.due(now) {
                    self.place(key, now);
                }
                self.pump(now);
                // Last, so that nobody is refused who could go just now.
                while let Some(waiter) = self.waiting.pop_overdue(now) {
                    let _ = waiter.reply.send(Reply::Rejected(Duration::ZERO));
                }
            }
            // Usually nobody waits and the timer stays where it is; setting
            // it costs more than all of the above.
            let wake = self.next_wake(now);
            if fired || sleep.deadline() != wake {
                sleep.reset(wake);
            }
        }
    }

    /// Looks again at the routes that waited for the bucket of `key` or for
    /// a response on it. Whether the global gate changed too is asked before
    /// every grant.
    fn bucket_changed(&mut self, key: RouteKey, now: Mono) {
        for route in self.waiting.set_aside_with(key.major) {
            self.place(route, now);
        }
    }

    /// When something can change without a message: a route set aside is
    /// due, the global gate opens for the routes that wait for it, or
    /// somebody in the middle of a line has waited long enough.
    fn next_wake(&self, now: Mono) -> Mono {
        let gate = if self.waiting.waits_for_gate() {
            self.limiter.gate(now)
        } else {
            None
        };
        self.waiting
            .next_due()
            .into_iter()
            .chain(gate)
            .chain(self.waiting.next_deadline())
            .min()
            .unwrap_or(Mono::from_nanos(u64::MAX))
    }

    /// Serves the ready routes one grant at a time, so that when the global
    /// limit runs out mid-way, the grants went by priority: interactions
    /// first, then the others by weight, oldest first within a priority.
    /// Ends when no ready route may go now.
    fn pump(&mut self, now: Mono) {
        loop {
            let gate = self.limiter.gate(now);
            if let Some(opens) = gate {
                while let Some(key) = self.waiting.too_late(opens) {
                    self.place(key, now);
                }
            }
            let open = gate.is_none();
            let priorities = self.waiting.priorities(open);
            let before = self.shares;
            let wanted = if priorities.first() == Some(&Priority::Interaction) {
                Some(Priority::Interaction)
            } else {
                self.shares.pick(&priorities)
            };
            let Some(key) = wanted.and_then(|priority| self.waiting.oldest(priority, open)) else {
                return;
            };
            if !self.serve(key, now) {
                // Only a grant uses up a part of its priority's share.
                self.shares = before;
            }
        }
    }

    /// Finds the place of `key` for its first waiter: ready, unless the
    /// global gate opens too late for it, which rejects it at once.
    fn place(&mut self, key: RouteKey, now: Mono) {
        look();
        self.waiting.take_out(key);
        while let Some(first) = self.waiting.first(key) {
            if first.is_gated()
                && let Some(opens) = self.limiter.gate(now)
                && opens > first.deadline
            {
                self.reject(key, opens - now);
                continue;
            }
            self.waiting.put_ready(key);
            return;
        }
    }

    /// Asks the limiter about the first waiter of the ready route `key`:
    /// grants it, rejects it, or sets the route aside until the limiter
    /// may answer differently. Returns whether it was granted.
    fn serve(&mut self, key: RouteKey, now: Mono) -> bool {
        look();
        let expected = self.waiting.take_out(key);
        let Some(first) = self.waiting.first(key) else {
            return false;
        };
        let (kind, deadline) = (first.kind, first.deadline);
        if Some(first.seq) != expected {
            // The one whose turn it was is gone; the next one may have a
            // lower priority.
            self.place(key, now);
            return false;
        }
        let mut granted = false;
        match self.limiter.check(key, kind, now) {
            Decision::Go => {
                if let Some(waiter) = self.waiting.pop(key) {
                    granted = self.grant(key, kind, waiter.reply);
                }
            }
            Decision::Until(at) if at > deadline => self.reject(key, at - now),
            Decision::AfterResponse if now >= deadline => self.reject(key, Duration::ZERO),
            Decision::Until(at) => {
                self.waiting.put_later(key, at);
                return false;
            }
            Decision::AfterResponse => {
                self.waiting.put_later(key, deadline);
                return false;
            }
        }
        self.place(key, now);
        granted
    }

    /// Hands over a permit whose slots are taken, or gives the slots back
    /// when the caller is gone. Returns whether it was there.
    fn grant(&mut self, key: RouteKey, kind: RouteKind, reply: Sender<Reply>) -> bool {
        let grant = Grant {
            key,
            kind,
            mailbox: Some(self.mailbox.clone()),
        };
        match reply.send(Reply::Granted(grant)) {
            Ok(()) => true,
            Err(Reply::Granted(grant)) => {
                drop(grant.accept());
                self.limiter.refund(key, kind);
                false
            }
            Err(Reply::Rejected(_)) => false,
        }
    }

    /// Tells the first waiter of `key` that its permit would come after
    /// `retry_after`, too late for it.
    fn reject(&mut self, key: RouteKey, retry_after: Duration) {
        if let Some(waiter) = self.waiting.pop(key) {
            let _ = waiter.reply.send(Reply::Rejected(retry_after));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use rda_base::time::{Wall, secs};
    use rda_rt::test::TestClock;
    use rda_rt::tokio::{TaskTracker, TokioRuntime};
    use tokio::task::JoinSet;

    use super::*;
    use crate::route::{Major, Method};

    thread_local! {
        /// How often the limiter of this test looked at a waiting route.
        pub(super) static LOOKS: Cell<usize> = const { Cell::new(0) };
    }

    fn headers() -> RateLimitHeaders {
        RateLimitHeaders::parse(|name| match name {
            "x-ratelimit-bucket" => Some("abc"),
            "x-ratelimit-limit" => Some("5"),
            "x-ratelimit-remaining" => Some("4"),
            "x-ratelimit-reset-after" => Some("1"),
            _ => None,
        })
        .unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn a_limiter_that_panicked_starts_over() {
        let clock = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
        let runtime = TokioRuntime::new(TaskTracker::new());
        let (limiter, _task) = RateLimiter::spawn(&runtime, clock, 50);
        let route = Route::new(
            Method::Get,
            "/channels/{channel_id}",
            Major::Channel(1),
            RouteKind::Standard,
            "/channels/1".to_owned(),
        );
        let ask = || {
            let (limiter, route) = (limiter.clone(), route.clone());
            tokio::spawn(async move { limiter.acquire(&route, Priority::Realtime, secs(60)).await })
        };
        // The bucket is unknown, so the second request waits for the first.
        let first = ask().await.unwrap().unwrap();
        let waiting = ask();
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        assert!(limiter.mailbox.push(Message::Break).is_ok());
        assert_eq!(
            waiting.await.unwrap().unwrap_err(),
            AcquireError::Unavailable
        );
        let later = ask().await.unwrap().expect("the limiter runs again");
        // The response to a request from before says nothing wrong.
        first.complete(Some(headers()), None);
        later.complete(Some(headers()), None);
        assert!(ask().await.unwrap().is_ok());
    }

    /// How often the limiter looks at a route for each request, while
    /// `requests` requests wait for the global limit on routes of their
    /// own.
    async fn looks_per_request(requests: usize) -> usize {
        let clock = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
        let runtime = TokioRuntime::new(TaskTracker::new());
        let (limiter, _task) = RateLimiter::spawn(&runtime, clock, 50);
        LOOKS.set(0);
        let mut waiting = JoinSet::new();
        for channel in 0..requests {
            let limiter = limiter.clone();
            waiting.spawn(async move {
                let route = Route::new(
                    Method::Post,
                    "/channels/{channel_id}/messages",
                    Major::Channel(channel as u64 + 1),
                    RouteKind::Standard,
                    format!("/channels/{channel}/messages"),
                );
                limiter
                    .acquire(&route, Priority::Background, secs(3600))
                    .await
                    .unwrap()
                    .complete(Some(headers()), None);
            });
        }
        waiting.join_all().await;
        LOOKS.get() / requests
    }

    #[tokio::test(start_paused = true)]
    async fn the_work_for_a_request_does_not_grow_with_the_requests_that_wait() {
        let few = looks_per_request(200).await;
        let many = looks_per_request(1600).await;
        assert!(few >= 1);
        assert!(many <= few * 2, "{many} looks a request, {few} with 200");
    }
}
