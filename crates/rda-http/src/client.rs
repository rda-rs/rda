//! [`Http`]: the bot's REST client.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use http::header::HeaderValue;
use rda_base::metrics::MetricsSink;
use rda_base::time::{Clock, Mono};

use crate::circuit::{Breakers, CircuitClass, CircuitState};
use crate::coalesce::Flights;
use crate::dry_run::DryRun;
use crate::error::HttpError;
use crate::observe::RestMetrics;
use crate::ratelimit::{
    BrakeLevel, ForbiddenGuilds, InvalidRequests, RateLimitStats, RateLimiter, Sublimits,
};
use crate::retry_budget::RetryBudget;
use crate::route::{Major, Method, Route, RouteKind};
use crate::sync::Sender;
use crate::transport::Transport;

mod body;
mod breakers;
mod builder;
mod date;
mod download;
mod priority;
mod proxy;
mod response;
mod scope;
mod send;

pub use self::body::Body;
pub(crate) use self::body::{Condition, ExtraHeaders};
pub use self::builder::HttpBuilder;
use self::builder::Timeouts;
pub use self::date::ServerDate;
pub use self::priority::Priority;
#[cfg(not(target_arch = "wasm32"))]
use self::proxy::proxy_transport;
use self::proxy::{PROXY_GRACE, ProxyOutcome, ProxyTarget, proxy_outcome};
pub use self::response::{RawResponse, Response};
pub use self::scope::PriorityScope;

/// The Discord API version this client speaks.
pub const API_VERSION: u8 = 10;

/// The default base URL: Discord's API, version [`API_VERSION`].
// discord: discord-api-docs reference.mdx (API Versioning, Base URL)
pub const DEFAULT_BASE_URL: &str = "https://discord.com/api/v10";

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
///   [`HttpBuilder::without_shared_gets`]. The shared request goes with the most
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
///   ([`HttpError::GuildForbidden`]). See [`HttpBuilder::without_circuit_breakers`].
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
    /// [`HttpBuilder::without_message_nonces`].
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

    /// The tokens whose requests the program answers itself.
    pub(crate) fn local_tokens(&self) -> &crate::local::LocalTokens {
        &self.0.local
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
    use crate::ratelimit::DEFAULT_GLOBAL_PER_SECOND;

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
