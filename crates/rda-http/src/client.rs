//! [`Http`]: the bot's REST client.

use std::fmt;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::Poll;
use std::time::Duration;

use bytes::Bytes;
use http::header::{
    AUTHORIZATION, CONTENT_TYPE, HeaderValue, PROXY_AUTHORIZATION, RETRY_AFTER, USER_AGENT,
};
use rda_base::metrics::MetricsSink;
use rda_base::rt::{Runtime, TaskHandle};
use rda_base::time::{Clock, Mono};
use rda_base::trace::TRACEPARENT;
use rda_model::decode::DecodeReport;
use rda_model::json::{FromJson, JsonError};
use rda_model::secret::Token;
use tracing::Instrument;

use crate::circuit::{
    Admit, Breakers, CircuitClass, CircuitState, GATEWAY_ONLY_MAX_WAIT, GATEWAY_ONLY_QUEUE,
    waits_in_gateway_only,
};
use crate::coalesce::{FlightKey, Flights, SharedPriority};
use crate::dry_run::DryRun;
use crate::error::{DiscordError, HttpError};
use crate::observe::RestMetrics;
use crate::proxy::{
    INVALID_REQUESTS_HEADER, LONGEST_WAIT, MAX_WAIT_HEADER, PRIORITY_HEADER, PROXY_HEADER,
    ProxyRefusal, RestProxy,
};
use crate::ratelimit::{
    AcquireError, BrakeLevel, DEFAULT_GLOBAL_PER_SECOND, ForbiddenGuilds, INVALID_REQUEST_LIMIT,
    InvalidRequests, RateLimitHeaders, RateLimitStats, RateLimiter, SublimitKey, Sublimits,
    TooManyKind, asked_wait, classify_429, limiter_holds_retry,
};
use crate::retry_budget::RetryBudget;
use crate::route::{Major, Method, Route, RouteKind};
use crate::sync::{Sender, oneshot};
#[cfg(not(target_arch = "wasm32"))]
use crate::transport::NetworkProxy;
use crate::transport::{
    DEFAULT_UPLOAD_TIMEOUT, RequestTimeout, Transport, TransportError, TransportErrorKind,
    is_upload,
};

mod date;
mod download;
mod scope;

pub use self::date::ServerDate;
pub use self::scope::PriorityScope;

/// The Discord API version this client speaks.
pub const API_VERSION: u8 = 10;

/// The default base URL: Discord's API, version [`API_VERSION`].
// discord: discord-api-docs reference.mdx (API Versioning, Base URL)
pub const DEFAULT_BASE_URL: &str = "https://discord.com/api/v10";

/// How many times a request is sent at most, the first attempt included.
const MAX_ATTEMPTS: u32 = 3;

/// The first retry backoff; it doubles with each further retry.
const BASE_BACKOFF: Duration = Duration::from_millis(500);

/// How long requests are held while a 401 is being verified.
const VERIFY_HOLD: Duration = Duration::from_secs(2);

/// What a request through a REST proxy may take beyond its wait there and
/// its timeout, so that the proxy's answer about a timeout arrives instead
/// of a second one here.
const PROXY_GRACE: Duration = Duration::from_secs(5);

/// The header that records why an action was taken in the audit log.
// discord: developers/resources/audit-log.mdx, "Audit Logs".
const AUDIT_LOG_REASON: &str = "x-audit-log-reason";

/// Whether the bot token is known to work.
enum Auth {
    Valid,
    /// A 401 is being checked; these wait for the answer.
    Verifying(Vec<Sender<Verdict>>),
    Invalid,
}

/// What a check of the bot token after a 401 found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Discord accepted the token elsewhere: only the one route refused it.
    Works,
    /// The check got no clear answer (a network error, a 5xx), so the token
    /// is kept.
    Unknown,
    /// Discord refused the token again.
    Invalid,
}

/// Token state and the invalid request counter.
struct Guard {
    auth: Auth,
    invalid: InvalidRequests,
    /// `None` when the client was built without circuit breakers.
    breakers: Option<Breakers>,
    /// The per-guild 403 breaker; `None` without circuit breakers.
    forbidden: Option<ForbiddenGuilds>,
    /// The ceiling on retries across all requests.
    budget: RetryBudget,
    /// Until when Cloudflare blocks this IP: only interaction responses are
    /// sent before then.
    banned_until: Mono,
    /// The earliest moment the next `Background` request may go while the
    /// brake is at [`BrakeLevel::Warning`]; see [`Inner::pace_background`].
    background_next: Mono,
    /// When the sublimits that answered 429 reset, per request shape.
    sublimits: Sublimits,
    /// The `Date` of the latest response straight from Discord.
    server_date: Option<ServerDate>,
    /// Requests waiting for a breaker to close in gateway-only mode, woken
    /// when one does; see [`Inner::pass_breakers_waiting`].
    close_waiters: Vec<Sender<()>>,
    /// How many requests wait in gateway-only mode; at most
    /// [`GATEWAY_ONLY_QUEUE`].
    gateway_only_waiting: usize,
}

/// A request body with its content type.
///
/// Its `Debug` output shows the content type and the length, not the
/// bytes, which may hold credentials (an OAuth2 token request's form).
#[derive(Clone)]
#[non_exhaustive]
pub struct Body {
    /// The bytes sent.
    pub bytes: Bytes,
    /// The `Content-Type` header value.
    pub content_type: &'static str,
}

impl fmt::Debug for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Body")
            .field("content_type", &self.content_type)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// How urgent a request is, which decides who goes first when requests
/// compete for the global rate limit.
///
/// While the global limit has room, every request passes at once whatever its
/// priority. When requests have to wait for it, [`Interaction`](Self::Interaction)
/// goes strictly first and the rest share each window by weight:
/// [`Realtime`](Self::Realtime) 60, [`Background`](Self::Background) 30,
/// [`Bulk`](Self::Bulk) 10, so bulk work cannot starve replies to users and
/// still makes progress. The invalid-request brake also uses it: near the
/// limit (at [`BrakeLevel::Warning`]), `Bulk` requests are refused and
/// `Background` requests are paced to half the global limit, while
/// `Interaction` and `Realtime` requests are not held back.
///
/// Requests on interaction-token routes default to `Interaction`, all others
/// to the priority of the [`scope`](Self::scope) they are sent in, or
/// `Realtime` outside of one; set another for one request with
/// [`Request::priority`](crate::request::Request::priority).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Priority {
    /// Interaction callbacks and follow-ups: a user is waiting on a deadline.
    Interaction,
    /// Requests made while handling an event, such as replying to a message.
    Realtime,
    /// Jobs and periodic work that nobody is waiting on.
    Background,
    /// Mass operations such as bulk bans or migrations.
    Bulk,
}

impl Priority {
    /// The share of a contended global window (`Interaction` has none: it
    /// always goes first).
    pub const fn weight(self) -> u32 {
        match self {
            Self::Interaction => 0,
            Self::Realtime => 60,
            Self::Background => 30,
            Self::Bulk => 10,
        }
    }

    /// How long a request of this priority waits for the rate limit unless
    /// told otherwise: interactions and realtime work 10 s, background and
    /// bulk work 60 s.
    ///
    /// The first response to an interaction is the exception and never
    /// waits, see [`default_max_wait_on`](Self::default_max_wait_on).
    pub const fn default_max_wait(self) -> Duration {
        match self {
            Self::Interaction | Self::Realtime => Duration::from_secs(10),
            Self::Background | Self::Bulk => Duration::from_secs(60),
        }
    }

    /// Like [`default_max_wait`](Self::default_max_wait), for a request on
    /// `route`: zero for the first response to an interaction, which is
    /// worth nothing after three seconds. Follow-ups and edits with the
    /// interaction's token wait, since it works for 15 minutes.
    // discord: discord-api-docs interactions/receiving-and-responding.mdx,
    // "Followup Messages".
    pub fn default_max_wait_on(self, route: &Route) -> Duration {
        if route.is_interaction_callback() {
            Duration::ZERO
        } else {
            self.default_max_wait()
        }
    }

    /// The priority's name in the REST proxy's priority header
    /// ([`PRIORITY_HEADER`]): `interaction`,
    /// `realtime`, `background` or `bulk`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Interaction => "interaction",
            Self::Realtime => "realtime",
            Self::Background => "background",
            Self::Bulk => "bulk",
        }
    }

    /// Reads a priority name as written by [`as_str`](Self::as_str);
    /// `None` for an unknown one.
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.trim() {
            "interaction" => Self::Interaction,
            "realtime" => Self::Realtime,
            "background" => Self::Background,
            "bulk" => Self::Bulk,
            _ => return None,
        })
    }

    /// The default priority of a request on `route` sent from the calling
    /// code: `Interaction` on an interaction-token route, otherwise the
    /// priority of the innermost [`scope`](Self::scope), or `Realtime`
    /// outside of any.
    pub fn of(route: &Route) -> Self {
        if route.kind() == RouteKind::Interaction {
            Self::Interaction
        } else {
            Self::current().unwrap_or(Self::Realtime)
        }
    }
}

/// The condition of [`Request::only_if`](crate::request::Request::only_if).
#[derive(Clone)]
pub(crate) struct Condition(Arc<dyn Fn() -> bool + Send + Sync>);

impl Condition {
    pub(crate) fn new(wanted: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(wanted))
    }
}

impl fmt::Debug for Condition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Condition(..)")
    }
}

/// Headers one request sends besides the client's own, and how it may be
/// sent.
#[derive(Clone, Debug, Default)]
pub(crate) struct ExtraHeaders {
    /// `X-Audit-Log-Reason`, already encoded.
    pub(crate) reason: Option<HeaderValue>,
    /// An `Authorization` value that replaces the bot token, such as a
    /// user's bearer token. Marked sensitive.
    pub(crate) authorization: Option<HeaderValue>,
    /// Headers added with [`Request::header`](crate::request::Request::header),
    /// in the order they were added. Marked sensitive.
    pub(crate) other: Vec<(http::HeaderName, HeaderValue)>,
    /// The timeout set for this request alone.
    pub(crate) timeout: Option<Duration>,
    /// Asked right before each attempt.
    pub(crate) condition: Option<Condition>,
    /// Whether the caller said the request is safe to repeat, whatever its
    /// method. Not a header.
    pub(crate) idempotent: bool,
}

impl ExtraHeaders {
    /// Whether the request is like any other of its route, so that callers
    /// may share one.
    fn is_empty(&self) -> bool {
        self.reason.is_none()
            && self.authorization.is_none()
            && self.other.is_empty()
            && self.timeout.is_none()
            && self.condition.is_none()
    }

    /// Whether the request is still to be sent.
    fn wanted(&self) -> bool {
        self.condition
            .as_ref()
            .is_none_or(|condition| (condition.0)())
    }
}

impl Body {
    /// A body of `bytes` sent with the `Content-Type` `content_type`.
    pub fn new(bytes: impl Into<Bytes>, content_type: &'static str) -> Self {
        Self {
            bytes: bytes.into(),
            content_type,
        }
    }

    /// A JSON body.
    pub fn json(bytes: impl Into<Bytes>) -> Self {
        Self {
            bytes: bytes.into(),
            content_type: "application/json",
        }
    }

    /// Whether sending the body takes the time of an upload.
    fn is_upload(&self) -> bool {
        is_upload(self.content_type, self.bytes.len())
    }
}

/// A successful response, parsed only when asked.
///
/// Its `Debug` output shows the status, the headers and the body's length,
/// not the body, which may hold credentials (a token or a webhook URL).
#[derive(Clone)]
pub struct RawResponse {
    status: u16,
    headers: http::HeaderMap,
    body: Bytes,
    rate_limit: RateLimitStats,
    /// The client's metrics sink, for what parsing the body tolerated.
    metrics: Option<Arc<dyn MetricsSink>>,
}

impl fmt::Debug for RawResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawResponse")
            .field("status", &self.status)
            .field("headers", &self.headers)
            .field("body_len", &self.body.len())
            .field("rate_limit", &self.rate_limit)
            .finish_non_exhaustive()
    }
}

impl RawResponse {
    /// The HTTP status (2xx).
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The response headers.
    pub fn headers(&self) -> &http::HeaderMap {
        &self.headers
    }

    /// The raw body.
    pub fn bytes(&self) -> &Bytes {
        &self.body
    }

    /// How the rate limit affected the request: how long it waited for the
    /// limiter and how many 429s the client absorbed before this response.
    pub fn rate_limit(&self) -> RateLimitStats {
        self.rate_limit
    }

    /// Parses the body as `T`.
    ///
    /// What the parse tolerated (fields that did not arrive and were read
    /// as their default, list elements that did not parse and were left
    /// out, unknown enum values and shapes; see [`rda_model::decode`]) is
    /// counted in the client's [metrics sink](HttpBuilder::metrics), under
    /// `rda_model_missing_field_total{type,field}` and
    /// `rda_model_elements_degraded_total{type,reason}`, each time the body
    /// is parsed.
    ///
    /// # Errors
    ///
    /// Returns a [`JsonError`] when the body does not match `T`; the raw body
    /// stays available through [`bytes`](Self::bytes).
    pub fn model<T: FromJson>(&self) -> Result<T, JsonError> {
        let mut report = DecodeReport::new();
        let value = T::from_json_reported(&self.body, &mut report)?;
        if let Some(sink) = &self.metrics {
            report.record(&**sink);
        }
        Ok(value)
    }

    /// Parses the body as JSON into any deserializable `T`, such as
    /// `serde_json::Value` or a struct of your own: for the answer of a
    /// [raw request](Http::raw) to an endpoint RDA has no model for.
    /// [`model`](Self::model) is the faster path for RDA's own models.
    ///
    /// # Errors
    ///
    /// Returns a [`JsonError`] when the body is not JSON or does not match
    /// `T`; the raw body stays available through [`bytes`](Self::bytes).
    pub fn json<T: serde_core::de::DeserializeOwned>(&self) -> Result<T, JsonError> {
        rda_model::json::from_slice(&mut self.body.to_vec())
    }
}

/// A typed response together with the HTTP status and headers it came
/// with: what a request returns after
/// [`with_headers`](crate::request::Request::with_headers).
///
/// Typed endpoints return only the parsed body. Ask for this wrapper when
/// a header matters too, for example the rate limit headers
/// (`x-ratelimit-remaining`, `x-ratelimit-bucket`) to watch a bucket, or a
/// header Discord added that this version does not read. The rate limiter
/// has already applied the rate limit headers by the time the response is
/// returned; reading them here does not change its behaviour.
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http) -> Result<(), rda_http::error::HttpError> {
/// use rda_model::id::ChannelId;
///
/// let response = http
///     .api()
///     .get_channel(ChannelId::new(80351110224678912).unwrap())
///     .with_headers()
///     .await?;
/// let remaining = response
///     .headers()
///     .get("x-ratelimit-remaining")
///     .and_then(|value| value.to_str().ok())
///     .and_then(|value| value.parse::<u32>().ok());
/// let channel = response.into_body();
/// # let _ = (remaining, channel);
/// # Ok(()) }
/// ```
#[derive(Clone, Debug)]
pub struct Response<T> {
    status: u16,
    headers: http::HeaderMap,
    body: T,
    rate_limit: RateLimitStats,
}

impl<T> Response<T> {
    /// A response with `status`, `headers` and the parsed `body`, and empty
    /// [`rate_limit`](Self::rate_limit) statistics (for tests and custom
    /// transports; the client fills them in for the responses it returns).
    pub fn new(status: u16, headers: http::HeaderMap, body: T) -> Self {
        Self {
            status,
            headers,
            body,
            rate_limit: RateLimitStats::default(),
        }
    }

    /// How the rate limit affected the request: how long it waited for the
    /// limiter, and how many 429s the client absorbed by waiting and
    /// sending it again. See [`RateLimitStats`].
    pub fn rate_limit(&self) -> RateLimitStats {
        self.rate_limit
    }

    /// The response with `stats` as its rate limit statistics.
    pub(crate) fn with_rate_limit(mut self, stats: RateLimitStats) -> Self {
        self.rate_limit = stats;
        self
    }

    /// The HTTP status (2xx: unsuccessful responses are errors).
    pub fn status(&self) -> u16 {
        self.status
    }

    /// The response headers. Header names are lowercase; look them up with
    /// [`HeaderMap::get`](http::HeaderMap::get).
    pub fn headers(&self) -> &http::HeaderMap {
        &self.headers
    }

    /// The parsed body.
    pub fn body(&self) -> &T {
        &self.body
    }

    /// The parsed body, dropping the status and headers.
    pub fn into_body(self) -> T {
        self.body
    }

    /// The status, headers and parsed body, taken apart.
    pub fn into_parts(self) -> (u16, http::HeaderMap, T) {
        (self.status, self.headers, self.body)
    }
}

/// Builds an [`Http`] client.
#[must_use = "call `build` to create the client"]
pub struct HttpBuilder {
    /// `None` for a client that only sends routes carrying their own
    /// credentials, such as a [`WebhookHttp`](crate::webhook::WebhookHttp).
    token: Option<Token>,
    base_url: String,
    global_per_second: u32,
    /// How many processes share the global limit; at least 1.
    global_split: u32,
    transport: Option<Arc<dyn Transport>>,
    user_agent_suffix: Option<String>,
    invalid_request_limit: u32,
    coalesce_gets: bool,
    strict_accessibility: bool,
    message_nonces: bool,
    rest_proxy: Option<RestProxy>,
    metrics: Option<Arc<dyn MetricsSink>>,
    dry_run: Option<DryRun>,
    circuit_breakers: bool,
    timeouts: Timeouts,
    #[cfg(not(target_arch = "wasm32"))]
    network_proxy: Option<NetworkProxy>,
}

/// The settings of [`HttpBuilder`] that make sense for every client built on
/// one, as methods of a builder with the field `http: HttpBuilder`.
macro_rules! http_settings {
    () => {
        /// How long one attempt of a request may take once it is sent; see
        /// [`HttpBuilder::timeout`](crate::client::HttpBuilder::timeout).
        /// The default is 15 seconds.
        pub fn timeout(mut self, timeout: std::time::Duration) -> Self {
            self.http = self.http.timeout(timeout);
            self
        }

        /// How long one attempt of an upload may take; see
        /// [`HttpBuilder::upload_timeout`](crate::client::HttpBuilder::upload_timeout).
        /// The default is 120 seconds.
        pub fn upload_timeout(mut self, timeout: std::time::Duration) -> Self {
            self.http = self.http.upload_timeout(timeout);
            self
        }

        /// Reaches Discord through the outbound HTTP proxy `proxy` instead
        /// of the one of the environment; see
        /// [`HttpBuilder::network_proxy`](crate::client::HttpBuilder::network_proxy).
        #[cfg(not(target_arch = "wasm32"))]
        pub fn network_proxy(mut self, proxy: crate::transport::NetworkProxy) -> Self {
            self.http = self.http.network_proxy(proxy);
            self
        }

        /// Reports the client's REST metrics to `sink`; see
        /// [`HttpBuilder::metrics`](crate::client::HttpBuilder::metrics).
        /// Off by default.
        pub fn metrics(mut self, sink: std::sync::Arc<dyn rda_base::metrics::MetricsSink>) -> Self {
            self.http = self.http.metrics(sink);
            self
        }

        /// Runs the client as a [dry run](crate::dry_run), which sends
        /// reads only; see
        /// [`HttpBuilder::dry_run`](crate::client::HttpBuilder::dry_run).
        /// Off by default.
        pub fn dry_run(mut self, dry_run: crate::dry_run::DryRun) -> Self {
            self.http = self.http.dry_run(dry_run);
            self
        }

        /// Lowers the number of invalid requests (401, 403, 429) per ten
        /// minutes the brakes allow, from Discord's 10,000; see
        /// [`HttpBuilder::invalid_request_limit`](crate::client::HttpBuilder::invalid_request_limit).
        pub fn invalid_request_limit(mut self, limit: u32) -> Self {
            self.http = self.http.invalid_request_limit(limit);
            self
        }

        /// Sends requests to `url` instead of Discord, for example a REST
        /// proxy. Give it without a trailing slash, including the API
        /// version path.
        pub fn base_url(mut self, url: impl Into<String>) -> Self {
            self.http = self.http.base_url(url);
            self
        }

        /// Sends requests through `transport` instead of the default
        /// `ReqwestTransport` (for tests, recording or a custom HTTP stack).
        pub fn transport(
            mut self,
            transport: std::sync::Arc<dyn crate::transport::Transport>,
        ) -> Self {
            self.http = self.http.transport(transport);
            self
        }

        /// Appends `suffix` to the `User-Agent` header.
        pub fn user_agent_suffix(mut self, suffix: impl Into<String>) -> Self {
            self.http = self.http.user_agent_suffix(suffix);
            self
        }
    };
}

pub(crate) use http_settings;

/// How long one attempt may take.
#[derive(Clone, Copy)]
struct Timeouts {
    /// `None` leaves it to the transport.
    request: Option<Duration>,
    /// `None` for the default, or the transport's limit if longer.
    upload: Option<Duration>,
}

impl HttpBuilder {
    /// How long one attempt of a request may take once it is sent, from
    /// connecting to the end of the response. The default is the
    /// transport's limit, 15 seconds for the built-in one. A request that
    /// takes longer fails with [`HttpError::Transport`], after the retries
    /// its method allows. Waiting for the rate limit does not count.
    ///
    /// Uploads have their own limit,
    /// [`upload_timeout`](Self::upload_timeout), and one request can be
    /// given another with
    /// [`Request::timeout`](crate::request::Request::timeout).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeouts.request = Some(timeout);
        self
    }

    /// How long one attempt of an upload may take: a request with files,
    /// or with a body of 256 KiB and more (images travel inside JSON), and
    /// also a [download](Http::download) that may be that large. The
    /// default is 120 seconds, or the transport's limit if that is longer.
    ///
    /// Raise it for a bot that sends large files over a slow connection:
    /// 100 MiB at 2 Mbit/s take seven minutes.
    pub fn upload_timeout(mut self, timeout: Duration) -> Self {
        self.timeouts.upload = Some(timeout);
        self
    }

    /// Reaches Discord through the outbound HTTP proxy `proxy`, for
    /// networks that allow no direct connections. The default is the proxy
    /// of the environment (`HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`);
    /// [`NetworkProxy::none`] turns that off.
    ///
    /// Requests go through a tunnel, so the proxy never sees them or the
    /// token; see [`rda_rt::proxy`]. With a custom
    /// [`transport`](Self::transport) the setting has no effect. A [REST
    /// proxy](Self::rest_proxy) with an `http://` address is always reached
    /// directly; one with `https://` is too, unless the environment's proxy
    /// applies to its host.
    ///
    /// Not on `wasm32`, where the JavaScript runtime makes the connections.
    ///
    /// ```no_run
    /// # fn run(token: rda_model::secret::Token) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_http::client::Http;
    /// use rda_http::transport::NetworkProxy;
    ///
    /// let proxy = NetworkProxy::new("http://proxy.example:3128")?;
    /// let http = Http::builder(token).network_proxy(proxy).build_default()?;
    /// # let _ = http; Ok(()) }
    /// ```
    #[cfg(not(target_arch = "wasm32"))]
    pub fn network_proxy(mut self, proxy: NetworkProxy) -> Self {
        self.network_proxy = Some(proxy);
        self
    }

    /// Whether the client uses [circuit breakers](crate::circuit): when
    /// half of a group of routes' requests fail on Discord's side (`5xx`,
    /// timeouts, connection errors) over 30 seconds, further requests of
    /// the group fail at once with [`HttpError::CircuitOpen`] instead of
    /// waiting for the same failure, until a probe request succeeds. On by
    /// default.
    ///
    /// The same setting controls the per-guild 403 breaker: a guild that
    /// answers `403 Forbidden` ten times within a minute gets no requests
    /// but interaction responses for five minutes
    /// ([`HttpError::GuildForbidden`]), because every 403 counts toward
    /// Discord's invalid request limit.
    ///
    /// Turn them off only when something else already guards the client,
    /// for example a test that scripts long runs of server errors.
    pub fn circuit_breakers(mut self, enabled: bool) -> Self {
        self.circuit_breakers = enabled;
        self
    }

    /// Runs the client as a [dry run](crate::dry_run): reads are sent,
    /// changing requests fail with [`HttpError::DryRun`] without being
    /// sent (interaction responses are sent unless `dry_run` blocks them
    /// too). Off by default.
    pub fn dry_run(mut self, dry_run: DryRun) -> Self {
        self.dry_run = Some(dry_run);
        self
    }

    /// Reports the client's REST metrics to `sink`: requests by route
    /// template, method and status, request durations, rate limiter
    /// waits, 429s by scope, Cloudflare bans, retries and timeouts (the
    /// `rda_rest_*` metrics of [`rda_base::metrics`]). Off by default.
    ///
    /// A bot client attaches its own registry to the REST client it runs
    /// with (see [`Http::attach_metrics`]), so this is only needed for a
    /// client used on its own, or to send the metrics elsewhere.
    pub fn metrics(mut self, sink: Arc<dyn MetricsSink>) -> Self {
        self.metrics = Some(sink);
        self
    }

    /// Sends requests through a REST proxy (`rda-proxy rest`), which owns
    /// the rate limits of every process using the bot token.
    ///
    /// Every request sent with the bot token goes to the proxy and is not
    /// rate limited by this client. Interaction callbacks and follow-ups go
    /// straight to the [base URL](Self::base_url) (Discord), so replies
    /// keep working while the proxy is down; so do requests that carry
    /// other credentials (webhook tokens, OAuth2 bearer tokens), which do
    /// not count against the bot's limits and which the proxy does not
    /// forward. Errors the proxy
    /// makes itself are [`HttpError::Proxy`],
    /// [`HttpError::RateLimited`] or [`HttpError::InvalidRequestBrake`];
    /// when the proxy cannot reach Discord the request fails or is retried
    /// like after a network error. For a proxy whose certificate comes
    /// from a private CA, or that requires client certificates, see
    /// [`RestProxy::tls`](crate::proxy::RestProxy::tls) (not on wasm32).
    /// See [`crate::proxy`].
    ///
    /// ```no_run
    /// # fn run(token: rda_model::secret::Token) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_http::client::Http;
    /// use rda_http::proxy::{ProxySecret, RestProxy};
    ///
    /// let secret = ProxySecret::new(std::fs::read_to_string("/run/secrets/rda-proxy")?)?;
    /// let builder = Http::builder(token)
    ///     .rest_proxy(RestProxy::new("http://rest-proxy:8080/api/v10").secret(secret));
    /// # let _ = builder; Ok(()) }
    /// ```
    pub fn rest_proxy(mut self, proxy: RestProxy) -> Self {
        self.rest_proxy = Some(proxy);
        self
    }

    /// Refuses messages with accessibility problems instead of warning
    /// about them. Off by default.
    ///
    /// RDA's send paths check each reply with
    /// [`Reply::validate_for`](crate::builders::Reply::validate_for): images
    /// without alt text and labels made only of emoji are logged as
    /// warnings in debug builds. With this on, in every build, such a
    /// message fails with a
    /// [`ValidationError`](crate::builders::ValidationError) and nothing is
    /// sent, so a test suite or CI run catches it. Of an edit only the parts
    /// it sets are checked
    /// ([`Reply::validate_edit_for`](crate::builders::Reply::validate_edit_for)).
    pub fn strict_accessibility(self) -> Self {
        self.strict_accessibility_if(true)
    }

    /// Turns the [strict accessibility check](Self::strict_accessibility)
    /// on if `condition` is true and leaves it off (warnings only) if it is
    /// false. Use it to decide at runtime, such as
    /// `.strict_accessibility_if(cfg!(test))` or from an environment
    /// variable read in CI.
    pub fn strict_accessibility_if(mut self, condition: bool) -> Self {
        self.strict_accessibility = condition;
        self
    }

    /// Whether RDA's message helpers give each new channel message a random
    /// [`nonce`](crate::builders::Reply::nonce) when it has none. On by
    /// default.
    ///
    /// With a nonce a message can be sent again after a network error or a
    /// server error of Discord: when the first try had arrived after all,
    /// Discord does not post it twice. Without one the message is lost, or
    /// at least the helper returns the error.
    ///
    /// The nonce is part of the message that Discord returns and sends to
    /// bots; people do not see it. Turn this off when another program relies
    /// on messages without a nonce. On wasm32, which has no source of random
    /// numbers of its own, no nonce is made.
    pub fn message_nonces(mut self, enabled: bool) -> Self {
        self.message_nonces = enabled;
        self
    }

    /// Whether identical `GET` requests in flight at the same time share one
    /// request to Discord. On by default.
    ///
    /// Two `GET`s are identical when they have the same real path, query
    /// string and kind of credentials ([`RouteKind`]). While the first is in
    /// flight, later ones send nothing and receive a copy of its outcome:
    /// the same response, or the same error. A request that starts after
    /// the first one finished is sent anew; nothing is cached.
    ///
    /// Turn it off only if every call must reach Discord on its own, for
    /// example to measure latency.
    pub fn coalesce_gets(mut self, enabled: bool) -> Self {
        self.coalesce_gets = enabled;
        self
    }

    /// Lowers the number of invalid requests (401, 403, 429) per ten minutes
    /// the brakes allow, from Discord's 10,000. Use it when several processes
    /// share one IP address, giving each its share.
    pub fn invalid_request_limit(mut self, limit: u32) -> Self {
        self.invalid_request_limit = limit.min(INVALID_REQUEST_LIMIT);
        self
    }

    /// Sends requests to `url` instead of Discord, for example a REST proxy.
    /// Give it without a trailing slash, including the API version path.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into().trim_end_matches('/').to_owned();
        self
    }

    /// The global limit in requests per second (50 unless Discord raised it
    /// for the bot).
    ///
    /// This is the bot's whole limit; when several processes send requests
    /// with the same bot token without a [REST proxy](Self::rest_proxy),
    /// give each its share with
    /// [`global_limit_split`](Self::global_limit_split).
    pub fn global_limit(mut self, per_second: u32) -> Self {
        self.global_per_second = per_second;
        self
    }

    /// Shares the [global limit](Self::global_limit) evenly between
    /// `processes` processes that send requests with the same bot token,
    /// each with its own rate limiter: this client allows
    /// `global_limit / processes` requests per second (rounded down, at
    /// least 1). `0` counts as 1, the default.
    ///
    /// Discord counts the global limit per bot, not per connection, so
    /// processes that each allowed the whole limit would together exceed
    /// it and be answered with global 429s. A static split never exceeds
    /// it, but leaves a busy process unable to use the share of an idle
    /// one; a [REST proxy](Self::rest_proxy) shares the limit as needed
    /// instead, and owns it: requests sent through the proxy do not pass
    /// this client's limiter, so the split only applies to the requests
    /// this client sends itself.
    ///
    /// The order of the two calls does not matter: the split applies to
    /// whatever global limit the builder ends up with.
    ///
    /// ```
    /// # fn run(token: rda_model::secret::Token) {
    /// use rda_http::client::Http;
    ///
    /// // One of four shard processes of a bot with the default limit of
    /// // 50: this one sends at most 12 requests per second.
    /// let builder = Http::builder(token).global_limit_split(4);
    /// # let _ = builder; }
    /// ```
    // discord: developers/topics/rate-limits.mdx, "Global Rate Limit":
    // 50 requests per second per bot, independent of the route.
    pub fn global_limit_split(mut self, processes: u32) -> Self {
        self.global_split = processes.max(1);
        self
    }

    /// This client's share of the global limit, in requests per second.
    fn global_share(&self) -> u32 {
        (self.global_per_second / self.global_split.max(1)).max(1)
    }

    /// Sends requests through `transport` instead of the default
    /// `ReqwestTransport` (for tests, recording or a custom HTTP stack).
    pub fn transport(mut self, transport: Arc<dyn Transport>) -> Self {
        self.transport = Some(transport);
        self
    }

    /// Appends `suffix` to the `User-Agent` header, to identify the bot.
    pub fn user_agent_suffix(mut self, suffix: impl Into<String>) -> Self {
        self.user_agent_suffix = Some(suffix.into());
        self
    }

    /// Creates the client and starts its rate limiter on `runtime`.
    ///
    /// Returns the client and the rate limiter task's handle.
    ///
    /// # Errors
    ///
    /// Fails when the default transport cannot be created (TLS
    /// initialization) or the user agent suffix is not a valid header value.
    pub fn build(
        self,
        runtime: &dyn Runtime,
        clock: Arc<dyn Clock>,
    ) -> Result<(Http, TaskHandle), TransportError> {
        let global_share = self.global_share();
        #[cfg(not(target_arch = "wasm32"))]
        let mut rest_transport = None;
        #[cfg(not(target_arch = "wasm32"))]
        let transport: Arc<dyn Transport> = match (self.transport, self.network_proxy) {
            (Some(transport), _) => transport,
            (None, None) => default_transport()?,
            (None, Some(proxy)) => {
                let config = crate::transport::TransportConfig {
                    network_proxy: proxy,
                    ..Default::default()
                };
                // Set up for Discord alone: a REST proxy without TLS
                // settings is reached by the environment's rules.
                if self.rest_proxy.is_some() {
                    rest_transport = Some(default_transport()?);
                }
                Arc::new(crate::transport::ReqwestTransport::new(&config)?)
            }
        };
        #[cfg(target_arch = "wasm32")]
        let transport = match self.transport {
            Some(transport) => transport,
            None => default_transport()?,
        };
        let mut agent = format!(
            "DiscordBot (https://github.com/rda-rs/rda, {})",
            env!("CARGO_PKG_VERSION")
        );
        if let Some(suffix) = &self.user_agent_suffix {
            agent.push(' ');
            agent.push_str(suffix);
        }
        let invalid = |error: http::header::InvalidHeaderValue| {
            TransportError::new(TransportErrorKind::Other, Some(Box::new(error)))
        };
        let user_agent = HeaderValue::from_str(&agent).map_err(invalid)?;
        let authorization = match &self.token {
            Some(token) => {
                let mut value = HeaderValue::from_str(&format!("Bot {}", token.expose_secret()))
                    .map_err(invalid)?;
                value.set_sensitive(true);
                Some(value)
            }
            None => None,
        };
        let proxy = match self.rest_proxy {
            Some(proxy) => {
                if proxy.is_plaintext_remote() {
                    tracing::warn!(
                        "the REST proxy is reached over plain http on a non-loopback address; \
                         the bot token crosses that network unencrypted"
                    );
                }
                let authorization = match proxy.proxy_secret() {
                    Some(secret) => {
                        let mut value =
                            HeaderValue::from_str(&format!("Bearer {}", secret.expose_secret()))
                                .map_err(invalid)?;
                        value.set_sensitive(true);
                        Some(value)
                    }
                    None => None,
                };
                // Proxies have no TLS settings of their own on wasm32.
                #[cfg(target_arch = "wasm32")]
                let transport = None;
                #[cfg(not(target_arch = "wasm32"))]
                let transport = proxy_transport(&proxy)?.or(rest_transport);
                Some(ProxyTarget {
                    url: proxy.url().to_owned(),
                    authorization,
                    transport,
                })
            }
            None => None,
        };
        let (limiter, task) = RateLimiter::spawn(runtime, Arc::clone(&clock), global_share);
        let inner = Inner {
            background_spacing: background_spacing(global_share),
            global_share,
            proxy,
            base_url: self.base_url,
            authorization,
            user_agent,
            transport,
            limiter,
            dm_channels: crate::dm::DmChannels::default(),
            clock,
            metrics: RestMetrics::new(self.metrics),
            timeouts: self.timeouts,
            dry_run: self.dry_run,
            flights: Flights::default(),
            coalesce_gets: self.coalesce_gets,
            strict_accessibility: self.strict_accessibility,
            message_nonces: self.message_nonces,
            own_changes: crate::own_changes::OwnChanges::default(),
            deprecations: crate::deprecation::Warned::default(),
            local: crate::local::LocalTokens::default(),
            guard: Mutex::new(Guard {
                auth: Auth::Valid,
                invalid: InvalidRequests::new(self.invalid_request_limit),
                breakers: self.circuit_breakers.then(Breakers::default),
                forbidden: self.circuit_breakers.then(ForbiddenGuilds::default),
                budget: RetryBudget::default(),
                banned_until: Mono::ZERO,
                background_next: Mono::ZERO,
                sublimits: Sublimits::default(),
                server_date: None,
                close_waiters: Vec::new(),
                gateway_only_waiting: 0,
            }),
        };
        // On wasm32 the transport and clock need not be `Send`: everything
        // runs on the one JavaScript thread, so the shared state is never
        // sent anywhere.
        #[cfg_attr(target_arch = "wasm32", allow(clippy::arc_with_non_send_sync))]
        let inner = Arc::new(inner);
        Ok((Http(inner), task))
    }

    /// Creates the client on the default runtime and clock of the target:
    /// tokio and the system clock on native targets, the JavaScript event
    /// loop and clock on `wasm32` (with the `fetch` feature).
    ///
    /// [`build`](Self::build) without choosing a runtime: the rate limiter
    /// runs as a detached task that stops once the client and all of its
    /// clones are dropped. [`Http::new`] is the same for a client without
    /// further settings.
    ///
    /// # Errors
    ///
    /// As for [`build`](Self::build): the default transport cannot be
    /// created (TLS initialization) or the user agent suffix is not a
    /// valid header value.
    ///
    /// # Panics
    ///
    /// On native targets, when called outside a tokio runtime: the rate
    /// limiter task is spawned on the current one.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_http::client::Http;
    /// use rda_model::secret::Token;
    ///
    /// let http = Http::builder(Token::from_env()?)
    ///     .user_agent_suffix("deploy-script/1.0")
    ///     .build_default()?;
    /// let me = http.api().get_my_user().await?;
    /// # let _ = me; Ok(()) }
    /// ```
    #[cfg(any(not(target_arch = "wasm32"), feature = "fetch"))]
    #[cfg_attr(docsrs, doc(cfg(any(not(target_arch = "wasm32"), feature = "fetch"))))]
    pub fn build_default(self) -> Result<Http, TransportError> {
        #[cfg(not(target_arch = "wasm32"))]
        let (runtime, clock): (_, Arc<dyn Clock>) = (
            rda_rt::tokio::TokioRuntime::default(),
            Arc::new(rda_rt::tokio::RealClock::new()),
        );
        #[cfg(target_arch = "wasm32")]
        let (runtime, clock): (_, Arc<dyn Clock>) = (
            rda_rt::wasm::WasmRuntime,
            Arc::new(rda_rt::wasm::WasmClock::new()),
        );
        // The limiter's task ends by itself once every handle to the
        // client is gone, so its handle can be dropped.
        let (http, _limiter) = self.build(&runtime, clock)?;
        Ok(http)
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn default_transport() -> Result<Arc<dyn Transport>, TransportError> {
    let transport =
        crate::transport::ReqwestTransport::new(&crate::transport::TransportConfig::default())?;
    Ok(Arc::new(transport))
}

#[cfg(all(target_arch = "wasm32", feature = "fetch"))]
fn default_transport() -> Result<Arc<dyn Transport>, TransportError> {
    Ok(Arc::new(crate::transport::FetchTransport::default()))
}

#[cfg(all(target_arch = "wasm32", not(feature = "fetch")))]
fn default_transport() -> Result<Arc<dyn Transport>, TransportError> {
    Err(TransportError::new(
        TransportErrorKind::Other,
        Some(
            "no transport on wasm32 without the `fetch` feature of rda-http; enable it or pass \
             one with `transport`"
                .into(),
        ),
    ))
}

/// The REST proxy a client sends through.
struct ProxyTarget {
    url: String,
    /// `Proxy-Authorization`, marked sensitive.
    authorization: Option<HeaderValue>,
    /// The transport for requests to the proxy when it has TLS settings of
    /// its own; otherwise they share the client's transport.
    transport: Option<Arc<dyn Transport>>,
}

/// The transport of a REST proxy with TLS settings, if it has them.
#[cfg(not(target_arch = "wasm32"))]
fn proxy_transport(proxy: &RestProxy) -> Result<Option<Arc<dyn Transport>>, TransportError> {
    let Some(tls) = proxy.proxy_tls() else {
        return Ok(None);
    };
    if !proxy.url().starts_with("https://") {
        return Err(TransportError::new(
            TransportErrorKind::Other,
            Some(
                "the REST proxy has TLS settings but its URL is not https://; use an https:// \
                 URL or drop the TLS settings"
                    .into(),
            ),
        ));
    }
    let transport = crate::transport::ReqwestTransport::with_proxy_tls(
        &crate::transport::TransportConfig::default(),
        tls,
    )?;
    Ok(Some(Arc::new(transport)))
}

/// What a proxy's own answer means for the request.
enum ProxyOutcome {
    /// Fail with this error.
    Fail(HttpError),
    /// The proxy could not exchange the request with Discord: handle it
    /// like a transport failure of this kind.
    Upstream(TransportErrorKind),
}

struct Inner {
    /// The REST proxy, if the client uses one.
    proxy: Option<ProxyTarget>,
    base_url: String,
    /// The bot authorization header; `None` for a tokenless client.
    authorization: Option<HeaderValue>,
    user_agent: HeaderValue,
    transport: Arc<dyn Transport>,
    limiter: RateLimiter,
    /// The DM channels the bot has opened.
    dm_channels: crate::dm::DmChannels,
    clock: Arc<dyn Clock>,
    timeouts: Timeouts,
    /// Where the REST metrics go, once a sink is set.
    metrics: RestMetrics,
    /// Refuses changing requests, if set.
    dry_run: Option<DryRun>,
    /// The `GET` requests in flight, for coalescing.
    flights: Flights,
    coalesce_gets: bool,
    strict_accessibility: bool,
    message_nonces: bool,
    /// The permissions this client changed lately.
    own_changes: crate::own_changes::OwnChanges,
    /// The deprecated items this client has warned about.
    deprecations: crate::deprecation::Warned,
    /// The interaction tokens the program answers itself.
    local: crate::local::LocalTokens,
    /// The gap between two `Background` requests while the brake is at
    /// [`BrakeLevel::Warning`]: half the global limit's rate.
    background_spacing: Duration,
    /// This client's share of the global limit, in requests per second.
    global_share: u32,
    guard: Mutex<Guard>,
}

/// The gap between two `Background` requests at [`BrakeLevel::Warning`]:
/// two global slots each, so they go at most at half of `per_second`.
fn background_spacing(per_second: u32) -> Duration {
    Duration::from_secs(2) / per_second.max(1)
}

/// The bot's REST client: authorization, rate limits and retries for every
/// request.
///
/// Cloning is cheap and shares the connection pool and the rate limiter.
///
/// # Helpers and endpoints
///
/// `Http` itself has the client's configuration and state ([`clock`],
/// [`metrics`], [`dry_run`], [`circuit_state`], ...), raw requests
/// ([`request`]) and hand-written helpers that do more than one request
/// or keep state, such as the lazy pagers ([`channel_messages`],
/// [`guild_members`]) and command registration ([`sync_commands`]).
///
/// Every Discord REST operation is one method on [`Api`], the view
/// returned by [`api`](Self::api): `http.api().create_message(..)`,
/// `http.api().get_channel(..)`. These methods are named after Discord's
/// operation IDs and mirror its routes one to one; most are generated from
/// Discord's OpenAPI description. Keeping them apart means a new Discord
/// operation can never clash with a method of the client.
///
/// Reach for a helper when one exists (in `rda`, the rich models and
/// context helpers wrap these calls with validation and cache updates);
/// use [`api`](Self::api) for everything else, or when the exact request
/// matters.
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http) -> Result<(), rda_http::error::HttpError> {
/// use rda_model::id::ChannelId;
///
/// let channel = ChannelId::new(80351110224678912).unwrap();
///
/// // One Discord operation: `GET /channels/{channel_id}`.
/// let info = http.api().get_channel(channel).await?;
///
/// // A helper: pages through the channel's history as it is read.
/// let recent = http.channel_messages(channel).limit(250).collect().await?;
/// # let _ = (info, recent);
/// # Ok(()) }
/// ```
///
/// [`clock`]: Self::clock
/// [`metrics`]: Self::metrics
/// [`dry_run`]: Self::dry_run
/// [`circuit_state`]: Self::circuit_state
/// [`request`]: Self::request
/// [`channel_messages`]: Self::channel_messages
/// [`guild_members`]: Self::guild_members
/// [`sync_commands`]: Self::sync_commands
///
/// # Reliability
///
/// - Every request waits for a permit from the rate limiter, up to its
///   `max_wait`.
/// - A 429 is reported to the limiter and the request is tried again, at most
///   three attempts in all, after the 429's wait if that fits the request's
///   `max_wait`. A Cloudflare ban fails at once, and until it is over every
///   request but interaction responses fails with
///   [`HttpError::CloudflareBan`] without being sent.
/// - Network errors and 5xx responses are retried only for idempotent methods
///   (`GET`, `PUT`, `DELETE`), with jittered exponential backoff. When no
///   connection could be made, the request was never sent, so every method
///   is retried.
/// - Retries of all requests together are capped: within ten seconds, at
///   most a tenth of the requests sent, and at least five per second.
///   Beyond that a failure is returned at once (a 429 as
///   [`HttpError::RateLimited`]), so retries never multiply the load
///   while Discord struggles.
/// - 401, 403 and 429 responses (except shared 429s) are counted over ten
///   minutes. At 95 % of Discord's limit of 10,000 only interaction routes are
///   sent ([`HttpError::InvalidRequestBrake`]), so the bot never gets its IP
///   banned by Cloudflare. From 80 % ([`BrakeLevel::Warning`]) `Bulk`
///   requests are refused the same way and `Background` requests go at
///   most at half the global limit (25 per second by default), each
///   waiting for its turn within its `max_wait`; `Interaction` and
///   `Realtime` requests are not slowed.
/// - A 401 on a bot-token route does not stop the bot at once: requests are
///   held up to two seconds while `GET /users/@me` checks the token. If that
///   fails too, the token is invalid and every later request fails with
///   [`HttpError::Unauthorized`] without being sent; otherwise only the one
///   request fails.
/// - Identical `GET` requests (same path, query string and kind of
///   credentials) that are in flight at the same time are sent once, and
///   every caller receives a copy of the outcome; see
///   [`HttpBuilder::coalesce_gets`]. The shared request goes with the most
///   urgent priority of the callers that joined it (taking effect the next
///   time it passes the rate limiter) and the `max_wait` of the caller that
///   started it, and it keeps running for the others if that caller is
///   dropped. Requests with a body and other methods are never shared.
/// - [Circuit breakers](crate::circuit) stop sending a group of routes
///   whose requests keep failing on Discord's side (`5xx`, timeouts);
///   while one is open, its requests fail at once with
///   [`HttpError::CircuitOpen`]. While every bot-token request is refused
///   ([`Http::rest_unavailable`]), the bot's message sends, edits and
///   reactions wait up to 30 seconds (within their `max_wait`) for the
///   breakers to close instead; see the
///   [circuit module](crate::circuit#gateway-only-mode). A guild that
///   answers `403 Forbidden` ten times within a minute is paused for five
///   minutes
///   ([`HttpError::GuildForbidden`]). See [`HttpBuilder::circuit_breakers`].
#[derive(Clone)]
pub struct Http(Arc<Inner>);

/// A handle to an [`Http`] client that does not keep it alive, from
/// [`Http::downgrade`]. The client's background task stops once every
/// strong handle is gone; hold this in values that may outlive the bot,
/// such as received events.
#[derive(Clone)]
pub struct WeakHttp(std::sync::Weak<Inner>);

impl WeakHttp {
    /// The client, or `None` once every [`Http`] handle was dropped.
    pub fn upgrade(&self) -> Option<Http> {
        self.0.upgrade().map(Http)
    }
}

impl fmt::Debug for WeakHttp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WeakHttp")
            .field("alive", &(self.0.strong_count() > 0))
            .finish()
    }
}

/// Every Discord REST operation of an [`Http`] client, one method each:
/// what [`Http::api`] returns.
///
/// The methods are named after Discord's operation IDs (`get_channel`,
/// `create_message`, `list_messages`) and send exactly the route the name
/// describes. Most are generated from Discord's OpenAPI description; a
/// few, such as the interaction responses and the bulk position updates,
/// are written by hand because they need typed bodies or validation.
///
/// Each method returns a request that is sent when it is awaited
/// ([`Request`](crate::request::Request), or a builder from the
/// [`api`](crate::api) module when the operation has optional query
/// parameters). Path parameters and the body are arguments; optional query
/// parameters, the rate limit wait, the priority and the response headers
/// are set on the returned request before awaiting it.
///
/// `Api` only borrows the client, so it is `Copy` and free to create: call
/// [`Http::api`] for every request rather than storing it. The requests it
/// returns borrow the client, not the `Api` value, so they can be kept in a
/// variable and awaited later.
///
/// See [Helpers and endpoints](Http#helpers-and-endpoints) for when to use
/// a helper instead.
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http) -> Result<(), rda_http::error::HttpError> {
/// use rda_http::api::CreateMessageRequest;
/// use rda_model::id::ChannelId;
///
/// let channel = ChannelId::new(80351110224678912).unwrap();
/// let message = http
///     .api()
///     .create_message(channel, CreateMessageRequest::new().content("Hello!"))
///     .await?;
///
/// // Optional query parameters are builder methods.
/// let history = http.api().list_messages(channel).limit(10).await?;
/// # let _ = (message, history);
/// # Ok(()) }
/// ```
#[derive(Clone, Copy)]
pub struct Api<'a> {
    /// The client the requests are sent with.
    pub(crate) http: &'a Http,
}

impl<'a> Api<'a> {
    /// The client this view sends its requests with.
    pub fn http(self) -> &'a Http {
        self.http
    }
}

impl fmt::Debug for Api<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Api").field(self.http).finish()
    }
}

impl Http {
    /// Every Discord REST operation, one method each: see [`Api`].
    ///
    /// The view only borrows the client and costs nothing to create, so
    /// call it at each request: `http.api().get_channel(channel).await?`.
    pub fn api(&self) -> Api<'_> {
        Api { http: self }
    }

    /// The clock the client was built with: what it waits on for rate
    /// limits, and the time helpers use for request fields such as the
    /// end of a timeout.
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.0.clock
    }

    /// Whether messages with accessibility problems are refused; see
    /// [`HttpBuilder::strict_accessibility`].
    pub fn strict_accessibility(&self) -> bool {
        self.0.strict_accessibility
    }

    /// Whether new channel messages get a random nonce; see
    /// [`HttpBuilder::message_nonces`].
    pub fn message_nonces(&self) -> bool {
        self.0.message_nonces
    }

    /// Not part of the public API: the changes to roles and permissions this
    /// client made in the last seconds, which a cache may not know yet.
    #[doc(hidden)]
    pub fn __own_changes(&self) -> Vec<crate::__private::OwnChange> {
        self.0.own_changes.recent(self.0.clock.mono())
    }

    /// Reports this client's REST metrics to `sink` (see
    /// [`HttpBuilder::metrics`]) if it has no sink yet; returns whether
    /// `sink` is now the client's. A sink, once set, stays for the life of
    /// the client and every clone of it.
    ///
    /// A bot client calls this with its own registry when it starts, so
    /// the REST client given to it reports to the bot's `/metrics`
    /// endpoint unless it was built with a sink of its own.
    pub fn attach_metrics(&self, sink: Arc<dyn MetricsSink>) -> bool {
        self.0.metrics.attach(sink)
    }

    /// Reports a use of an endpoint or request field Discord announced to
    /// remove; the generated code of deprecated items calls it. The first
    /// use of each item on this client (or a clone of it) logs a warning
    /// with the dates and the replacement; every use is counted in
    /// `deprecated_usage_total{item}`. Returns whether it warned.
    // Called only by generated code, which has no call while
    // `deprecations.toml` is empty.
    #[allow(dead_code)]
    pub(crate) fn deprecated_use(&self, item: &crate::deprecation::Deprecated) -> bool {
        self.0.metrics.deprecated(item.item);
        let first = self.0.deprecations.first_use(item.item);
        if first {
            tracing::warn!(
                item = item.item,
                since = item.since,
                removal = item.removal,
                replacement = item.replacement,
                link = item.link,
                "{}",
                item.warning()
            );
        }
        first
    }

    /// The `Date` header of the latest response that came straight from
    /// Discord, with when it arrived; `None` before the first one.
    /// Responses through a [REST proxy](crate::proxy) are left out, since
    /// the proxy's clock may answer them.
    ///
    /// The clock skew tracking of the `rda` crate uses it to cross-check
    /// its estimate; see [`ServerDate`] for what it can tell.
    pub fn server_date(&self) -> Option<ServerDate> {
        self.0.lock().server_date
    }

    /// The dry-run settings, if the client runs a
    /// [dry run](crate::dry_run).
    pub fn dry_run(&self) -> Option<DryRun> {
        self.0.dry_run
    }

    /// This client's share of Discord's global rate limit, in requests per
    /// second: the [global limit](HttpBuilder::global_limit) (50 by
    /// default) divided by the number of processes it is
    /// [split](HttpBuilder::global_limit_split) between, at least 1. Code
    /// that paces its own work to the REST budget, such as the job
    /// workers catching up after an outage, reads it from here.
    pub fn global_limit(&self) -> u32 {
        self.0.global_share
    }

    /// Counts a fetched page of the list at `route` (a route template).
    pub(crate) fn count_page(&self, route: &'static str) {
        self.0.metrics.page(route);
    }

    /// The sink the client reports its metrics to, if it has one. Code
    /// that holds the REST client (handlers, jobs) can report its own
    /// metrics to the same place.
    pub fn metrics(&self) -> Option<&Arc<dyn MetricsSink>> {
        self.0.metrics.sink()
    }

    /// How many invalid requests (401, 403 and 429 responses, except
    /// 429s of a shared limit) this client received in the last ten
    /// minutes: the value of the
    /// [`REST_INVALID_REQUESTS_WINDOW`](rda_base::metrics::REST_INVALID_REQUESTS_WINDOW)
    /// metric. Discord bans an IP address that reaches 10,000.
    // discord: topics/rate-limits.mdx, "Invalid Request Limit".
    pub fn invalid_requests(&self) -> u32 {
        let now = self.0.clock.mono();
        self.0.lock().invalid.count(now)
    }

    /// A handle that does not keep the client alive; see [`WeakHttp`].
    pub fn downgrade(&self) -> WeakHttp {
        WeakHttp(Arc::downgrade(&self.0))
    }

    /// A client authorized with the bot `token`, with the default settings,
    /// on the default runtime and clock: the one-line way to use the REST
    /// API from a script, a CI job or a web backend.
    ///
    /// Use [`builder`](Self::builder) to change a setting (base URL, REST
    /// proxy, metrics, dry run) or to run the rate limiter on a runtime of
    /// your own; [`HttpBuilder::build_default`] is the same as this
    /// function but returns the error instead of panicking.
    ///
    /// The client's rate limiter runs as a background task on the current
    /// tokio runtime (on `wasm32`, the JavaScript event loop) until the
    /// client and all of its clones are dropped. A bot client
    /// (`rda::Client`) makes its own `Http`; this one is for using the REST
    /// API on its own.
    ///
    /// # Panics
    ///
    /// On native targets, when called outside a tokio runtime. Also when
    /// the HTTP transport cannot be created, which only happens when the
    /// TLS backend fails to initialize (for example no usable root
    /// certificates).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_http::api::CreateMessageRequest;
    /// use rda_http::client::Http;
    /// use rda_model::id::ChannelId;
    /// use rda_model::secret::Token;
    ///
    /// let http = Http::new(Token::from_env()?);
    /// let channel = ChannelId::new(80351110224678912).unwrap();
    /// http.api()
    ///     .create_message(channel, CreateMessageRequest::new().content("Deploy finished"))
    ///     .await?;
    /// # Ok(()) }
    /// ```
    #[cfg(any(not(target_arch = "wasm32"), feature = "fetch"))]
    #[cfg_attr(docsrs, doc(cfg(any(not(target_arch = "wasm32"), feature = "fetch"))))]
    pub fn new(token: Token) -> Self {
        match Self::builder(token).build_default() {
            Ok(http) => http,
            Err(error) => panic!(
                "the REST client could not be created ({error}); use \
                 `Http::builder(token).build_default()` to handle the error"
            ),
        }
    }

    /// Starts building a client authorized with the bot `token`.
    pub fn builder(token: Token) -> HttpBuilder {
        Self::builder_with(Some(token))
    }

    /// A builder for a client with or without a bot token. Without one the
    /// client sends no `Authorization` header; only routes that carry their
    /// own credentials in the path (webhook and interaction tokens) work.
    pub(crate) fn builder_with(token: Option<Token>) -> HttpBuilder {
        HttpBuilder {
            token,
            base_url: DEFAULT_BASE_URL.to_owned(),
            global_per_second: DEFAULT_GLOBAL_PER_SECOND,
            global_split: 1,
            transport: None,
            user_agent_suffix: None,
            invalid_request_limit: INVALID_REQUEST_LIMIT,
            coalesce_gets: true,
            strict_accessibility: false,
            message_nonces: true,
            rest_proxy: None,
            metrics: None,
            dry_run: None,
            circuit_breakers: true,
            timeouts: Timeouts {
                request: None,
                upload: None,
            },
            #[cfg(not(target_arch = "wasm32"))]
            network_proxy: None,
        }
    }

    /// Sends a request on `route` with an optional `body`, waiting at most
    /// `max_wait` for the rate limit.
    ///
    /// # Errors
    ///
    /// Returns an [`HttpError`]: rate limited past `max_wait` or after the last
    /// attempt, a Cloudflare ban, a transport failure, or an error status from
    /// Discord. A route whose [circuit breaker](crate::circuit) is open fails
    /// with [`HttpError::CircuitOpen`] without being sent; a message send,
    /// edit or own reaction does so only after waiting up to
    /// `min(max_wait, 30 s)` for the breakers to close while the bot is
    /// [gateway-only](crate::circuit#gateway-only-mode), or at once when
    /// 1,000 such requests already wait.
    pub async fn request(
        &self,
        route: &Route,
        body: Option<Body>,
        max_wait: Duration,
    ) -> Result<RawResponse, HttpError> {
        self.execute(
            route,
            "",
            body,
            ExtraHeaders::default(),
            Priority::of(route),
            max_wait,
            &mut RateLimitStats::default(),
        )
        .await
    }

    /// A request on `path` for an endpoint RDA has no method for yet, sent
    /// when awaited: the escape hatch for a Discord feature newer than this
    /// version.
    ///
    /// `path` is the part after the API base, without a query string:
    /// `/applications/@me` or `/channels/80351110224678912/new-feature`.
    /// Encode path segments yourself (an emoji in a reaction path as
    /// `%F0%9F%91%8D`). Add the query with
    /// [`query`](crate::request::Request::query), a JSON body with
    /// [`json`](crate::request::Request::json) (or any body with
    /// [`body`](crate::request::Request::body)), headers with
    /// [`header`](crate::request::Request::header) and an audit log
    /// reason with [`reason`](crate::request::Request::reason).
    ///
    /// The request goes through everything a generated endpoint goes
    /// through: the rate limiter, retries, the brakes, circuit breakers,
    /// dry runs, metrics and redaction. A path of an operation RDA knows
    /// is mapped to that operation's route ([`Route::recognize`]), so it
    /// shares the operation's rate-limit bucket and is logged under its
    /// template. Any other path gets a fallback route keyed by its
    /// top-level resource and major parameter (the channel, guild or
    /// webhook in the path); its bucket is learned from Discord's response
    /// like any route's.
    ///
    /// The answer is a [`RawResponse`]: the status, headers and body, read
    /// as a model with [`model`](RawResponse::model), as any
    /// deserializable type with [`json`](RawResponse::json), or as bytes.
    /// [`with_headers`](crate::request::Request::with_headers) is not
    /// needed, the headers are already in it.
    ///
    /// # Errors
    ///
    /// Awaiting the request fails with [`HttpError::InvalidRequest`]
    /// without sending anything when `path` does not start with `/`, has
    /// empty, `.` or `..` segments, contains `?`, `#`, a backslash, an
    /// encoded `/`, `\` or `.`, a malformed percent-escape or a character
    /// that is not visible ASCII. Otherwise it fails like any request; an
    /// error status from Discord is [`HttpError::Status`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(http: rda_http::client::Http) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_http::route::Method;
    ///
    /// let response = http
    ///     .raw(Method::Get, "/channels/80351110224678912/messages")
    ///     .query("limit", 5)
    ///     .await?;
    /// let messages: Vec<serde_json::Value> = response.json()?;
    ///
    /// http.raw(Method::Post, "/channels/80351110224678912/new-feature")
    ///     .json(&serde_json::json!({ "enabled": true }))
    ///     .reason("Turned on by the dashboard")
    ///     .await?;
    /// # let _ = messages; Ok(()) }
    /// ```
    pub fn raw(&self, method: Method, path: &str) -> crate::request::Request<'_, RawResponse> {
        match Route::raw(method, path) {
            Ok(route) => crate::request::Request::new(self, route),
            Err(message) => {
                let route = Route::new(
                    method,
                    "/{invalid}",
                    Major::None,
                    RouteKind::Standard,
                    String::new(),
                );
                crate::request::Request::new(self, route).refuse(message)
            }
        }
    }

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

    /// The tokens whose requests the program answers itself.
    pub(crate) fn local_tokens(&self) -> &crate::local::LocalTokens {
        &self.0.local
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
    async fn send(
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

    /// The DM channels this client remembers, so that writing to the same
    /// user again does not open the DM again; see
    /// [`DmChannels`](crate::dm::DmChannels). Clones share them.
    pub fn dm_channels(&self) -> &crate::dm::DmChannels {
        &self.0.dm_channels
    }

    /// How close the client is to Discord's invalid request limit.
    pub fn brake_level(&self) -> BrakeLevel {
        let now = self.0.clock.mono();
        self.0.lock().invalid.level(now)
    }

    /// The state of the [circuit breaker](crate::circuit) of `class`;
    /// always [`CircuitState::Closed`] for a client built without circuit
    /// breakers.
    ///
    /// An open breaker whose wait is over reads as
    /// [`CircuitState::HalfOpen`]: the next request is its probe.
    pub fn circuit_state(&self, class: CircuitClass) -> CircuitState {
        let now = self.0.clock.mono();
        self.0
            .lock()
            .breakers
            .as_ref()
            .map_or(CircuitState::Closed, |breakers| {
                breakers.get(class).state(now)
            })
    }

    /// Whether REST requests sent with the bot token cannot go out now: the
    /// breakers of all five route groups are open, or the breaker of the
    /// host the bot's requests go to (Discord, or the REST proxy if the
    /// client uses one). Interaction responses are still sent.
    ///
    /// A bot reports this as the `gateway_only` degraded mode: it still
    /// receives events, but its REST calls fail, except message sends,
    /// edits and own reactions, which wait up to 30 seconds for the
    /// breakers to close; see the
    /// [circuit module](crate::circuit#gateway-only-mode).
    pub fn rest_unavailable(&self) -> bool {
        let host = if self.0.proxy.is_some() {
            CircuitClass::ProxyHost
        } else {
            CircuitClass::DiscordHost
        };
        let open = |class| self.circuit_state(class) == CircuitState::Open;
        open(host) || CircuitClass::ROUTES.iter().copied().all(open)
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, Guard> {
        // Updates are single assignments; a poisoned lock holds consistent state.
        self.guard.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn record_invalid(&self) {
        let now = self.clock.mono();
        self.lock().invalid.record(now);
    }

    /// Takes a retry from the client's retry budget; whether one was left.
    fn try_retry(&self) -> bool {
        let now = self.clock.mono();
        let allowed = self.lock().budget.try_retry(now);
        if !allowed {
            tracing::debug!("the retry budget is spent; the failure is returned instead");
        }
        allowed
    }

    /// Waits until the sublimit remembered for `key` resets, if one is,
    /// without sending anything.
    ///
    /// # Errors
    ///
    /// [`HttpError::RateLimited`] when the sublimit resets later than
    /// `max_wait` from now: the request is refused at once instead of being
    /// sent into another 429.
    async fn wait_sublimit(
        &self,
        route: &Route,
        key: &SublimitKey,
        max_wait: Duration,
        stats: &mut RateLimitStats,
    ) -> Result<(), HttpError> {
        let started = self.clock.mono();
        loop {
            let now = self.clock.mono();
            let Some(remaining) = self.lock().sublimits.remaining(key, now) else {
                return Ok(());
            };
            // Earlier waits of this call count toward `max_wait`, so a
            // sublimit that keeps moving cannot hold the request longer.
            let waited = now.saturating_duration_since(started);
            if waited.saturating_add(remaining) > max_wait {
                return Err(HttpError::__rate_limited(route.to_string(), remaining));
            }
            tracing::debug!(?remaining, "waiting for a sublimit to reset");
            self.clock.sleep(remaining).await;
            stats.waited = stats.waited.saturating_add(remaining);
        }
    }

    /// Counts a 403 toward the per-guild 403 breaker.
    fn record_forbidden(&self, route: &Route) {
        let Some(guild) = forbidden_guild(route) else {
            return;
        };
        let now = self.clock.mono();
        let paused = self
            .lock()
            .forbidden
            .as_mut()
            .is_some_and(|forbidden| forbidden.record(guild.get(), now));
        if paused {
            tracing::warn!(
                guild = guild.get(),
                "a guild answered 403 Forbidden ten times within a minute; requests to it \
                 (except interaction responses) are paused for five minutes. Check the bot's \
                 permissions there"
            );
        }
    }

    /// The breakers `route` passes: its route group's and its host's;
    /// none for interaction-token routes.
    fn breakers_of(&self, route: &Route) -> Option<[CircuitClass; 2]> {
        let class = CircuitClass::of(route)?;
        let host = if self.proxied(route) {
            CircuitClass::ProxyHost
        } else {
            CircuitClass::DiscordHost
        };
        Some([host, class])
    }

    /// Lets an attempt on `route` through the circuit breakers, or fails it
    /// with [`HttpError::CircuitOpen`] without sending it.
    fn pass_breakers(&self, route: &Route) -> Result<Ticket<'_>, HttpError> {
        match self.breakers_of(route) {
            Some([host, class]) => self.pass(&[host, class], || route.to_string()),
            None => self.pass(&[], || route.to_string()),
        }
    }

    /// Like [`pass_breakers`](Self::pass_breakers), but a message send,
    /// edit or reaction refused while the bot is gateway-only waits for the
    /// breakers to let it through, up to `min(max_wait, 30 s)`, in a queue
    /// of at most [`GATEWAY_ONLY_QUEUE`] requests per client.
    ///
    /// The wait sleeps on the clock until the refusing breaker's
    /// `retry_after` (the end of its open time, or of the probe in flight)
    /// or the deadline, and wakes early when any breaker closes; each
    /// wake-up tries the breakers again, so the request may become the
    /// half-open probe itself. Dropping the future leaves the queue.
    ///
    /// # Errors
    ///
    /// [`HttpError::CircuitOpen`] at once for every other route, for a
    /// zero `max_wait`, when the bot is not gateway-only (only the route's
    /// own group is open) or when the queue is full; after the wait when
    /// the breakers still refuse at the deadline.
    async fn pass_breakers_waiting(
        &self,
        route: &Route,
        max_wait: Duration,
    ) -> Result<Ticket<'_>, HttpError> {
        let mut error = match self.pass_breakers(route) {
            Ok(ticket) => return Ok(ticket),
            Err(error) => error,
        };
        let budget = max_wait.min(GATEWAY_ONLY_MAX_WAIT);
        if budget.is_zero() || !waits_in_gateway_only(route) || !self.gateway_only(route) {
            return Err(error);
        }
        let Some(_place) = Waiting::enter(self) else {
            tracing::debug!(
                route = route.template(),
                "gateway-only: the queue of waiting messages is full; the request fails at once"
            );
            self.metrics.gateway_only_dropped("queue_full");
            return Err(error);
        };
        tracing::debug!(
            route = route.template(),
            ?budget,
            "gateway-only: the request waits for the REST circuit breakers to close"
        );
        let deadline = self.clock.mono().saturating_add(budget);
        loop {
            let HttpError::CircuitOpen { retry_after, .. } = &error else {
                return Err(error);
            };
            let now = self.clock.mono();
            if now >= deadline {
                tracing::debug!(
                    route = route.template(),
                    "gateway-only: the breakers stayed open past the request's wait; it fails"
                );
                self.metrics.gateway_only_dropped("expired");
                return Err(error);
            }
            self.wait_for_close(now.saturating_add(*retry_after).min(deadline))
                .await;
            match self.pass_breakers(route) {
                Ok(ticket) => return Ok(ticket),
                Err(refused) => error = refused,
            }
        }
    }

    /// Whether the bot is gateway-only for `route`: the breaker of the host
    /// it goes to, or the breakers of all five route groups, are not
    /// closed (open, or half-open with the next request or a probe in
    /// flight).
    fn gateway_only(&self, route: &Route) -> bool {
        let Some([host, _]) = self.breakers_of(route) else {
            return false;
        };
        let now = self.clock.mono();
        let guard = self.lock();
        let Some(breakers) = guard.breakers.as_ref() else {
            return false;
        };
        let open = |class| breakers.get(class).state(now) != CircuitState::Closed;
        open(host) || CircuitClass::ROUTES.iter().copied().all(open)
    }

    /// Sleeps until `until` or until a breaker closes, whichever is first.
    async fn wait_for_close(&self, until: Mono) {
        let (sender, mut closed) = oneshot();
        {
            let mut guard = self.lock();
            // Waiters that went away (or woke by their timer) leave a
            // sender behind; drop those so the list stays bounded.
            guard.close_waiters.retain(|waiter| !waiter.is_closed());
            guard.close_waiters.push(sender);
        }
        let mut sleep = self.clock.sleep_until(until);
        poll_fn(|cx| {
            if Pin::new(&mut closed).poll(cx).is_ready() {
                return Poll::Ready(());
            }
            Pin::new(&mut sleep).poll(cx)
        })
        .await;
    }

    /// Lets an attempt through the breakers of `classes` (at most two), or
    /// fails it with [`HttpError::CircuitOpen`] naming `route()` without
    /// sending it.
    fn pass(
        &self,
        classes: &[CircuitClass],
        route: impl Fn() -> String,
    ) -> Result<Ticket<'_>, HttpError> {
        let mut ticket = Ticket {
            inner: self,
            probes: Vec::new(),
            passed: None,
        };
        let classes: Passed = [classes.first().copied(), classes.get(1).copied()];
        if classes[0].is_none() {
            return Ok(ticket);
        }
        let now = self.clock.mono();
        let mut guard = self.lock();
        let Some(breakers) = guard.breakers.as_mut() else {
            return Ok(ticket);
        };
        for class in classes.into_iter().flatten() {
            match breakers.get_mut(class).admit(now) {
                Admit::Pass => {}
                Admit::Probe => {
                    self.metrics.circuit(class, CircuitState::HalfOpen);
                    ticket.probes.push(class);
                }
                Admit::Refuse(retry_after) => {
                    // A probe taken on the other breaker was never sent.
                    for probe in ticket.probes.drain(..) {
                        breakers.get_mut(probe).cancel_probe();
                    }
                    return Err(HttpError::CircuitOpen {
                        route: route(),
                        class,
                        retry_after,
                    });
                }
            }
        }
        drop(guard);
        ticket.passed = Some(classes);
        Ok(ticket)
    }

    /// Records an attempt's outcome on the breakers it passed.
    fn record_breakers(&self, classes: Passed, probes: &[CircuitClass], failed: bool) {
        let now = self.clock.mono();
        let mut guard = self.lock();
        let Guard {
            breakers,
            close_waiters,
            ..
        } = &mut *guard;
        let Some(breakers) = breakers.as_mut() else {
            return;
        };
        for class in classes.into_iter().flatten() {
            let breaker = breakers.get_mut(class);
            let before = breaker.state(now);
            breaker.record(now, failed, probes.contains(&class));
            let after = breaker.state(now);
            if after != before {
                match after {
                    CircuitState::Open if class == CircuitClass::CdnHost => tracing::warn!(
                        class = class.as_str(),
                        "CDN circuit breaker opened: downloads from Discord's CDN are failing; \
                         they fail fast until a probe succeeds (API requests are not affected)"
                    ),
                    CircuitState::Open => tracing::warn!(
                        class = class.as_str(),
                        "REST circuit breaker opened: requests are failing on Discord's side; \
                         they fail fast until a probe succeeds"
                    ),
                    CircuitState::Closed => tracing::info!(
                        class = class.as_str(),
                        "REST circuit breaker closed: requests work again"
                    ),
                    _ => {}
                }
                self.metrics.circuit(class, after);
                if after == CircuitState::Closed {
                    // Requests waiting in gateway-only mode try again.
                    for waiter in close_waiters.drain(..) {
                        let _ = waiter.send(());
                    }
                }
            }
        }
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

    /// Near the invalid request limit, holds a `Background` request until
    /// its turn, so background work goes at half the global limit's rate.
    ///
    /// Only at [`BrakeLevel::Warning`] and only for `Background` requests
    /// counted against the global limit: every other priority and level
    /// passes at once, so replies to users are never held here. Each
    /// request reserves the next free turn, one
    /// [`background_spacing`](Inner::background_spacing) after the previous
    /// one, and sleeps on the clock until then; a request dropped while it
    /// waits leaves its turn unused. [`admit`](Self::admit) runs after the
    /// wait, so a brake reached meanwhile still stops the request.
    ///
    /// # Errors
    ///
    /// [`HttpError::RateLimited`] when the turn comes later than `max_wait`
    /// from now; no turn is reserved then.
    async fn pace_background(
        &self,
        route: &Route,
        priority: Priority,
        max_wait: Duration,
        stats: &mut RateLimitStats,
    ) -> Result<(), HttpError> {
        if priority != Priority::Background || route.kind() != RouteKind::Standard {
            return Ok(());
        }
        let now = self.clock.mono();
        let turn = {
            let mut guard = self.lock();
            if guard.invalid.level(now) != BrakeLevel::Warning {
                return Ok(());
            }
            let turn = guard.background_next.max(now);
            let wait = turn.saturating_duration_since(now);
            if wait > max_wait {
                return Err(HttpError::__rate_limited(route.to_string(), wait));
            }
            guard.background_next = turn + self.background_spacing;
            turn
        };
        if turn > now {
            tracing::debug!(
                wait = ?turn.saturating_duration_since(now),
                "pacing a background request near the invalid request limit"
            );
            self.clock.sleep_until(turn).await;
            stats.waited = stats
                .waited
                .saturating_add(turn.saturating_duration_since(now));
        }
        Ok(())
    }

    /// Why a request must not be sent now, if there is a reason (see
    /// [`admit`](Self::admit)).
    fn refusal(&self, route: &Route, priority: Priority) -> Option<HttpError> {
        let now = self.clock.mono();
        let mut guard = self.lock();
        // Near the limit, bulk work stops first; at the brake, everything
        // but interaction responses stops.
        let refused = match guard.invalid.level(now) {
            BrakeLevel::Brake => route.kind() != RouteKind::Interaction,
            BrakeLevel::Warning => priority == Priority::Bulk,
            _ => false,
        };
        if refused {
            return Some(HttpError::InvalidRequestBrake {
                route: route.to_string(),
                count: guard.invalid.count(now),
            });
        }
        if route.kind() != RouteKind::Interaction && now < guard.banned_until {
            return Some(HttpError::CloudflareBan {
                route: route.to_string(),
                retry_after: guard.banned_until - now,
            });
        }
        if let Some(guild) = forbidden_guild(route)
            && let Some(retry_after) = guard
                .forbidden
                .as_mut()
                .and_then(|forbidden| forbidden.paused(guild.get(), now))
        {
            return Some(HttpError::GuildForbidden {
                route: route.to_string(),
                guild_id: guild,
                retry_after,
            });
        }
        (matches!(guard.auth, Auth::Invalid) && route.kind() == RouteKind::Standard).then(|| {
            HttpError::Unauthorized {
                route: route.to_string(),
            }
        })
    }

    /// Fails requests that must not be sent: all of them once the token is
    /// invalid, and non-interaction ones under the brake or a Cloudflare
    /// ban. Holds requests while a 401 is verified.
    async fn admit(&self, route: &Route, priority: Priority) -> Result<(), HttpError> {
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
    fn proxied(&self, route: &Route) -> bool {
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

    fn build(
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
    fn timeout(&self, body: Option<&Body>, headers: &ExtraHeaders) -> RequestTimeout {
        self.time_for(body.is_some_and(Body::is_upload), headers.timeout)
    }

    /// How long an attempt may take that has a time of its own when it was
    /// `given` one; `upload` for one that moves a lot of data.
    fn time_for(&self, upload: bool, given: Option<Duration>) -> RequestTimeout {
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

/// The guild the per-guild 403 breaker counts `route` toward: routes whose
/// major parameter is a guild, except interaction responses.
fn forbidden_guild(route: &Route) -> Option<rda_model::id::GuildId> {
    match route.major() {
        Major::Guild(id) if route.kind() != RouteKind::Interaction => {
            rda_model::id::GuildId::new(id)
        }
        _ => None,
    }
}

/// The circuit breakers one attempt passed. Settle it with the attempt's
/// outcome; dropped unsettled (the attempt failed before it was sent, or
/// the caller went away), it gives back any probe it took so that the next
/// request probes instead.
struct Ticket<'a> {
    inner: &'a Inner,
    /// The breakers whose half-open probe this attempt is.
    probes: Vec<CircuitClass>,
    /// The breakers passed; `None` when none guard the route, or once
    /// settled.
    passed: Option<Passed>,
}

/// A request's place in the gateway-only queue; leaving it (also by
/// dropping the request's future) frees the place.
struct Waiting<'a>(&'a Inner);

impl<'a> Waiting<'a> {
    /// Takes a place, or `None` when [`GATEWAY_ONLY_QUEUE`] requests
    /// already wait.
    fn enter(inner: &'a Inner) -> Option<Self> {
        let mut guard = inner.lock();
        if guard.gateway_only_waiting >= GATEWAY_ONLY_QUEUE {
            return None;
        }
        guard.gateway_only_waiting += 1;
        inner
            .metrics
            .gateway_only_queued(guard.gateway_only_waiting);
        Some(Self(inner))
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut guard = self.0.lock();
        guard.gateway_only_waiting = guard.gateway_only_waiting.saturating_sub(1);
        self.0
            .metrics
            .gateway_only_queued(guard.gateway_only_waiting);
    }
}

/// The breakers one attempt passes: one or two.
type Passed = [Option<CircuitClass>; 2];

impl Ticket<'_> {
    /// Records the outcome: `failed` when Discord failed (a `5xx`, or no
    /// response at all).
    fn settle(mut self, failed: bool) {
        if let Some(classes) = self.passed.take() {
            self.inner.record_breakers(classes, &self.probes, failed);
        }
        self.probes.clear();
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        if self.probes.is_empty() {
            return;
        }
        let mut guard = self.inner.lock();
        if let Some(breakers) = guard.breakers.as_mut() {
            for class in self.probes.drain(..) {
                breakers.get_mut(class).cancel_probe();
            }
        }
    }
}

/// Reads an answer the REST proxy made itself (marked with
/// [`PROXY_HEADER`]); `None` for a response forwarded from Discord.
fn proxy_outcome(route: &Route, response: &http::Response<Bytes>) -> Option<ProxyOutcome> {
    let header = |name| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
    };
    let refusal = header(PROXY_HEADER)?;
    let status = response.status().as_u16();
    let route = route.to_string();
    Some(match ProxyRefusal::parse(refusal) {
        Some(ProxyRefusal::RateLimited) => ProxyOutcome::Fail(HttpError::__rate_limited(
            route,
            header(RETRY_AFTER.as_str())
                .and_then(crate::ratelimit::seconds)
                .unwrap_or(Duration::from_secs(1)),
        )),
        Some(ProxyRefusal::Brake) => ProxyOutcome::Fail(HttpError::InvalidRequestBrake {
            route,
            count: header(INVALID_REQUESTS_HEADER)
                .and_then(|count| count.trim().parse().ok())
                .unwrap_or(0),
        }),
        Some(ProxyRefusal::Upstream) if status == 502 => {
            ProxyOutcome::Upstream(TransportErrorKind::Connect)
        }
        Some(ProxyRefusal::Upstream) => ProxyOutcome::Upstream(TransportErrorKind::Timeout),
        Some(refusal) => ProxyOutcome::Fail(HttpError::Proxy {
            route,
            refusal,
            status,
        }),
        // A newer proxy's refusal this client does not know.
        None => ProxyOutcome::Fail(HttpError::Proxy {
            route,
            refusal: ProxyRefusal::Unavailable,
            status,
        }),
    })
}

impl fmt::Debug for Http {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Http")
            .field("base_url", &self.0.base_url)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_accessibility_with_a_condition_matches_the_plain_setter() {
        assert!(
            Http::builder_with(None)
                .strict_accessibility_if(true)
                .strict_accessibility
        );
        assert!(
            !Http::builder_with(None)
                .strict_accessibility()
                .strict_accessibility_if(false)
                .strict_accessibility
        );
    }

    #[test]
    fn a_split_global_limit_is_the_share_of_one_process() {
        let share = |builder: HttpBuilder| builder.global_share();
        assert_eq!(share(Http::builder_with(None)), DEFAULT_GLOBAL_PER_SECOND);
        assert_eq!(share(Http::builder_with(None).global_limit_split(0)), 50);
        assert_eq!(share(Http::builder_with(None).global_limit_split(4)), 12);
        // Either order; never below one request per second.
        assert_eq!(
            share(
                Http::builder_with(None)
                    .global_limit_split(3)
                    .global_limit(1200)
            ),
            400
        );
        assert_eq!(
            share(
                Http::builder_with(None)
                    .global_limit(50)
                    .global_limit_split(64)
            ),
            1
        );
    }
}
