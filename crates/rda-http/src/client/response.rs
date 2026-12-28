//! What a request answers.

use std::fmt;
use std::sync::Arc;

use bytes::Bytes;
use rda_base::metrics::MetricsSink;
use rda_model::decode::DecodeReport;
use rda_model::json::{FromJson, JsonError};

use crate::ratelimit::RateLimitStats;

/// A successful response, parsed only when asked.
///
/// Its `Debug` output shows the status, the headers and the body's length,
/// not the body, which may hold credentials (a token or a webhook URL).
#[derive(Clone)]
pub struct RawResponse {
    pub(super) status: u16,
    pub(super) headers: http::HeaderMap,
    pub(super) body: Bytes,
    pub(super) rate_limit: RateLimitStats,
    /// The client's metrics sink, for what parsing the body tolerated.
    pub(super) metrics: Option<Arc<dyn MetricsSink>>,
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
    /// counted in the client's [metrics sink](super::HttpBuilder::metrics), under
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
    /// [raw request](super::Http::raw) to an endpoint RDA has no model for.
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
