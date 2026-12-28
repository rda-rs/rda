//! Sending a request: attempts, retries and the check of the token.

use std::future::poll_fn;
use std::pin::Pin;
use std::task::Poll;
use std::time::Duration;

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE, PROXY_AUTHORIZATION, USER_AGENT};
use rda_base::time::Clock;
use rda_base::trace::TRACEPARENT;
use tracing::Instrument;

use super::date::{self, ServerDate};
use super::{
    Auth, Body, ExtraHeaders, Http, Inner, PROXY_GRACE, Priority, ProxyOutcome, ProxyTarget,
    RawResponse, Verdict, proxy_outcome,
};
use crate::circuit::{CircuitState, waits_in_gateway_only};
use crate::coalesce::{FlightKey, SharedPriority};
use crate::error::{DiscordError, HttpError};
use crate::proxy::{LONGEST_WAIT, MAX_WAIT_HEADER, PRIORITY_HEADER};
use crate::ratelimit::{
    AcquireError, RateLimitHeaders, RateLimitStats, SublimitKey, TooManyKind, asked_wait,
    classify_429, limiter_holds_retry,
};
use crate::route::{Major, Method, Route, RouteKind};
use crate::sync::oneshot;
use crate::transport::{
    DEFAULT_UPLOAD_TIMEOUT, RequestTimeout, Transport, TransportError, TransportErrorKind,
};

impl Http {
    /// [`request`](Self::request) with a query string (`?a=1&b=2`, already
    /// encoded), used by [`Request`](crate::request::Request).
    ///
    /// Joins an identical `GET` already in flight instead of sending another.
    /// Records into `stats` how the rate limit affected the request; a
    /// joined `GET` reports the statistics of the shared request when it
    /// succeeds, and nothing when it fails.
    #[allow(clippy::too_many_arguments)] // internal; each argument is distinct
    pub(crate) async fn execute(
        &self,
        route: &Route,
        query: &str,
        body: Option<Body>,
        headers: ExtraHeaders,
        priority: Priority,
        max_wait: Duration,
        stats: &mut RateLimitStats,
    ) -> Result<RawResponse, HttpError> {
        if let Some(answers) = self.0.local.find(route) {
            let request = crate::local::LocalRequest::read(route, body.as_ref());
            return self.local_response(route, answers.answer(request));
        }
        // Only a body-less GET is safe to share: it has no effect on Discord's
        // side, so one response answers every caller.
        if !self.0.coalesce_gets
            || route.method() != Method::Get
            || body.is_some()
            || !headers.is_empty()
        {
            let priority = SharedPriority::new(priority);
            return self
                .send(route, query, body, headers, &priority, max_wait, stats)
                .await;
        }
        let key = FlightKey {
            kind: route.kind(),
            path: route.path().to_owned(),
            query: query.to_owned(),
        };
        let (waiter, joined) = self.0.flights.join(key, priority, |shared| {
            // The shared request owns everything it needs, so it does not
            // borrow from the caller that started it and can outlive it.
            let http = self.clone();
            let route = Route::new(
                route.method(),
                route.template(),
                route.major(),
                route.kind(),
                route.path().to_owned(),
            );
            let query = query.to_owned();
            Box::pin(async move {
                http.send(
                    &route,
                    &query,
                    None,
                    ExtraHeaders::default(),
                    &shared,
                    max_wait,
                    &mut RateLimitStats::default(),
                )
                .await
            })
        });
        if joined {
            self.0.metrics.coalesced(route);
        }
        match waiter.await {
            Some(outcome) => {
                if let Ok(response) = &outcome {
                    *stats = response.rate_limit;
                }
                outcome
            }
            // The shared request panicked in another caller; send our own.
            None => {
                self.send(
                    route,
                    query,
                    None,
                    ExtraHeaders::default(),
                    &SharedPriority::new(priority),
                    max_wait,
                    stats,
                )
                .await
            }
        }
    }

    /// `response` as if Discord had sent it to a request on `route`.
    fn local_response(
        &self,
        route: &Route,
        response: crate::local::LocalResponse,
    ) -> Result<RawResponse, HttpError> {
        let crate::local::LocalResponse { status, body } = response;
        if status >= 400 {
            return Err(HttpError::Status {
                route: route.to_string(),
                status,
                error: DiscordError::parse(&body),
                body,
            });
        }
        Ok(RawResponse {
            status,
            headers: http::HeaderMap::new(),
            body,
            rate_limit: RateLimitStats::default(),
            metrics: self.metrics().cloned(),
        })
    }

    /// Sends one request, with rate limiting, retries and 401 verification
    /// but without coalescing, inside a `rest.request` span.
    #[allow(clippy::too_many_arguments)] // internal; each argument is distinct
    pub(super) async fn send(
        &self,
        route: &Route,
        query: &str,
        body: Option<Body>,
        headers: ExtraHeaders,
        priority: &SharedPriority,
        max_wait: Duration,
        stats: &mut RateLimitStats,
    ) -> Result<RawResponse, HttpError> {
        // The template, never the path: webhook and interaction paths hold
        // tokens.
        if let Some(dry_run) = self.0.dry_run
            && dry_run.blocks(route)
        {
            tracing::info!(
                method = %route.method(),
                route = route.template(),
                "dry run: the request was not sent"
            );
            self.0.metrics.dry_run_blocked(route);
            return Err(HttpError::DryRun {
                route: route.to_string(),
            });
        }
        let span = tracing::debug_span!(
            "rest.request",
            method = %route.method(),
            route = route.template(),
        );
        self.send_once(route, query, body, headers, priority, max_wait, stats)
            .instrument(span)
            .await
    }

    #[allow(clippy::too_many_arguments)] // internal; each argument is distinct
    async fn send_once(
        &self,
        route: &Route,
        query: &str,
        body: Option<Body>,
        headers: ExtraHeaders,
        shared_priority: &SharedPriority,
        max_wait: Duration,
        stats: &mut RateLimitStats,
    ) -> Result<RawResponse, HttpError> {
        let inner = &*self.0;
        inner.lock().budget.request(inner.clock.mono());
        let aged = route.__at_age(inner.clock.wall());
        let route = aged.as_ref().unwrap_or(route);
        let sublimit = SublimitKey::of(route.key(), body.as_ref().map(|body| &body.bytes[..]));
        let idempotent = headers.idempotent || route.method().is_idempotent();
        let mut attempt = 0;
        let mut refused = 0;
        loop {
            attempt += 1;
            let began = inner.clock.mono();
            // Read on every attempt: a coalesced request is raised when a
            // more urgent caller joins it.
            let priority = shared_priority.get();
            // All waits for the rate limit share the one budget.
            let max_wait = max_wait.saturating_sub(stats.waited);
            let waited_before = stats.waited;
            let left = |stats: &RateLimitStats| {
                max_wait.saturating_sub(stats.waited.saturating_sub(waited_before))
            };
            inner
                .wait_sublimit(route, &sublimit, max_wait, stats)
                .await?;
            // Only asked here, and passed right before the request is sent:
            // a half-open breaker lets one probe through, which must not
            // sit in the rate limiter while it turns every other request
            // away.
            drop(inner.pass_breakers_waiting(route, left(stats)).await?);
            inner
                .pace_background(route, priority, left(stats), stats)
                .await?;
            inner.admit(route, priority).await?;
            // Behind a proxy, the proxy rate limits the request.
            let permit = if inner.proxied(route) {
                None
            } else {
                let asked = inner.clock.mono();
                let permit = inner
                    .limiter
                    .acquire(route, priority, left(stats))
                    .await
                    .map_err(|error| match error {
                        AcquireError::RateLimited { retry_after } => {
                            HttpError::__rate_limited(route.to_string(), retry_after)
                        }
                        _ => HttpError::RateLimiterUnavailable {
                            route: route.to_string(),
                        },
                    })?;
                let waited = inner.clock.mono().saturating_duration_since(asked);
                stats.waited = stats.waited.saturating_add(waited);
                inner.metrics.waited(priority, waited);
                Some(permit)
            };
            // Again: a ban may have begun, or the token turned out to be
            // invalid, while the request waited for its turn.
            if permit.is_some()
                && let Some(error) = inner.refusal(route, priority)
            {
                drop(permit);
                return Err(error);
            }
            // Dropped, the permit gives the request's place to the next.
            if !headers.wanted() {
                drop(permit);
                return Err(HttpError::NotWanted {
                    route: route.to_string(),
                });
            }
            let ticket = match inner.pass_breakers(route) {
                Ok(ticket) => ticket,
                Err(error) => {
                    // The breaker opened, or another request became the
                    // probe, during the waits.
                    drop(permit);
                    refused += 1;
                    if refused < MAX_ATTEMPTS && waits_in_gateway_only(route) {
                        attempt -= 1;
                        continue;
                    }
                    return Err(error);
                }
            };
            let waited = inner.clock.mono().saturating_duration_since(began);
            let wait_left = max_wait.saturating_sub(waited);
            let request =
                inner.build(route, query, body.as_ref(), &headers, priority, wait_left)?;
            stats.attempts += 1;
            let started = inner.clock.mono();
            let sent = match inner.transport_for(route).send(request).await {
                Ok(response) if inner.proxied(route) => match proxy_outcome(route, &response) {
                    None => Ok(response),
                    Some(ProxyOutcome::Fail(error)) => {
                        // The proxy answered: it is up.
                        ticket.settle(false);
                        return Err(error);
                    }
                    Some(ProxyOutcome::Upstream(kind)) => Err(TransportError::new(
                        kind,
                        Some("the REST proxy could not exchange the request with Discord".into()),
                    )),
                },
                other => other,
            };
            let response = match sent {
                Ok(response) => response,
                Err(source) => {
                    drop(permit);
                    tracing::debug!(attempt, error = %source, "the request failed to send");
                    if source.kind() == TransportErrorKind::Timeout {
                        inner.metrics.timeout();
                    }
                    inner.metrics.exchange_failed(&source);
                    // A slow upload that ran out of time says more about the
                    // bot's own connection than about Discord. The breakers
                    // of its group must not open for it.
                    if source.kind() == TransportErrorKind::Timeout
                        && body.as_ref().is_some_and(Body::is_upload)
                    {
                        drop(ticket);
                    } else {
                        ticket.settle(true);
                    }
                    // A request that never left repeats nothing, whatever
                    // its method.
                    if attempt < MAX_ATTEMPTS
                        && (idempotent || !source.maybe_applied())
                        && inner.may_retry(route)
                        && inner.try_retry()
                    {
                        inner.metrics.retry();
                        inner.backoff(attempt).await;
                        continue;
                    }
                    return Err(HttpError::Transport {
                        route: route.to_string(),
                        source,
                    });
                }
            };
            let (parts, bytes) = response.into_parts();
            let lookup = |name: &str| {
                parts
                    .headers
                    .get(name)
                    .and_then(|value| value.to_str().ok())
            };
            let headers = RateLimitHeaders::of(&parts.headers);
            // A proxy may answer with its own clock: only Discord's counts.
            if !inner.proxied(route)
                && let Some(date) = lookup("date").and_then(date::parse)
            {
                inner.lock().server_date = Some(ServerDate {
                    received: inner.clock.mono(),
                    date,
                });
            }
            let status = parts.status.as_u16();
            // Only Discord's own failures count: a 429 or a 4xx is an
            // answer from a working API.
            ticket.settle(status >= 500);
            inner.metrics.response(
                route,
                status,
                inner.clock.mono().saturating_duration_since(started),
            );
            if status == 429 {
                let too_many = classify_429(lookup, &bytes);
                inner.metrics.too_many(too_many.kind);
                stats.too_many_requests += 1;
                let has_bucket = headers
                    .as_ref()
                    .is_some_and(|headers| headers.bucket.is_some());
                if too_many.kind == TooManyKind::Sublimit {
                    stats.sublimits += 1;
                }
                // A shared limit that names no bucket closes none either.
                let sublimited = too_many.kind == TooManyKind::Sublimit
                    || (too_many.kind == TooManyKind::Shared && !has_bucket);
                if sublimited {
                    // Remembered, so later requests of the same shape wait
                    // here instead of drawing more 429s.
                    let now = inner.clock.mono();
                    inner
                        .lock()
                        .sublimits
                        .record(sublimit, now, too_many.retry_after);
                }
                if too_many.is_invalid_request() {
                    inner.record_invalid();
                }
                // Whether the limiter makes the retry wait out this 429.
                let held = permit.is_some()
                    && limiter_holds_retry(route.key(), route.kind(), too_many.kind, has_bucket);
                if let Some(permit) = permit {
                    permit.complete(headers, Some(too_many));
                }
                match too_many.kind {
                    // A shared limit is not the bot's fault and is expected.
                    TooManyKind::Shared => tracing::debug!(
                        retry_after = ?too_many.retry_after,
                        "hit a shared rate limit"
                    ),
                    TooManyKind::Cloudflare => tracing::error!(
                        retry_after = ?too_many.retry_after,
                        "Cloudflare refused the request: too many invalid requests from this IP"
                    ),
                    kind => tracing::warn!(
                        ?kind,
                        retry_after = ?too_many.retry_after,
                        attempt,
                        "hit a rate limit the limiter did not predict"
                    ),
                }
                if too_many.kind == TooManyKind::Cloudflare {
                    // The ban covers the whole IP: stop everything but
                    // interaction responses until it is over.
                    let until = inner.clock.mono() + too_many.retry_after;
                    let mut guard = inner.lock();
                    guard.banned_until = guard.banned_until.max(until);
                    drop(guard);
                    return Err(HttpError::CloudflareBan {
                        route: route.to_string(),
                        retry_after: too_many.retry_after,
                    });
                }
                // discord: discord-api-docs topics/rate-limits.mdx (Exceeding A
                // Rate Limit: rely on `Retry-After` / `retry_after` to know when
                // to retry). A 429 the limiter does not gate (a global 429 on a
                // route outside the global limit) is waited out here, within
                // the request's `max_wait`; a sublimit is waited out by
                // `wait_sublimit` at the top of the loop.
                if attempt < MAX_ATTEMPTS
                    && (held || too_many.retry_after <= left(stats))
                    && inner.try_retry()
                {
                    inner.metrics.retry();
                    if !held && !sublimited {
                        inner.clock.sleep(too_many.retry_after).await;
                        stats.waited = stats.waited.saturating_add(too_many.retry_after);
                    }
                    continue;
                }
                return Err(HttpError::RateLimited {
                    route: route.to_string(),
                    retry_after: asked_wait(lookup, &bytes),
                    kind: Some(too_many.kind),
                    // Most answers are only about the wait. A code of 0 says
                    // nothing either.
                    error: DiscordError::parse(&bytes).filter(|error| error.code != 0),
                });
            }
            if let Some(permit) = permit {
                permit.complete(headers, None);
            }
            if status == 401 || status == 403 {
                inner.record_invalid();
            }
            if status == 403 {
                inner.record_forbidden(route);
            }
            if status == 401 && route.kind() == RouteKind::Standard {
                match inner.verify().await {
                    Verdict::Invalid => {
                        tracing::error!(
                            "the bot token is invalid (reset or revoked); requests stop"
                        );
                        return Err(HttpError::Unauthorized {
                            route: route.to_string(),
                        });
                    }
                    Verdict::Works => {
                        tracing::warn!(
                            "Discord refused the bot token for this route only; the token works, \
                             so the route probably needs other credentials, such as a user's \
                             OAuth2 token"
                        );
                        inner.metrics.auth_mismatch(route);
                    }
                    Verdict::Unknown => {}
                }
            }
            if parts.status.is_success() {
                inner.own_changes.note(route, inner.clock.mono());
                return Ok(RawResponse {
                    status,
                    headers: parts.headers,
                    body: bytes,
                    rate_limit: *stats,
                    metrics: inner.metrics.sink().cloned(),
                });
            }
            if status >= 500 {
                tracing::debug!(status, attempt, "Discord answered with a server error");
            }
            if status >= 500
                && attempt < MAX_ATTEMPTS
                && idempotent
                && inner.may_retry(route)
                && inner.try_retry()
            {
                inner.metrics.retry();
                inner.backoff(attempt).await;
                continue;
            }
            return Err(HttpError::Status {
                route: route.to_string(),
                status,
                error: DiscordError::parse(&bytes),
                body: bytes,
            });
        }
    }
}

impl Inner {
    /// Takes a retry from the client's retry budget; whether one was left.
    fn try_retry(&self) -> bool {
        let now = self.clock.mono();
        let allowed = self.lock().budget.try_retry(now);
        if !allowed {
            tracing::debug!("the retry budget is spent; the failure is returned instead");
        }
        allowed
    }

    /// Whether a failed attempt on `route` may be retried: not while one
    /// of its breakers is open, so an outage is not made worse by retries.
    fn may_retry(&self, route: &Route) -> bool {
        let Some(classes) = self.breakers_of(route) else {
            return true;
        };
        let now = self.clock.mono();
        let guard = self.lock();
        let Some(breakers) = guard.breakers.as_ref() else {
            return true;
        };
        classes
            .into_iter()
            .all(|class| breakers.get(class).state(now) == CircuitState::Closed)
    }

    /// Fails requests that must not be sent: all of them once the token is
    /// invalid, and non-interaction ones under the brake or a Cloudflare
    /// ban. Holds requests while a 401 is verified.
    pub(super) async fn admit(&self, route: &Route, priority: Priority) -> Result<(), HttpError> {
        if let Some(error) = self.refusal(route, priority) {
            return Err(error);
        }
        let waiting = {
            let mut guard = self.lock();
            match &mut guard.auth {
                Auth::Verifying(waiters) if route.kind() == RouteKind::Standard => {
                    let (sender, receiver) = oneshot();
                    waiters.push(sender);
                    Some(receiver)
                }
                _ => None,
            }
        };
        if let Some(mut receiver) = waiting {
            let mut hold = self.clock.sleep(VERIFY_HOLD);
            let verdict = poll_fn(|cx| {
                if let Poll::Ready(verdict) = Pin::new(&mut receiver).poll(cx) {
                    return Poll::Ready(verdict);
                }
                Pin::new(&mut hold)
                    .poll(cx)
                    .map(|()| Some(Verdict::Unknown))
            })
            .await;
            if verdict == Some(Verdict::Invalid) {
                return Err(HttpError::Unauthorized {
                    route: route.to_string(),
                });
            }
        }
        Ok(())
    }

    /// Checks the token after a 401 with `GET /users/@me`, once for all
    /// concurrent callers.
    async fn verify(&self) -> Verdict {
        let receiver = {
            let mut guard = self.lock();
            match &mut guard.auth {
                Auth::Invalid => return Verdict::Invalid,
                Auth::Verifying(waiters) => {
                    let (sender, receiver) = oneshot();
                    waiters.push(sender);
                    Some(receiver)
                }
                Auth::Valid => {
                    guard.auth = Auth::Verifying(Vec::new());
                    None
                }
            }
        };
        if let Some(receiver) = receiver {
            return receiver.await.unwrap_or(Verdict::Unknown);
        }
        let me = Route::new(
            Method::Get,
            "/users/@me",
            Major::None,
            RouteKind::Standard,
            "/users/@me".to_owned(),
        );
        // If this future is dropped mid-check, the guard ends the check as
        // inconclusive, so no one waits for a verdict that never comes.
        let leader = VerifyLeader {
            inner: self,
            finished: false,
        };
        // Only a second 401 proves the token invalid; anything inconclusive
        // (a network error, a 5xx) keeps it.
        let verdict = match self.send_once(&me).await {
            Some(401) => Verdict::Invalid,
            Some(200..=299) => Verdict::Works,
            _ => Verdict::Unknown,
        };
        leader.finish(verdict);
        verdict
    }

    /// Ends a 401 check: sets the token state and tells the waiters.
    fn end_verify(&self, verdict: Verdict) {
        let waiters = {
            let mut guard = self.lock();
            let previous = std::mem::replace(
                &mut guard.auth,
                if verdict == Verdict::Invalid {
                    Auth::Invalid
                } else {
                    Auth::Valid
                },
            );
            match previous {
                Auth::Verifying(waiters) => waiters,
                _ => Vec::new(),
            }
        };
        for waiter in waiters {
            let _ = waiter.send(verdict);
        }
    }

    /// Sends `route` once, without retries or verification, and returns the
    /// status (`None` when no response arrived).
    async fn send_once(&self, route: &Route) -> Option<u16> {
        let permit = self
            .limiter
            .acquire(route, Priority::Interaction, VERIFY_HOLD)
            .await
            .ok()?;
        let request = self
            .build(
                route,
                "",
                None,
                &ExtraHeaders::default(),
                Priority::Interaction,
                VERIFY_HOLD,
            )
            .ok()?;
        let response = match self.transport_for(route).send(request).await {
            Ok(response) => response,
            Err(error) => {
                self.metrics.exchange_failed(&error);
                return None;
            }
        };
        let lookup = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
        };
        permit.complete(RateLimitHeaders::parse(lookup), None);
        let status = response.status().as_u16();
        if status == 401 || status == 403 {
            self.record_invalid();
        }
        Some(status)
    }

    /// Whether `route` goes through the REST proxy: requests sent with
    /// the bot token, when there is one.
    pub(super) fn proxied(&self, route: &Route) -> bool {
        self.proxy.is_some() && route.kind() == RouteKind::Standard
    }

    /// The transport that carries `route`: the proxy's own when the
    /// request goes to a proxy with TLS settings, else the client's.
    fn transport_for(&self, route: &Route) -> &dyn Transport {
        match &self.proxy {
            Some(ProxyTarget {
                transport: Some(transport),
                ..
            }) if self.proxied(route) => &**transport,
            _ => &*self.transport,
        }
    }

    pub(super) fn build(
        &self,
        route: &Route,
        query: &str,
        body: Option<&Body>,
        headers: &ExtraHeaders,
        priority: Priority,
        wait_left: Duration,
    ) -> Result<http::Request<Bytes>, HttpError> {
        let proxy = self.proxy.as_ref().filter(|_| self.proxied(route));
        let base = proxy.map_or(self.base_url.as_str(), |proxy| proxy.url.as_str());
        let url = [base, route.path(), query].concat();
        let mut request = http::Request::builder()
            .method(route.method().as_str())
            .uri(url)
            .header(USER_AGENT, self.user_agent.clone());
        if let Some(proxy) = proxy {
            if let Some(authorization) = &proxy.authorization {
                request = request.header(PROXY_AUTHORIZATION, authorization.clone());
            }
            request = request.header(PRIORITY_HEADER, priority.as_str());
            let wait = u64::try_from(wait_left.min(LONGEST_WAIT).as_millis()).unwrap_or(u64::MAX);
            request = request.header(MAX_WAIT_HEADER, wait);
            // The proxy's work for the request joins the caller's trace.
            if let Some(trace) = rda_base::trace::current() {
                request = request.header(TRACEPARENT, trace.traceparent());
            }
        }
        // Credentials sent with the request (a bearer token, client
        // credentials) replace the bot token; otherwise only bot routes
        // carry the bot's authorization.
        if let Some(authorization) = &headers.authorization {
            request = request.header(AUTHORIZATION, authorization.clone());
        } else if route.kind() == RouteKind::Standard
            && let Some(authorization) = &self.authorization
        {
            request = request.header(AUTHORIZATION, authorization.clone());
        }
        if let Some(reason) = &headers.reason {
            request = request.header(AUDIT_LOG_REASON, reason.clone());
        }
        for (name, value) in &headers.other {
            request = request.header(name, value.clone());
        }
        let mut timeout = self.timeout(body, headers);
        if proxy.is_some() {
            timeout = timeout.plus_wait(wait_left.min(LONGEST_WAIT).saturating_add(PROXY_GRACE));
        }
        if timeout != RequestTimeout::default() {
            request = request.extension(timeout);
        }
        let bytes = match body {
            Some(body) => {
                request = request.header(CONTENT_TYPE, body.content_type);
                body.bytes.clone()
            }
            None => Bytes::new(),
        };
        // The builder's error would describe the URL; replace it.
        request.body(bytes).map_err(|_| HttpError::Transport {
            route: route.to_string(),
            source: TransportError::new(
                TransportErrorKind::Other,
                Some("the request URL is invalid; check the base URL".into()),
            ),
        })
    }

    /// How long an attempt may take: what the request, then the client,
    /// then the transport says.
    pub(super) fn timeout(&self, body: Option<&Body>, headers: &ExtraHeaders) -> RequestTimeout {
        self.time_for(body.is_some_and(Body::is_upload), headers.timeout)
    }

    /// How long an attempt may take that has a time of its own when it was
    /// `given` one; `upload` for one that moves a lot of data.
    pub(super) fn time_for(&self, upload: bool, given: Option<Duration>) -> RequestTimeout {
        let set = given.or(if upload {
            self.timeouts.upload
        } else {
            self.timeouts.request
        });
        match set {
            Some(timeout) => RequestTimeout::exactly(timeout),
            None if upload => RequestTimeout::at_least(
                DEFAULT_UPLOAD_TIMEOUT.max(self.timeouts.request.unwrap_or_default()),
            ),
            None => RequestTimeout::default(),
        }
    }

    /// Waits a random time up to `BASE_BACKOFF * 2^(attempt - 1)` (full jitter).
    async fn backoff(&self, attempt: u32) {
        let ceiling = BASE_BACKOFF.saturating_mul(1 << (attempt - 1).min(10));
        let millis = u64::try_from(ceiling.as_millis()).unwrap_or(u64::MAX);
        self.clock
            .sleep(Duration::from_millis(fastrand::u64(..=millis)))
            .await;
    }
}

/// The leader of a 401 check. Dropped before [`finish`](Self::finish) (its
/// request was cancelled), it ends the check as inconclusive: the token is
/// kept and the waiters are released.
struct VerifyLeader<'a> {
    inner: &'a Inner,
    finished: bool,
}

impl VerifyLeader<'_> {
    fn finish(mut self, verdict: Verdict) {
        self.finished = true;
        self.inner.end_verify(verdict);
    }
}

impl Drop for VerifyLeader<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.inner.end_verify(Verdict::Unknown);
        }
    }
}

/// How many times a request is sent at most, the first attempt included.
const MAX_ATTEMPTS: u32 = 3;

/// The first retry backoff; it doubles with each further retry.
const BASE_BACKOFF: Duration = Duration::from_millis(500);

/// How long requests are held while a 401 is being verified.
const VERIFY_HOLD: Duration = Duration::from_secs(2);

/// The header that records why an action was taken in the audit log.
// discord: developers/resources/audit-log.mdx, "Audit Logs".
const AUDIT_LOG_REASON: &str = "x-audit-log-reason";
