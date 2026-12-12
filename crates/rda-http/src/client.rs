//! [`Http`]: the bot's REST client.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{AUTHORIZATION, CONTENT_TYPE, HeaderValue, USER_AGENT};
use rda_base::rt::{Runtime, TaskHandle};
use rda_base::time::Clock;
use rda_model::json::{FromJson, JsonError};
use rda_model::secret::Token;

use crate::error::{DiscordError, HttpError};
use crate::ratelimit::{
    AcquireError, DEFAULT_GLOBAL_PER_SECOND, RateLimitHeaders, RateLimiter, TooManyKind,
    classify_429,
};
use crate::route::{Route, RouteKind};
use crate::transport::{Transport, TransportError, TransportErrorKind};

/// The Discord API version this client speaks.
pub const API_VERSION: u8 = 10;

/// The default base URL: Discord's API, version [`API_VERSION`].
// discord: discord-api-docs reference.mdx (API Versioning, Base URL)
pub const DEFAULT_BASE_URL: &str = "https://discord.com/api/v10";

/// How many times a request is sent at most, the first attempt included.
const MAX_ATTEMPTS: u32 = 3;

/// The first retry backoff; it doubles with each further retry.
const BASE_BACKOFF: Duration = Duration::from_millis(500);

/// A request body with its content type.
#[derive(Clone, Debug)]
pub struct Body {
    /// The bytes sent.
    pub bytes: Bytes,
    /// The `Content-Type` header value.
    pub content_type: &'static str,
}

impl Body {
    /// A JSON body.
    pub fn json(bytes: impl Into<Bytes>) -> Self {
        Self {
            bytes: bytes.into(),
            content_type: "application/json",
        }
    }
}

/// A successful response, parsed only when asked.
#[derive(Clone, Debug)]
pub struct RawResponse {
    status: u16,
    headers: http::HeaderMap,
    body: Bytes,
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

    /// Parses the body as `T`.
    ///
    /// # Errors
    ///
    /// Returns a [`JsonError`] when the body does not match `T`; the raw body
    /// stays available through [`bytes`](Self::bytes).
    pub fn model<T: FromJson>(&self) -> Result<T, JsonError> {
        T::from_json(&mut self.body.to_vec())
    }
}

/// Builds an [`Http`] client.
#[must_use = "call `build` to create the client"]
pub struct HttpBuilder {
    token: Token,
    base_url: String,
    global_per_second: u32,
    transport: Option<Arc<dyn Transport>>,
    user_agent_suffix: Option<String>,
}

impl HttpBuilder {
    /// Sends requests to `url` instead of Discord, for example a REST proxy.
    /// Give it without a trailing slash, including the API version path.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into().trim_end_matches('/').to_owned();
        self
    }

    /// The global limit in requests per second (50 unless Discord raised it
    /// for the bot).
    pub fn global_limit(mut self, per_second: u32) -> Self {
        self.global_per_second = per_second;
        self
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
        let mut authorization =
            HeaderValue::from_str(&format!("Bot {}", self.token.expose_secret()))
                .map_err(invalid)?;
        authorization.set_sensitive(true);
        let (limiter, task) =
            RateLimiter::spawn(runtime, Arc::clone(&clock), self.global_per_second);
        let inner = Inner {
            base_url: self.base_url,
            authorization,
            user_agent,
            transport,
            limiter,
            clock,
        };
        Ok((Http(Arc::new(inner)), task))
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn default_transport() -> Result<Arc<dyn Transport>, TransportError> {
    let transport =
        crate::transport::ReqwestTransport::new(&crate::transport::TransportConfig::default())?;
    Ok(Arc::new(transport))
}

#[cfg(target_arch = "wasm32")]
fn default_transport() -> Result<Arc<dyn Transport>, TransportError> {
    Err(TransportError::new(
        TransportErrorKind::Other,
        Some("no default transport on wasm32 yet; pass one with `transport`".into()),
    ))
}

struct Inner {
    base_url: String,
    authorization: HeaderValue,
    user_agent: HeaderValue,
    transport: Arc<dyn Transport>,
    limiter: RateLimiter,
    clock: Arc<dyn Clock>,
}

/// The bot's REST client: authorization, rate limits and retries for every
/// request.
///
/// Cloning is cheap and shares the connection pool and the rate limiter.
///
/// - Every request waits for a permit from the rate limiter, up to its
///   `max_wait`.
/// - A 429 is reported to the limiter and the request is tried again, at most
///   three attempts in all; a Cloudflare ban fails at once.
/// - Network errors and 5xx responses are retried only for idempotent methods
///   (`GET`, `PUT`, `DELETE`), with jittered exponential backoff.
#[derive(Clone)]
pub struct Http(Arc<Inner>);

impl Http {
    /// Starts building a client authorized with the bot `token`.
    pub fn builder(token: Token) -> HttpBuilder {
        HttpBuilder {
            token,
            base_url: DEFAULT_BASE_URL.to_owned(),
            global_per_second: DEFAULT_GLOBAL_PER_SECOND,
            transport: None,
            user_agent_suffix: None,
        }
    }

    /// Sends a request on `route` with an optional `body`, waiting at most
    /// `max_wait` for the rate limit.
    ///
    /// # Errors
    ///
    /// Returns an [`HttpError`]: rate limited past `max_wait` or after the last
    /// attempt, a Cloudflare ban, a transport failure, or an error status from
    /// Discord.
    pub async fn request(
        &self,
        route: &Route,
        body: Option<Body>,
        max_wait: Duration,
    ) -> Result<RawResponse, HttpError> {
        let inner = &*self.0;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let permit =
                inner
                    .limiter
                    .acquire(route, max_wait)
                    .await
                    .map_err(|error| match error {
                        AcquireError::RateLimited { retry_after } => HttpError::RateLimited {
                            route: route.to_string(),
                            retry_after,
                        },
                        _ => HttpError::RateLimiterUnavailable,
                    })?;
            let request = inner.build(route, body.as_ref())?;
            let response = match inner.transport.send(request).await {
                Ok(response) => response,
                Err(source) => {
                    drop(permit);
                    if attempt < MAX_ATTEMPTS && route.method().is_idempotent() {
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
            let headers = RateLimitHeaders::parse(lookup);
            let status = parts.status.as_u16();
            if status == 429 {
                let too_many = classify_429(lookup, &bytes);
                permit.complete(headers, Some(too_many));
                if too_many.kind == TooManyKind::Cloudflare {
                    return Err(HttpError::CloudflareBan {
                        retry_after: too_many.retry_after,
                    });
                }
                if attempt < MAX_ATTEMPTS {
                    continue;
                }
                return Err(HttpError::RateLimited {
                    route: route.to_string(),
                    retry_after: too_many.retry_after,
                });
            }
            permit.complete(headers, None);
            if parts.status.is_success() {
                return Ok(RawResponse {
                    status,
                    headers: parts.headers,
                    body: bytes,
                });
            }
            if status >= 500 && attempt < MAX_ATTEMPTS && route.method().is_idempotent() {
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
    fn build(&self, route: &Route, body: Option<&Body>) -> Result<http::Request<Bytes>, HttpError> {
        let url = format!("{}{}", self.base_url, route.path());
        let mut request = http::Request::builder()
            .method(route.method().as_str())
            .uri(url)
            .header(USER_AGENT, self.user_agent.clone());
        if route.kind() == RouteKind::Standard {
            request = request.header(AUTHORIZATION, self.authorization.clone());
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

    /// Waits a random time up to `BASE_BACKOFF * 2^(attempt - 1)` (full jitter).
    async fn backoff(&self, attempt: u32) {
        let ceiling = BASE_BACKOFF.saturating_mul(1 << (attempt - 1).min(10));
        let millis = u64::try_from(ceiling.as_millis()).unwrap_or(u64::MAX);
        self.clock
            .sleep(Duration::from_millis(fastrand::u64(..=millis)))
            .await;
    }
}

impl fmt::Debug for Http {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Http")
            .field("base_url", &self.0.base_url)
            .finish_non_exhaustive()
    }
}
