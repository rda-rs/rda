//! Forwarding one request: authentication, route recognition, the rate
//! limits and the exchange with Discord.
//!
//! [`Proxy::handle`] works on plain `http` types, so it is tested without
//! a socket; the server only reads bodies and writes responses.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, PROXY_AUTHORIZATION, RETRY_AFTER};
use http::request::Parts;
use http::{HeaderMap, Request, Response, StatusCode};
use rda_base::rt::{Runtime, TaskHandle};
use rda_base::time::{Clock, Mono};
use rda_base::trace::{TRACEPARENT, TraceContext};
use rda_http::client::Priority;
use rda_http::proxy::{
    INVALID_REQUESTS_HEADER, LONGEST_WAIT, MAX_WAIT_HEADER, PRIORITY_HEADER, PROXY_HEADER,
    ProxyRefusal, ProxySecret, RETRIED_HEADER,
};
use rda_http::ratelimit::{
    AcquireError, BrakeLevel, InvalidRequests, Permit, RateLimitHeaders, RateLimiter,
    SharedCounters, TooManyKind, classify_429,
};
use rda_http::route::{Method, Route, RouteKind};
use rda_http::transport::{RequestTimeout, Transport, TransportErrorKind};
use rda_model::secret::Token;
use tracing::Instrument as _;

use crate::cluster::{Cluster, Held, Passed, SharedBot, Unavailable};
use crate::metrics::Metrics;

/// The path prefix clients send: the API version the proxy speaks.
// discord: discord-api-docs developers/reference.mdx (API Versioning, Base URL)
pub(crate) const API_PREFIX: &str = "/api/v10";

/// Request headers forwarded to Discord besides `Authorization`; all others
/// (hop-by-hop headers, cookies, `Proxy-Authorization`, `X-Rda-*`) stay
/// here. `X-Audit-Log-Reason` records why a moderation action was taken.
// discord: discord-api-docs developers/resources/audit-log.mdx (Audit Logs)
const FORWARDED: [&str; 3] = ["content-type", "user-agent", "x-audit-log-reason"];

/// Response headers never copied from Discord's answer (hop-by-hop, or set
/// by the server itself).
const DROPPED: [&str; 6] = [
    "connection",
    "keep-alive",
    "transfer-encoding",
    "upgrade",
    "content-length",
    "proxy-authenticate",
];

/// One bot token the proxy forwards for, with its own rate limiter (the
/// global limit and the buckets are per bot).
struct Bot {
    token: Token,
    /// A short hash of the token, the only form logs show.
    tag: String,
    /// `Authorization: Bot <token>`, marked sensitive.
    authorization: HeaderValue,
    limiter: RateLimiter,
    /// The bot's limits shared with the other proxies of a cluster.
    shared: Option<SharedBot>,
}

impl Bot {
    fn new(token: Token, limiter: RateLimiter, shared: Option<SharedBot>) -> Self {
        let tag = token_tag(&token);
        let mut authorization = HeaderValue::from_str(&format!("Bot {}", token.expose_secret()))
            .unwrap_or_else(|_| HeaderValue::from_static(""));
        authorization.set_sensitive(true);
        Self {
            token,
            tag,
            authorization,
            limiter,
            shared,
        }
    }
}

/// The limits of the bot with `token` that the proxies of a cluster share
/// in `store`.
fn share(store: &rda_redis::RedisStore, token: &Token, global_limit: u32) -> SharedBot {
    let name = crate::cluster::bot_name(token);
    SharedBot::new(rda_redis::RedisRateLimits::new(
        store.clone(),
        &name,
        global_limit,
    ))
}

/// How often the shared invalid request count is read: one small script
/// call, so the count of the other processes is at most this old.
pub(crate) const SHARED_REFRESH: std::time::Duration = std::time::Duration::from_secs(5);

/// The window Discord counts invalid requests in.
// discord: developers/topics/rate-limits.mdx, "Invalid Request Limit":
// 10,000 per 10 minutes.
const INVALID_WINDOW: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// The proxy's shared state.
pub(crate) struct Proxy {
    /// Replaced as a whole when the tokens file changes; a request holds
    /// its bot until it is done, so one of a removed bot still finishes.
    bots: RwLock<Vec<Arc<Bot>>>,
    secret: Option<ProxySecret>,
    upstream: String,
    transport: Arc<dyn Transport>,
    clock: Arc<dyn Clock>,
    /// Invalid requests from this IP address (per IP, not per bot).
    invalid: Mutex<InvalidRequests>,
    /// Until when Cloudflare blocks this IP address after a ban: requests
    /// other than interaction responses are refused here meanwhile, as
    /// sending them would only prolong the block.
    banned_until: Mutex<Option<Mono>>,
    /// The count across processes, when a shared counter is configured.
    shared: Option<Arc<dyn SharedCounters>>,
    /// The last total the shared counter told, and when. A store that is
    /// away for long must not keep the brake on (or off) for ever.
    shared_total: Mutex<Option<(u32, Mono)>>,
    /// Requests per second per bot, also across a cluster.
    global_limit: u32,
    /// Set when the buckets and global limits are shared with other
    /// proxies.
    cluster: Option<(Cluster, rda_redis::RedisStore)>,
    /// Cleared on shutdown: new requests are refused as `unavailable`.
    accepting: AtomicBool,
    pub(crate) metrics: Metrics,
}

/// The first eight hex digits of a keyed hash of `token`, for logs.
pub(crate) fn token_tag(token: &Token) -> String {
    let hash =
        rda_rt::crypto::hmac_sha256(b"rda-proxy-token-tag", token.expose_secret().as_bytes());
    hash[..4].iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Proxy {
    /// A proxy forwarding for `tokens` to `upstream`, with one rate limiter
    /// per token on `runtime`. Returns the limiter tasks' handles.
    #[allow(clippy::too_many_arguments, reason = "one call site, all settings")]
    pub(crate) fn new(
        tokens: Vec<Token>,
        secret: Option<ProxySecret>,
        upstream: String,
        global_limit: u32,
        invalid_request_limit: u32,
        transport: Arc<dyn Transport>,
        runtime: &dyn Runtime,
        clock: Arc<dyn Clock>,
    ) -> (Self, Vec<TaskHandle>) {
        let mut tasks = Vec::new();
        let bots = tokens
            .into_iter()
            .map(|token| {
                let (limiter, task) = RateLimiter::spawn(runtime, Arc::clone(&clock), global_limit);
                tasks.push(task);
                Arc::new(Bot::new(token, limiter, None))
            })
            .collect();
        let proxy = Self {
            bots: RwLock::new(bots),
            secret,
            upstream,
            transport,
            clock,
            invalid: Mutex::new(InvalidRequests::new(invalid_request_limit)),
            banned_until: Mutex::new(None),
            shared: None,
            shared_total: Mutex::new(None),
            global_limit,
            cluster: None,
            accepting: AtomicBool::new(true),
            metrics: Metrics::default(),
        };
        (proxy, tasks)
    }

    /// Counts into `metrics` instead of counters of its own; call it
    /// before the proxy serves.
    pub(crate) fn with_metrics(mut self, metrics: Metrics) -> Self {
        self.metrics = metrics;
        self
    }

    /// Adds invalid requests to `shared` too, and brakes on the larger of
    /// the local and the shared count.
    pub(crate) fn with_shared_counters(mut self, shared: Arc<dyn SharedCounters>) -> Self {
        self.shared = Some(shared);
        self
    }

    /// Shares every bot's buckets and global limit with the other proxies
    /// that use `store`, the same store prefix and the same tokens; while
    /// the store cannot be reached, `unavailable` says what to do.
    pub(crate) fn with_cluster(
        mut self,
        store: &rda_redis::RedisStore,
        unavailable: Unavailable,
    ) -> Self {
        {
            let mut bots = self.bots.write().unwrap_or_else(PoisonError::into_inner);
            for bot in bots.iter_mut() {
                let shared = share(store, &bot.token, self.global_limit);
                *bot = Arc::new(Bot::new(
                    bot.token.clone(),
                    bot.limiter.clone(),
                    Some(shared),
                ));
            }
        }
        self.cluster = Some((Cluster::new(unavailable), store.clone()));
        self
    }

    /// Forwards for exactly `tokens` from now on. A bot that stays keeps
    /// its rate limiter with everything it learned, a new one gets its own
    /// on `runtime`, and requests a removed bot already has under way
    /// still finish. Returns the log tags of the added and of the removed
    /// bots; both are empty when nothing changed.
    pub(crate) fn set_tokens(
        &self,
        tokens: &[Token],
        runtime: &dyn Runtime,
    ) -> (Vec<String>, Vec<String>) {
        let mut bots = self.bots.write().unwrap_or_else(PoisonError::into_inner);
        let mut added = Vec::new();
        let next: Vec<Arc<Bot>> = tokens
            .iter()
            .map(|token| {
                if let Some(bot) = bots.iter().find(|bot| bot.token == *token) {
                    return Arc::clone(bot);
                }
                // The task ends by itself with the last handle and permit.
                let (limiter, _task) =
                    RateLimiter::spawn(runtime, Arc::clone(&self.clock), self.global_limit);
                let shared = self
                    .cluster
                    .as_ref()
                    .map(|(_, store)| share(store, token, self.global_limit));
                let bot = Bot::new(token.clone(), limiter, shared);
                added.push(bot.tag.clone());
                Arc::new(bot)
            })
            .collect();
        let removed = bots
            .iter()
            .filter(|bot| !tokens.contains(&bot.token))
            .map(|bot| bot.tag.clone())
            .collect();
        *bots = next;
        (added, removed)
    }

    /// The configured bot with `token`. Every token is compared (in
    /// constant time), so the answer's timing does not tell which one
    /// nearly matched.
    fn bot(&self, token: &Token) -> Option<Arc<Bot>> {
        let bots = self.bots.read().unwrap_or_else(PoisonError::into_inner);
        bots.iter()
            .fold(None, |found, bot| {
                if bot.token == *token {
                    Some(bot)
                } else {
                    found
                }
            })
            .cloned()
    }

    /// Reads the shared count every [`SHARED_REFRESH`] until `stop`
    /// resolves, so invalid requests of the other processes slow this one
    /// down even while it makes none itself. Returns at once without a
    /// shared counter.
    pub(crate) async fn refresh_shared(&self, stop: impl std::future::Future<Output = ()>) {
        let Some(shared) = &self.shared else { return };
        let refresh = async {
            loop {
                match shared.add_invalid(0).await {
                    Ok(total) => self.keep_shared_total(total),
                    Err(error) => tracing::warn!(%error),
                }
                self.clock.sleep(SHARED_REFRESH).await;
            }
        };
        tokio::select! {
            () = stop => {}
            _ = refresh => {}
        }
    }

    /// Refuses new requests from now on (shutdown).
    pub(crate) fn stop_accepting(&self) {
        self.accepting.store(false, Ordering::Relaxed);
    }

    /// Whether the proxy takes requests.
    pub(crate) fn is_accepting(&self) -> bool {
        self.accepting.load(Ordering::Relaxed)
    }

    /// Answers one request.
    pub(crate) async fn handle(self: &Arc<Self>, request: Request<Bytes>) -> Response<Bytes> {
        match self.forward(request).await {
            Ok(response) => response,
            Err(refusal) => {
                self.metrics.refusal(refusal.kind);
                refusal.into_response()
            }
        }
    }

    /// The refusal of a request that its head already rules out, so its body
    /// need not be read.
    pub(crate) fn refuse(&self, head: &Parts) -> Option<Response<Bytes>> {
        let refusal = self.admit(head).err()?;
        self.metrics.refusal(refusal.kind);
        Some(refusal.into_response())
    }

    /// Checks the head of a request: the secret, the route and the bot token.
    /// Returns the bot and the route.
    fn admit(&self, head: &Parts) -> Result<(Arc<Bot>, Route), Refusal> {
        if !self.is_accepting() {
            return Err(Refusal::new(ProxyRefusal::Unavailable));
        }
        let header = |name: &str| text(&head.headers, name);
        if let Some(secret) = &self.secret {
            let given = header(PROXY_AUTHORIZATION.as_str())
                .and_then(|value| value.strip_prefix("Bearer "))
                .and_then(|value| ProxySecret::new(value).ok());
            if given.as_ref() != Some(secret) {
                return Err(Refusal::new(ProxyRefusal::Auth));
            }
        }
        let route = recognize(head).ok_or(Refusal::new(ProxyRefusal::Route))?;
        let route = route.__at_age(self.clock.wall()).unwrap_or(route);
        // Only configured bot tokens are forwarded.
        let token = header(AUTHORIZATION.as_str())
            .and_then(|value| value.strip_prefix("Bot "))
            .and_then(|value| Token::new(value).ok())
            .ok_or(Refusal::new(ProxyRefusal::Auth))?;
        let bot = self.bot(&token).ok_or(Refusal::new(ProxyRefusal::Auth))?;
        Ok((bot, route))
    }

    async fn forward(
        self: &Arc<Self>,
        request: Request<Bytes>,
    ) -> Result<Response<Bytes>, Refusal> {
        let (head, body) = request.into_parts();
        let (bot, route) = self.admit(&head)?;
        let request = Request::from_parts(head, body);
        let header = |name: &str| text(request.headers(), name);
        let interaction = route.kind() == RouteKind::Interaction;
        // Only interaction routes may jump the queue.
        let priority = match header(PRIORITY_HEADER).and_then(Priority::parse) {
            Some(Priority::Interaction) | None if !interaction => Priority::Realtime,
            Some(priority) => priority,
            None => Priority::Interaction,
        };
        // Old clients do not say how long the request may wait.
        let max_wait = header(MAX_WAIT_HEADER)
            .and_then(|value| value.trim().parse().ok())
            .map_or(
                priority.default_max_wait_on(&route),
                std::time::Duration::from_millis,
            )
            .min(LONGEST_WAIT);
        // The client's trace: the request's span continues it, so the
        // proxy's log lines carry the trace ID of the handler that made
        // the request and an exported span sits below the client's. Never
        // forwarded to Discord (see `FORWARDED`).
        let trace = header(TRACEPARENT).and_then(TraceContext::from_traceparent);
        let span = tracing::info_span!(
            "proxy.request",
            bot = %bot.tag,
            method = %route.method(),
            route = route.template(),
            trace_id = tracing::field::Empty,
        );
        crate::telemetry::begin(&span, trace);
        self.exchange(bot, route, interaction, priority, max_wait, request)
            .instrument(span)
            .await
    }

    /// Sends a request that passed the checks of [`forward`](Self::forward)
    /// to Discord within the rate limits, and prepares Discord's answer for
    /// the client.
    async fn exchange(
        self: &Arc<Self>,
        bot: Arc<Bot>,
        route: Route,
        interaction: bool,
        priority: Priority,
        max_wait: std::time::Duration,
        request: Request<Bytes>,
    ) -> Result<Response<Bytes>, Refusal> {
        self.brake(interaction, priority)?;
        let deadline = self.clock.mono() + max_wait;
        let permit = bot
            .limiter
            .acquire(&route, priority, max_wait)
            .await
            .map_err(|error| match error {
                AcquireError::RateLimited { retry_after, .. } => {
                    Refusal::new(ProxyRefusal::RateLimited).retry_after(retry_after)
                }
                _ => Refusal::new(ProxyRefusal::Unavailable),
            })?;
        // The local limiter keeps this proxy's order and priorities; the
        // shared limits keep the cluster within Discord's.
        let passed = match (&self.cluster, &bot.shared) {
            (Some((cluster, _)), Some(shared)) => cluster
                .acquire(shared, &route, deadline, &*self.clock, &self.metrics)
                .await
                .map_err(|held| match held {
                    Held::TooLong(wait) => {
                        Refusal::new(ProxyRefusal::RateLimited).retry_after(wait)
                    }
                    Held::Unavailable => Refusal::new(ProxyRefusal::Unavailable),
                })?,
            _ => Passed::Local,
        };
        // Again: a ban may have begun, or the limit come close, while the
        // request waited for its turn.
        if let Err(refusal) = self.brake(interaction, priority) {
            drop(permit);
            self.report_shared(&bot, &route, passed, None, None).await;
            return Err(refusal);
        }
        let upstream = match self.upstream_request(&route, &bot, request) {
            Ok(upstream) => upstream,
            Err(refusal) => {
                drop(permit);
                self.report_shared(&bot, &route, passed, None, None).await;
                return Err(refusal);
            }
        };
        // On a task of its own: when the client goes away, its connection
        // drops this future, but what Discord answers still has to reach the
        // rate limits and the invalid request count.
        let sending = Arc::clone(self).send(bot, route, permit, passed, upstream);
        tokio::spawn(sending.in_current_span())
            .await
            .unwrap_or_else(|error| {
                tracing::error!(%error, "forwarding a request panicked");
                Err(Refusal::new(ProxyRefusal::Upstream).status(StatusCode::GATEWAY_TIMEOUT))
            })
    }

    /// Sends `upstream`, whose turn it is, and reports Discord's answer to
    /// the limits.
    async fn send(
        self: Arc<Self>,
        bot: Arc<Bot>,
        route: Route,
        permit: Permit,
        passed: Passed,
        upstream: Request<Bytes>,
    ) -> Result<Response<Bytes>, Refusal> {
        let bot = &*bot;
        let response = match self.transport.send(upstream).await {
            Ok(response) => response,
            Err(error) => {
                drop(permit);
                self.report_shared(bot, &route, passed, None, None).await;
                self.metrics.upstream_error();
                tracing::warn!(%error, "the request could not be exchanged with Discord");
                let status = if error.kind() == TransportErrorKind::Connect {
                    StatusCode::BAD_GATEWAY
                } else {
                    StatusCode::GATEWAY_TIMEOUT
                };
                return Err(Refusal::new(ProxyRefusal::Upstream).status(status));
            }
        };
        let (mut parts, body) = response.into_parts();
        let status = parts.status.as_u16();
        let lookup = |name: &str| parts.headers.get(name).and_then(|v| v.to_str().ok());
        let limits = RateLimitHeaders::parse(lookup);
        if status == 429 {
            let too_many = classify_429(lookup, &body);
            self.metrics.too_many(too_many.kind);
            if too_many.is_invalid_request() {
                self.record_invalid().await;
            }
            match too_many.kind {
                TooManyKind::Cloudflare => {
                    tracing::error!(
                        retry_after = ?too_many.retry_after,
                        "Cloudflare refused the request: too many invalid requests from this IP"
                    );
                    let until = self.clock.mono().saturating_add(too_many.retry_after);
                    let mut banned = self
                        .banned_until
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    *banned = Some(banned.map_or(until, |at| at.max(until)));
                }
                TooManyKind::Shared => tracing::debug!("hit a shared rate limit"),
                kind => tracing::warn!(?kind, "hit a rate limit the limiter did not predict"),
            }
            self.report_shared(bot, &route, passed, limits.as_ref(), Some(too_many))
                .await;
            permit.complete(limits, Some(too_many));
        } else {
            self.report_shared(bot, &route, passed, limits.as_ref(), None)
                .await;
            permit.complete(limits, None);
            if status == 401 || status == 403 {
                self.record_invalid().await;
            }
        }
        self.metrics
            .request(route.method().as_str(), route.template(), status);
        tracing::debug!(status, "forwarded");
        for name in DROPPED {
            parts.headers.remove(name);
        }
        parts
            .headers
            .insert(RETRIED_HEADER, HeaderValue::from_static("0"));
        Ok(Response::from_parts(parts, body))
    }

    /// Reports a response to the shared limits, if the request went through
    /// them. Awaited before the answer goes out, so the next request of any
    /// proxy sees what this one learned.
    async fn report_shared(
        &self,
        bot: &Bot,
        route: &Route,
        passed: Passed,
        headers: Option<&RateLimitHeaders>,
        too_many: Option<rda_http::ratelimit::TooMany>,
    ) {
        if passed != Passed::Shared {
            return;
        }
        if let (Some((cluster, _)), Some(shared)) = (&self.cluster, &bot.shared) {
            cluster
                .complete(
                    shared,
                    route,
                    headers,
                    too_many,
                    &*self.clock,
                    &self.metrics,
                )
                .await;
        }
    }

    /// Refuses non-interaction requests near the invalid request limit:
    /// bulk work from 80 %, everything but interactions from 95 %.
    fn brake(&self, interaction: bool, priority: Priority) -> Result<(), Refusal> {
        if !interaction {
            let now = self.clock.mono();
            let banned = *self
                .banned_until
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(until) = banned.filter(|until| now < *until) {
                return Err(Refusal::new(ProxyRefusal::RateLimited)
                    .retry_after(until.saturating_duration_since(now)));
            }
        }
        let (count, limit) = {
            let mut invalid = self.invalid.lock().unwrap_or_else(PoisonError::into_inner);
            (invalid.count(self.clock.mono()), invalid.limit())
        };
        let count = count.max(self.shared_total());
        self.metrics.invalid_window(count);
        let refused = match BrakeLevel::for_count(count, limit) {
            BrakeLevel::Brake => !interaction,
            BrakeLevel::Warning => priority == Priority::Bulk,
            _ => false,
        };
        if refused {
            return Err(Refusal::new(ProxyRefusal::Brake).invalid_requests(count));
        }
        Ok(())
    }

    fn keep_shared_total(&self, total: u32) {
        let now = self.clock.mono();
        *self
            .shared_total
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((total, now));
    }

    /// The shared count, or 0 once it is older than the window it counts.
    fn shared_total(&self) -> u32 {
        let now = self.clock.mono();
        self.shared_total
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .filter(|(_, at)| now.saturating_duration_since(*at) < INVALID_WINDOW)
            .map_or(0, |(total, _)| total)
    }

    /// Counts an invalid request locally and, if configured, in the shared
    /// counter, whose total is used from then on. The store is awaited
    /// inline: it is one round trip on an error path only.
    async fn record_invalid(&self) {
        self.invalid
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .record(self.clock.mono());
        if let Some(shared) = &self.shared {
            match shared.add_invalid(1).await {
                Ok(total) => self.keep_shared_total(total),
                Err(error) => tracing::warn!(%error),
            }
        }
    }

    /// The request to send to Discord: same method, path and query, the
    /// bot's authorization (except on webhook-token and OAuth2 token
    /// routes) and the forwarded headers only.
    fn upstream_request(
        &self,
        route: &Route,
        bot: &Bot,
        request: Request<Bytes>,
    ) -> Result<Request<Bytes>, Refusal> {
        let (parts, body) = request.into_parts();
        let query = parts
            .uri
            .query()
            .map_or_else(String::new, |query| format!("?{query}"));
        let mut builder = Request::builder()
            .method(route.method().as_str())
            .uri(format!("{}{}{query}", self.upstream, route.path()));
        for name in FORWARDED {
            if let Some(value) = parts.headers.get(name) {
                builder = builder.header(name, value.clone());
            }
        }
        // A webhook token in the path authorizes the request by itself, and
        // the OAuth2 token endpoints take client credentials: the bot token
        // goes with neither.
        // discord: developers/resources/webhook.mdx (token routes need no
        // authentication); developers/topics/oauth2.mdx, "OAuth2 URLs"
        if !matches!(route.kind(), RouteKind::Webhook | RouteKind::OAuth) {
            builder = builder.header(AUTHORIZATION, bot.authorization.clone());
        }
        let content_type = parts
            .headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        builder
            .extension(RequestTimeout::for_body(content_type, body.len()))
            .body(body)
            .map_err(|_| Refusal::new(ProxyRefusal::Route))
    }
}

/// The header `name` as text.
fn text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

/// Maps a request to its Discord route: the method must be one Discord
/// uses, the path must start with [`API_PREFIX`] and match a known route
/// template, and it must not hide separators in percent-encoding.
fn recognize(head: &Parts) -> Option<Route> {
    let method = match head.method {
        http::Method::GET => Method::Get,
        http::Method::POST => Method::Post,
        http::Method::PUT => Method::Put,
        http::Method::PATCH => Method::Patch,
        http::Method::DELETE => Method::Delete,
        _ => return None,
    };
    let path = head.uri.path().strip_prefix(API_PREFIX)?;
    if hides_separator(path) {
        return None;
    }
    Route::recognize(method, path)
}

/// Whether `path` holds a backslash or a percent-encoded `/`, `\` or `.`
/// (`%2F`, `%5C`, `%2E`, in either case): what a path traversal hides
/// from the route matcher. Scans the bytes in place, without a lowercased
/// copy per request.
fn hides_separator(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.iter().enumerate().any(|(index, &byte)| match byte {
        b'\\' => true,
        b'%' => matches!(
            (
                bytes.get(index + 1),
                bytes.get(index + 2).map(u8::to_ascii_lowercase)
            ),
            (Some(b'2'), Some(b'f' | b'e')) | (Some(b'5'), Some(b'c'))
        ),
        _ => false,
    })
}

/// An answer the proxy makes itself, marked with [`PROXY_HEADER`].
#[derive(Debug)]
struct Refusal {
    kind: ProxyRefusal,
    status: StatusCode,
    retry_after: Option<std::time::Duration>,
    invalid_requests: Option<u32>,
}

impl Refusal {
    fn new(kind: ProxyRefusal) -> Self {
        let status = match kind {
            ProxyRefusal::Auth => StatusCode::PROXY_AUTHENTICATION_REQUIRED,
            ProxyRefusal::Route => StatusCode::NOT_FOUND,
            ProxyRefusal::Upstream => StatusCode::BAD_GATEWAY,
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        Self {
            kind,
            status,
            retry_after: None,
            invalid_requests: None,
        }
    }

    fn status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    fn retry_after(mut self, wait: std::time::Duration) -> Self {
        self.retry_after = Some(wait);
        self
    }

    fn invalid_requests(mut self, count: u32) -> Self {
        self.invalid_requests = Some(count);
        self
    }

    fn into_response(self) -> Response<Bytes> {
        let message = match self.kind {
            ProxyRefusal::Auth => "proxy authentication failed or the bot token is not forwarded",
            ProxyRefusal::Route => "not a Discord API route this proxy knows",
            ProxyRefusal::RateLimited => "rate limited for longer than the request may wait",
            ProxyRefusal::Brake => "too many invalid requests from this IP; only interactions pass",
            ProxyRefusal::Upstream => "Discord could not be reached",
            _ => "the proxy is not taking requests",
        };
        let body = format!("{{\"message\":\"{message}\",\"proxy\":\"{}\"}}", self.kind);
        let mut builder = Response::builder()
            .status(self.status)
            .header(PROXY_HEADER, self.kind.as_str())
            .header(CONTENT_TYPE, "application/json");
        if let Some(wait) = self.retry_after {
            // Whole seconds, rounded up, as `Retry-After` requires.
            let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
            builder = builder.header(RETRY_AFTER, seconds.max(1));
        }
        if let Some(count) = self.invalid_requests {
            builder = builder.header(INVALID_REQUESTS_HEADER, count);
        }
        if self.kind == ProxyRefusal::Auth {
            builder = builder.header("proxy-authenticate", "Bearer");
        }
        builder
            .body(Bytes::from(body))
            .unwrap_or_else(|_| Response::new(Bytes::new()))
    }
}

#[cfg(test)]
mod hides_separator_tests {
    use super::hides_separator;

    #[test]
    fn encoded_separators_are_found_in_either_case() {
        for path in [
            "/channels/1%2F..%2Fusers",
            "/channels/1%2f..%2fusers",
            "/channels/1/%2E%2E/users",
            "/channels/1/%2e%2e/users",
            "/channels/1%5Cusers",
            "/channels/1%5cusers",
            "/channels/1\\users",
            "%2F",
        ] {
            assert!(hides_separator(path), "{path}");
        }
    }

    #[test]
    fn other_escapes_and_plain_paths_pass() {
        for path in [
            "/users/@me",
            "/channels/1/messages/2/reactions/%F0%9F%8E%89/@me",
            "/channels/1/messages/2/reactions/name%3A123/@me",
            "/guilds/1/members/search?query=%2",
            "/channels/1%2",
            "/channels/1%",
            "/channels/1%25",
            "/channels/1%2a",
            "",
        ] {
            assert!(!hides_separator(path), "{path}");
        }
    }
}
