//! The bulk pacer: adapts how many requests of a bulk job run at once on
//! each route, from the rate limit feedback of Discord's responses.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::MaybeSend;
use rda_base::time::{Clock, Mono};
use rda_http::client::{Priority, Response};
use rda_http::error::HttpError;
use rda_http::ratelimit::RateLimitStats;
use rda_http::request::{FromResponse, Request};
use rda_http::route::{Route, RouteKey};
use tokio::sync::Notify;

use crate::error::Result;

/// A request that waited longer than this for the rate limiter was slowed
/// by its bucket.
const WAIT_THRESHOLD: Duration = Duration::from_secs(1);
/// Successes without waiting that raise a route's concurrency by one.
const STREAK: u32 = 20;
/// The most requests the pacer lets run at once on one route.
pub const MAX_CONCURRENCY: u32 = 16;

/// Paces the REST requests of a bulk job: the job sends them through
/// [`send`](Self::send) (or runs a batch with [`each`](Self::each)), and the
/// pacer decides how many may run at once on each route, adapting to what
/// Discord's rate limits allow. Get it with
/// [`JobCtx::pacer`](super::JobCtx::pacer); clones share the same state.
///
/// Every route (method, path template and major parameter, the unit
/// Discord gives a rate limit bucket) starts at one request at a time. It
/// adapts by additive increase, multiplicative decrease:
///
/// - after 20 requests in a row that did not wait for the rate limit, one
///   more may run at once, up to the `X-RateLimit-Remaining` count of the
///   last response (more would only queue) and at most
///   [`MAX_CONCURRENCY`];
/// - a request that waited over a second for the rate limiter, was
///   answered `429 Too Many Requests` (even once, even when the client
///   then retried it successfully, sublimits included), or failed with
///   [`HttpError::RateLimited`] halves it, down to one.
///
/// The pacer reads what the REST client reports about each request
/// ([`RateLimitStats`](rda_http::ratelimit::RateLimitStats)), not how long
/// the request took: a slow answer from Discord or the network never
/// halves a window, and a short 429 always does.
///
/// Requests go out with [`Priority::Bulk`], so replies to users and other
/// work always go first, and they wait for the rate limit at most for the
/// rest of the job's [timeout](super::JobOptions::timeout): a request that
/// would finish after the job's deadline fails at once with
/// [`HttpError::RateLimited`] instead, and the job's next attempt continues
/// from its last checkpoint.
#[derive(Clone)]
pub struct Pacer {
    shared: Arc<Shared>,
}

struct Shared {
    clock: Arc<dyn Clock>,
    /// When the job's run times out.
    deadline: Mono,
    windows: Mutex<HashMap<RouteKey, Window>>,
    /// Woken whenever a request finishes or a window changes.
    changed: Notify,
}

/// One route's concurrency window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Window {
    /// How many requests may run at once.
    limit: u32,
    /// How many run now.
    in_flight: u32,
    /// Successes without waiting since the last change.
    streak: u32,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            limit: 1,
            in_flight: 0,
            streak: 0,
        }
    }
}

/// What one finished request says about its route's rate limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Feedback {
    /// Answered without waiting; `remaining` from `X-RateLimit-Remaining`.
    Fast { remaining: Option<u32> },
    /// Waited for the rate limit, or was refused for it.
    Limited,
    /// Failed for another reason, which says nothing about the limit.
    Neutral,
}

impl Window {
    fn record(&mut self, feedback: Feedback) {
        match feedback {
            Feedback::Fast { remaining } => {
                self.streak += 1;
                if self.streak >= STREAK {
                    self.streak = 0;
                    let cap = remaining.map_or(MAX_CONCURRENCY, |remaining| {
                        remaining.clamp(1, MAX_CONCURRENCY)
                    });
                    if self.limit < cap {
                        self.limit += 1;
                    }
                }
            }
            Feedback::Limited => {
                self.limit = (self.limit / 2).max(1);
                self.streak = 0;
            }
            Feedback::Neutral => {}
        }
    }
}

impl std::fmt::Debug for Pacer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pacer")
            .field("routes", &self.windows().len())
            .field("max_wait", &self.max_wait())
            .finish_non_exhaustive()
    }
}

impl Pacer {
    /// A pacer for a run that times out at `deadline` on `clock`.
    pub(crate) fn new(clock: Arc<dyn Clock>, deadline: Mono) -> Self {
        Self {
            shared: Arc::new(Shared {
                clock,
                deadline,
                windows: Mutex::default(),
                changed: Notify::new(),
            }),
        }
    }

    fn windows(&self) -> std::sync::MutexGuard<'_, HashMap<RouteKey, Window>> {
        self.shared
            .windows
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// How many requests may run at once on `route` now: 1 for a route the
    /// pacer has not seen.
    pub fn concurrency(&self, route: &Route) -> u32 {
        self.windows()
            .get(&route.key())
            .map_or(1, |window| window.limit)
    }

    /// How long a request may still wait for the rate limit: the time left
    /// until the job's run times out.
    pub fn max_wait(&self) -> Duration {
        self.shared
            .deadline
            .saturating_duration_since(self.shared.clock.mono())
    }

    /// Sends `request` when its route has room, with [`Priority::Bulk`] and
    /// at most [`max_wait`](Self::max_wait) of waiting for the rate limit,
    /// and adapts the route's concurrency to how it went.
    ///
    /// # Errors
    ///
    /// The request's [`HttpError`]; [`HttpError::RateLimited`] when the
    /// rate limit would hold it past the job's deadline.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::jobs::{Job, JobCtx};
    /// use rda::prelude::*;
    ///
    /// #[rda::job(timeout = hours(1))]
    /// async fn unban_all(ctx: JobCtx, Job((guild, users)): Job<(GuildId, Vec<UserId>)>) -> Result {
    ///     let http = ctx.http()?;
    ///     for user in users {
    ///         ctx.pacer().send(http.api().unban_user_from_guild(guild, user)).await?;
    ///     }
    ///     Ok(())
    /// }
    /// # let _ = unban_all;
    /// ```
    pub async fn send<'a, T>(&self, request: Request<'a, T>) -> Result<T, HttpError>
    where
        T: FromResponse + MaybeSend + 'a,
    {
        let key = request.route().key();
        let slot = self.acquire(key).await;
        let (result, stats) = request
            .priority(Priority::Bulk)
            .max_wait(self.max_wait())
            .with_headers()
            .send_with_stats()
            .await;
        slot.finish(feedback(&result, stats));
        result.map(Response::into_body)
    }

    /// Runs `work` for every item, keeping up to [`MAX_CONCURRENCY`] items
    /// going at once, and returns how many completed. Send each item's
    /// requests through [`send`](Self::send): the pacer then holds every
    /// item back until its route has room, so the job runs exactly as fast
    /// as the rate limits allow.
    ///
    /// Each item runs as its own task, so `work` must return a `'static`
    /// future: clone what it needs (the [`Http`](rda_http::client::Http)
    /// client and the pacer are cheap to clone). Items start in order but
    /// may finish in any order.
    ///
    /// # Errors
    ///
    /// The first error of an item; the items still running are cancelled
    /// then and no further item starts. Items that completed before stay
    /// done, so make the work safe to repeat and save a checkpoint (or use
    /// [`JobCtx::bulk`](super::JobCtx::bulk)) to continue after a failure.
    ///
    /// # Panics
    ///
    /// When an item's task panics, the panic is resumed here.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::jobs::{Job, JobCtx};
    /// use rda::prelude::*;
    ///
    /// #[rda::job(timeout = hours(1))]
    /// async fn grant(ctx: JobCtx, Job((guild, role, members)): Job<(GuildId, RoleId, Vec<UserId>)>) -> Result {
    ///     let (http, pacer) = (ctx.http()?.clone(), ctx.pacer().clone());
    ///     let done = ctx
    ///         .pacer()
    ///         .each(members, move |member| {
    ///             let (http, pacer) = (http.clone(), pacer.clone());
    ///             async move {
    ///                 pacer.send(http.api().add_guild_member_role(guild, member, role)).await?;
    ///                 Ok(())
    ///             }
    ///         })
    ///         .await?;
    ///     tracing::info!(done, "roles granted");
    ///     Ok(())
    /// }
    /// # let _ = grant;
    /// ```
    pub async fn each<I, F, Fut>(&self, items: I, mut work: F) -> Result<u64>
    where
        I: IntoIterator,
        F: FnMut(I::Item) -> Fut,
        Fut: Future<Output = Result<()>> + Send + 'static,
    {
        let mut items = items.into_iter();
        let mut running = tokio::task::JoinSet::new();
        let mut done = 0;
        loop {
            while running.len() < MAX_CONCURRENCY as usize {
                let Some(item) = items.next() else { break };
                running.spawn(work(item));
            }
            let Some(finished) = running.join_next().await else {
                return Ok(done);
            };
            match finished {
                Ok(Ok(())) => done += 1,
                Ok(Err(error)) => return Err(error),
                Err(error) => match error.try_into_panic() {
                    Ok(panic) => std::panic::resume_unwind(panic),
                    // Only this set aborts its tasks, and it has not.
                    Err(error) => return Err(crate::Error::internal(error.to_string())),
                },
            }
        }
    }

    /// Waits until `key`'s window has room and takes a place in it.
    async fn acquire(&self, key: RouteKey) -> Slot<'_> {
        loop {
            let changed = self.shared.changed.notified();
            let mut changed = std::pin::pin!(changed);
            // Registered before the check, so a release between the check
            // and the wait is not missed.
            changed.as_mut().enable();
            {
                let mut windows = self.windows();
                let window = windows.entry(key).or_default();
                if window.in_flight < window.limit {
                    window.in_flight += 1;
                    return Slot {
                        pacer: self,
                        key,
                        feedback: Feedback::Neutral,
                    };
                }
            }
            changed.await;
        }
    }
}

/// A place in a route's window, given back when dropped (also when the
/// request's future is cancelled).
struct Slot<'a> {
    pacer: &'a Pacer,
    key: RouteKey,
    feedback: Feedback,
}

impl Slot<'_> {
    fn finish(mut self, feedback: Feedback) {
        self.feedback = feedback;
    }
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        if let Some(window) = self.pacer.windows().get_mut(&self.key) {
            window.in_flight = window.in_flight.saturating_sub(1);
            window.record(self.feedback);
        }
        self.pacer.shared.changed.notify_waiters();
    }
}

/// What a finished request says about its route's rate limit.
fn feedback<T>(result: &Result<Response<T>, HttpError>, stats: RateLimitStats) -> Feedback {
    match result {
        Err(HttpError::RateLimited { .. }) => Feedback::Limited,
        _ if stats.was_limited(WAIT_THRESHOLD) => Feedback::Limited,
        Ok(response) => Feedback::Fast {
            remaining: remaining(response),
        },
        Err(_) => Feedback::Neutral,
    }
}

/// The `X-RateLimit-Remaining` count of `response`.
fn remaining<T>(response: &Response<T>) -> Option<u32> {
    // discord: developers/topics/rate-limits.mdx, "Header Format"
    response
        .headers()
        .get("x-ratelimit-remaining")?
        .to_str()
        .ok()?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_grow_by_one_after_a_streak_and_halve_when_limited() {
        let mut window = Window::default();
        let fast = Feedback::Fast {
            remaining: Some(50),
        };
        for _ in 0..STREAK - 1 {
            window.record(fast);
        }
        assert_eq!(window.limit, 1);
        window.record(fast);
        assert_eq!(window.limit, 2);
        for _ in 0..STREAK * 6 {
            window.record(fast);
        }
        assert_eq!(window.limit, 8);
        window.record(Feedback::Neutral);
        assert_eq!(window.limit, 8, "other errors say nothing");
        window.record(Feedback::Limited);
        assert_eq!(window.limit, 4);
        assert_eq!(window.streak, 0, "a halving restarts the streak");
        for _ in 0..4 {
            window.record(Feedback::Limited);
        }
        assert_eq!(window.limit, 1, "never below one");
    }

    #[test]
    fn the_remaining_count_and_the_maximum_cap_growth() {
        let mut window = Window {
            limit: 3,
            ..Window::default()
        };
        for _ in 0..STREAK * 4 {
            window.record(Feedback::Fast { remaining: Some(3) });
        }
        assert_eq!(window.limit, 3, "more than remaining would only queue");
        for _ in 0..STREAK * 4 {
            window.record(Feedback::Fast { remaining: Some(0) });
        }
        assert_eq!(window.limit, 3, "an exhausted bucket never grows it");
        let mut window = Window {
            limit: MAX_CONCURRENCY,
            ..Window::default()
        };
        for _ in 0..STREAK * 2 {
            window.record(Feedback::Fast { remaining: None });
        }
        assert_eq!(window.limit, MAX_CONCURRENCY);
    }

    #[test]
    fn feedback_comes_from_the_clients_rate_limit_statistics() {
        let ok = || Ok(Response::new(204, http::HeaderMap::new(), ()));
        let quiet = RateLimitStats::default();
        assert_eq!(feedback(&ok(), quiet), Feedback::Fast { remaining: None });

        let mut answered_429 = RateLimitStats::default();
        answered_429.too_many_requests = 1;
        answered_429.sublimits = 1;
        assert_eq!(feedback(&ok(), answered_429), Feedback::Limited);

        let mut waited = RateLimitStats::default();
        waited.waited = WAIT_THRESHOLD + Duration::from_millis(1);
        assert_eq!(feedback(&ok(), waited), Feedback::Limited);
        waited.waited = WAIT_THRESHOLD;
        assert_eq!(
            feedback(&ok(), waited),
            Feedback::Fast { remaining: None },
            "a wait up to the threshold is normal pacing"
        );

        let refused: Result<Response<()>, _> = Err(HttpError::RateLimited {
            route: "PUT /x".to_owned(),
            retry_after: Duration::from_secs(5),
        });
        assert_eq!(feedback(&refused, quiet), Feedback::Limited);
        let failed: Result<Response<()>, _> = Err(HttpError::InvalidRequestBrake { count: 1 });
        assert_eq!(feedback(&failed, quiet), Feedback::Neutral);
        assert_eq!(
            feedback(&failed, answered_429),
            Feedback::Limited,
            "a 429 before another failure still counts"
        );
    }

    mod with_discord {
        use rda_base::time::{Wall, hours, secs};
        use rda_http::client::Http;
        use rda_http::route::Method;
        use rda_model::id::{GuildId, RoleId, UserId};
        use rda_rt::test::TestClock;
        use rda_rt::tokio::{TaskTracker, TokioRuntime};
        use rda_test::mock::{MockDiscord, MockResponse};

        use super::*;

        const ROLE_ROUTE: &str = "/guilds/{guild_id}/members/{user_id}/roles/{role_id}";

        fn ok(remaining: u32) -> MockResponse {
            MockResponse::no_content()
                .header("x-ratelimit-bucket", "b")
                .header("x-ratelimit-limit", "100")
                .header("x-ratelimit-remaining", remaining.to_string())
                .header("x-ratelimit-reset-after", "60")
        }

        fn setup() -> (MockDiscord, Http, TestClock) {
            let discord = MockDiscord::new();
            let clock = TestClock::new(Wall::from_unix_millis(0));
            let runtime = TokioRuntime::new(TaskTracker::new());
            let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
                .transport(discord.transport())
                .build(&runtime, Arc::new(clock.clone()))
                .unwrap();
            (discord, http, clock)
        }

        fn ids(user: u64) -> (GuildId, UserId, RoleId) {
            (
                GuildId::new(1).unwrap(),
                UserId::new(user).unwrap(),
                RoleId::new(3).unwrap(),
            )
        }

        #[tokio::test(start_paused = true)]
        async fn fast_answers_raise_concurrency_and_waits_halve_it() {
            let (discord, http, clock) = setup();
            let pacer = Pacer::new(
                Arc::new(clock.clone()),
                clock.mono().saturating_add(hours(1)),
            );
            let (guild, user, role) = ids(2);
            let probe = http.api().add_guild_member_role(guild, user, role);
            let route = probe.route();
            assert_eq!(pacer.concurrency(route), 1);

            discord.respond_always(Method::Put, ROLE_ROUTE, ok(90));
            for _ in 0..STREAK * 2 {
                pacer
                    .send(http.api().add_guild_member_role(guild, user, role))
                    .await
                    .unwrap();
            }
            assert_eq!(pacer.concurrency(route), 3);

            // A bucket 429 makes the client wait and try again: the request
            // succeeds, but it waited.
            discord.respond(
                Method::Put,
                ROLE_ROUTE,
                MockResponse::rate_limited(secs(2), false)
                    .header("x-ratelimit-bucket", "b")
                    .header("x-ratelimit-limit", "100")
                    .header("x-ratelimit-remaining", "0")
                    .header("x-ratelimit-reset-after", "2"),
            );
            pacer
                .send(http.api().add_guild_member_role(guild, user, role))
                .await
                .unwrap();
            assert_eq!(pacer.concurrency(route), 1);
            assert_eq!(discord.calls_to(Method::Put, ROLE_ROUTE).len(), 42);
        }

        /// A transport that answers after `delay` on the clock, like a slow
        /// network.
        struct Slow {
            inner: Arc<dyn rda_http::transport::Transport>,
            clock: TestClock,
            delay: Duration,
        }

        impl rda_http::transport::Transport for Slow {
            fn send(
                &self,
                request: http::Request<bytes::Bytes>,
            ) -> rda_base::rt::BoxFuture<
                'static,
                Result<http::Response<bytes::Bytes>, rda_http::transport::TransportError>,
            > {
                let answer = self.inner.send(request);
                let delay = self.clock.sleep(self.delay);
                Box::pin(async move {
                    delay.await;
                    answer.await
                })
            }
        }

        async fn grow(pacer: &Pacer, http: &Http, discord: &MockDiscord, to: u32) {
            let (guild, user, role) = ids(2);
            discord.respond_always(Method::Put, ROLE_ROUTE, ok(90));
            for _ in 0..STREAK * (to - 1) {
                pacer
                    .send(http.api().add_guild_member_role(guild, user, role))
                    .await
                    .unwrap();
            }
            let probe = http.api().add_guild_member_role(guild, user, role);
            assert_eq!(pacer.concurrency(probe.route()), to);
        }

        #[tokio::test(start_paused = true)]
        async fn a_short_sublimit_429_halves_the_window() {
            let (discord, http, clock) = setup();
            let pacer = Pacer::new(
                Arc::new(clock.clone()),
                clock.mono().saturating_add(hours(1)),
            );
            grow(&pacer, &http, &discord, 4).await;
            // A sublimit: no rate limit headers, and a wait far below the
            // one-second threshold. The client absorbs it and the request
            // succeeds quickly, but the route is limited.
            discord.respond(
                Method::Put,
                ROLE_ROUTE,
                MockResponse::json(
                    429,
                    r#"{"message": "You are being rate limited.", "retry_after": 0.05, "global": false}"#,
                )
                .header("via", "1.1 google"),
            );
            let (guild, user, role) = ids(2);
            let started = clock.mono();
            pacer
                .send(http.api().add_guild_member_role(guild, user, role))
                .await
                .unwrap();
            assert!(clock.mono().saturating_duration_since(started) < WAIT_THRESHOLD);
            let probe = http.api().add_guild_member_role(guild, user, role);
            assert_eq!(pacer.concurrency(probe.route()), 2);
        }

        #[tokio::test(start_paused = true)]
        async fn a_slow_answer_without_a_wait_does_not_halve_the_window() {
            let discord = MockDiscord::new();
            let clock = TestClock::new(Wall::from_unix_millis(0));
            let runtime = TokioRuntime::new(TaskTracker::new());
            let slow = Arc::new(Slow {
                inner: discord.transport(),
                clock: clock.clone(),
                delay: secs(3),
            });
            let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
                .transport(slow)
                .build(&runtime, Arc::new(clock.clone()))
                .unwrap();
            let pacer = Pacer::new(
                Arc::new(clock.clone()),
                clock.mono().saturating_add(hours(10)),
            );
            let start = clock.mono();
            grow(&pacer, &http, &discord, 3).await;
            assert!(
                clock.mono().saturating_duration_since(start) > secs(60),
                "every answer took three seconds"
            );
        }

        #[tokio::test(start_paused = true)]
        async fn requests_never_wait_past_the_deadline() {
            let (discord, http, clock) = setup();
            let pacer = Pacer::new(
                Arc::new(clock.clone()),
                clock.mono().saturating_add(secs(10)),
            );
            clock.advance(secs(4)).await;
            assert_eq!(pacer.max_wait(), secs(6));
            let (guild, user, role) = ids(2);
            // The bucket is empty for a minute: longer than the job has.
            discord.respond(Method::Put, ROLE_ROUTE, ok(0));
            pacer
                .send(http.api().add_guild_member_role(guild, user, role))
                .await
                .unwrap();
            let refused = pacer
                .send(http.api().add_guild_member_role(guild, user, role))
                .await
                .unwrap_err();
            assert!(
                matches!(refused, HttpError::RateLimited { .. }),
                "{refused}"
            );
            assert_eq!(discord.calls().len(), 1, "the second was never sent");
        }

        #[tokio::test(start_paused = true)]
        async fn each_runs_every_item_within_the_route_windows() {
            let (discord, http, clock) = setup();
            let pacer = Pacer::new(
                Arc::new(clock.clone()),
                clock.mono().saturating_add(hours(1)),
            );
            discord.respond_always(Method::Put, ROLE_ROUTE, ok(90));
            let (inner, client) = (pacer.clone(), http.clone());
            let done = pacer
                .each(10..70, move |user| {
                    let (pacer, http) = (inner.clone(), client.clone());
                    async move {
                        let (guild, user, role) = ids(user);
                        pacer
                            .send(http.api().add_guild_member_role(guild, user, role))
                            .await?;
                        Ok(())
                    }
                })
                .await
                .unwrap();
            assert_eq!(done, 60);
            assert_eq!(discord.calls().len(), 60);
            // The guild is the major parameter: every member's request
            // shares one route window, which grew while the batch ran.
            let (guild, user, role) = ids(10);
            let probe = http.api().add_guild_member_role(guild, user, role);
            assert!(pacer.concurrency(probe.route()) >= 3);

            // The first failure stops the batch.
            discord.respond(
                Method::Put,
                ROLE_ROUTE,
                MockResponse::error(403, 50013, "Missing Permissions"),
            );
            let (inner, client) = (pacer.clone(), http.clone());
            let failed = pacer
                .each(10..70, move |user| {
                    let (pacer, http) = (inner.clone(), client.clone());
                    async move {
                        let (guild, user, role) = ids(user);
                        pacer
                            .send(http.api().add_guild_member_role(guild, user, role))
                            .await?;
                        Ok(())
                    }
                })
                .await;
            assert!(failed.is_err());
        }
    }
}
