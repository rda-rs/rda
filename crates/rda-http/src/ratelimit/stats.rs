//! [`RateLimitStats`]: how the rate limit affected one request.

use std::time::Duration;

/// How the rate limit affected one request, across all of its attempts.
///
/// The client absorbs rate limits on its own: it holds a request until its
/// bucket and the global limit have room, and when Discord still answers
/// `429 Too Many Requests` it waits the time Discord asked for and sends
/// the request again. A caller only sees the outcome. These numbers show
/// what happened on the way, for code that adapts its own pace to the rate
/// limit, such as a bulk job sending thousands of requests, or for logging
/// a slow request.
///
/// Read them from a successful [`Response`](crate::client::Response) or
/// [`RawResponse`](crate::client::RawResponse) with `rate_limit()`, or for
/// failed requests too with
/// [`Request::send_with_stats`](crate::request::Request::send_with_stats).
///
/// - A request sent through a REST proxy waits in the proxy's limiter,
///   which this client cannot see: [`waited`](Self::waited) stays zero,
///   and only the 429s the proxy passes on are counted.
/// - Identical `GET` requests coalesced into one share the numbers of the
///   request that was actually sent.
///
/// # Examples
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
/// let stats = response.rate_limit();
/// if stats.too_many_requests > 0 || stats.waited.as_secs() >= 1 {
///     tracing::info!(?stats, "the channel request was slowed by the rate limit");
/// }
/// # Ok(()) }
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RateLimitStats {
    /// How long the request waited for the rate limiter in all, over every
    /// attempt: for its bucket, the global limit, the rest of a `retry_after`
    /// after a 429, and higher priorities going first. Zero when the
    /// limiter let it go at once.
    ///
    /// The time on the network is not included, so a slow answer from
    /// Discord never looks like a rate limit.
    pub waited: Duration,
    /// How many `429 Too Many Requests` answers the request received, of
    /// any kind: bucket, global, shared and sublimit. Those followed by a
    /// successful retry are included; so is a last one that made the request
    /// fail with [`HttpError::RateLimited`](crate::error::HttpError::RateLimited).
    pub too_many_requests: u32,
    /// How many of [`too_many_requests`](Self::too_many_requests) were
    /// sublimits: 429s for a limit Discord does not announce in advance,
    /// such as renaming a channel too often. They come without rate limit
    /// headers, or with headers that say the route has requests left
    /// ([`TooManyKind::Sublimit`](super::TooManyKind::Sublimit)).
    pub sublimits: u32,
    /// How many times the request was sent, the first attempt included: one
    /// more than the retries after 429s, server errors and network errors.
    /// Zero when the request failed before it was ever sent.
    pub attempts: u32,
}

impl RateLimitStats {
    /// Whether the rate limit slowed the request: it received a 429, or
    /// waited for the limiter longer than `threshold`.
    ///
    /// ```
    /// use std::time::Duration;
    /// use rda_http::ratelimit::RateLimitStats;
    ///
    /// let stats = RateLimitStats::default();
    /// assert!(!stats.was_limited(Duration::from_secs(1)));
    /// ```
    pub fn was_limited(&self, threshold: Duration) -> bool {
        self.too_many_requests > 0 || self.waited > threshold
    }
}
