//! The settings of a client.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use http::header::HeaderValue;
use rda_base::metrics::MetricsSink;
use rda_base::rt::{Runtime, TaskHandle};
use rda_base::time::{Clock, Mono};
use rda_model::secret::Token;

#[cfg(not(target_arch = "wasm32"))]
use super::proxy_transport;
use super::{Auth, DEFAULT_BASE_URL, Guard, Http, Inner, ProxyTarget, background_spacing};
use crate::circuit::Breakers;
use crate::coalesce::Flights;
use crate::dry_run::DryRun;
use crate::observe::RestMetrics;
use crate::proxy::RestProxy;
use crate::ratelimit::{
    DEFAULT_GLOBAL_PER_SECOND, ForbiddenGuilds, INVALID_REQUEST_LIMIT, InvalidRequests,
    RateLimiter, Sublimits,
};
use crate::retry_budget::RetryBudget;
#[cfg(not(target_arch = "wasm32"))]
use crate::transport::NetworkProxy;
use crate::transport::{Transport, TransportError, TransportErrorKind};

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
    pub(super) strict_accessibility: bool,
    message_nonces: bool,
    rest_proxy: Option<RestProxy>,
    metrics: Option<Arc<dyn MetricsSink>>,
    dry_run: Option<DryRun>,
    circuit_breakers: bool,
    timeouts: Timeouts,
    #[cfg(not(target_arch = "wasm32"))]
    network_proxy: Option<NetworkProxy>,
}

/// How long one attempt may take.
#[derive(Clone, Copy)]
pub(super) struct Timeouts {
    /// `None` leaves it to the transport.
    pub(super) request: Option<Duration>,
    /// `None` for the default, or the transport's limit if longer.
    pub(super) upload: Option<Duration>,
}

impl Http {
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
    ///
    /// [`HttpError::Transport`]: super::HttpError::Transport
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

    /// Reaches Discord through the outbound proxy `proxy` (HTTP or SOCKS5),
    /// for networks that allow no direct connections. The default is the proxy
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

    /// Sends requests also while Discord keeps failing them, without the
    /// [circuit breakers](crate::circuit). Do it only when something else
    /// guards the client, for example in a test that scripts long runs of
    /// server errors.
    ///
    /// By default, when half of a group of routes' requests fail on Discord's
    /// side (`5xx`, timeouts, connection errors) over 30 seconds, further
    /// requests of the group fail at once with [`HttpError::CircuitOpen`]
    /// instead of waiting for the same failure, until a probe request succeeds.
    ///
    /// This also turns off the per-guild 403 breaker: a guild that answers
    /// `403 Forbidden` ten times within a minute gets no requests but
    /// interaction responses for five minutes ([`HttpError::GuildForbidden`]),
    /// because every 403 counts toward Discord's invalid request limit.
    ///
    /// [`HttpError::CircuitOpen`]: super::HttpError::CircuitOpen
    /// [`HttpError::GuildForbidden`]: super::HttpError::GuildForbidden
    pub fn without_circuit_breakers(self) -> Self {
        self.without_circuit_breakers_if(true)
    }

    /// Turns the circuit breakers off like
    /// [`without_circuit_breakers`](Self::without_circuit_breakers) if
    /// `condition` is true and leaves them on (the default) if it is false.
    pub fn without_circuit_breakers_if(mut self, condition: bool) -> Self {
        self.circuit_breakers = !condition;
        self
    }

    /// Runs the client as a [dry run](crate::dry_run): reads are sent,
    /// changing requests fail with [`HttpError::DryRun`] without being
    /// sent (interaction responses are sent unless `dry_run` blocks them
    /// too). Off by default.
    ///
    /// [`HttpError::DryRun`]: super::HttpError::DryRun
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
    ///
    /// [`HttpError::Proxy`]: super::HttpError::Proxy
    /// [`HttpError::RateLimited`]: super::HttpError::RateLimited
    /// [`HttpError::InvalidRequestBrake`]: super::HttpError::InvalidRequestBrake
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

    /// Leaves new channel messages without a
    /// [`nonce`](crate::builders::Reply::nonce) unless they have one of their
    /// own: for a bot where another program relies on it.
    ///
    /// By default RDA's message helpers give each a random one. With a nonce a
    /// message can be sent again after a network error or a server error of
    /// Discord: when the first try had arrived after all, Discord does not post
    /// it twice. Without one the message is lost, or at least the helper returns
    /// the error.
    ///
    /// The nonce is part of the message that Discord returns and sends to bots;
    /// people do not see it. On wasm32, which has no source of random numbers of
    /// its own, no nonce is made.
    pub fn without_message_nonces(self) -> Self {
        self.without_message_nonces_if(true)
    }

    /// Leaves the nonce out like
    /// [`without_message_nonces`](Self::without_message_nonces) if `condition` is
    /// true and adds one (the default) if it is false.
    pub fn without_message_nonces_if(mut self, condition: bool) -> Self {
        self.message_nonces = !condition;
        self
    }

    /// Sends every `GET` request on its own, for example to measure latency.
    ///
    /// By default identical `GET` requests in flight at the same time share one
    /// request to Discord. Two are identical when they have the same real path,
    /// query string and kind of credentials ([`RouteKind`]). While the first is
    /// in flight, later ones send nothing and receive a copy of its outcome: the
    /// same response, or the same error. A request that starts after the first
    /// one finished is sent anew; nothing is cached.
    ///
    /// [`RouteKind`]: super::RouteKind
    pub fn without_shared_gets(self) -> Self {
        self.without_shared_gets_if(true)
    }

    /// Sends every `GET` on its own like
    /// [`without_shared_gets`](Self::without_shared_gets) if `condition` is true
    /// and lets identical ones share a request (the default) if it is false.
    pub fn without_shared_gets_if(mut self, condition: bool) -> Self {
        self.coalesce_gets = !condition;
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
    pub(super) fn global_share(&self) -> u32 {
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
