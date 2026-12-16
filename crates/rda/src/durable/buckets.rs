//! Discord's REST rate limits of one bot, kept by the rate limit Durable
//! Object for every isolate that sends with the bot's token, and the
//! messages isolates exchange with it.
//!
//! The rules follow the shared limiter of the REST proxy cluster (the
//! Redis one): the object holds the state in memory and answers one call
//! at a time, so each call is atomic without a script.

// discord: discord-api-docs topics/rate-limits.mdx (Header Format: the
// bucket hash is "non-inclusive of top-level resources in the path", so one
// route maps to one hash and the limit applies per hash and major
// parameter; Global Rate Limit: per bot, interaction endpoints exempt)

use std::collections::HashMap;
use std::time::Duration;

use rda_http::ratelimit::{RateLimitHeaders, TooMany, TooManyKind};
use rda_http::route::{Major, RouteKey};

/// How long a request on a route whose bucket is unknown keeps the route to
/// itself. Its report normally ends this early; the limit only matters
/// when the isolate that sent it died before reporting.
const LEARN: i64 = 10_000;

/// How often a request waiting for another one to learn a route's bucket
/// asks again, in milliseconds.
const LEARN_POLL: i64 = 25;

/// How long a bucket is kept after its window ended, in milliseconds.
const BUCKET_SLACK: i64 = 60_000;

/// How many reports pass between two sweeps of expired buckets.
const SWEEP_EVERY: u32 = 256;

/// The longest bucket hash kept; Discord's are much shorter.
const MAX_HASH: usize = 64;

/// The first byte of every message.
const FORMAT: u8 = 1;

/// The answer to an [`Call::Acquire`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Grant {
    /// Send now: the request's slots are taken.
    Go,
    /// Ask again after this long; nothing was taken.
    Wait(Duration),
}

/// What a response said about the limits, for [`SharedBuckets::complete`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Report {
    /// The bucket headers: `None` when the response had none (a network
    /// error, a 5xx). The hash is `-` for headers without a bucket.
    pub(crate) headers: Option<Seen>,
    /// For a 429: whether it closed the global limit (`true`) or the
    /// bucket, and for how long.
    pub(crate) too_many: Option<(bool, Duration)>,
}

/// The bucket headers of a response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Seen {
    pub(crate) hash: String,
    pub(crate) limit: u32,
    pub(crate) remaining: u32,
    pub(crate) reset_after: Duration,
}

impl Report {
    /// The report of a response with `headers` (if it had them) and, for a
    /// 429, its classification.
    pub(crate) fn new(headers: Option<&RateLimitHeaders>, too_many: Option<TooMany>) -> Self {
        Self {
            headers: headers.map(|headers| Seen {
                hash: usable_hash(headers.bucket.as_deref()),
                limit: headers.limit,
                remaining: headers.remaining,
                reset_after: headers.reset_after,
            }),
            too_many: too_many.and_then(|too_many| match too_many.kind {
                TooManyKind::Global => Some((true, too_many.retry_after)),
                TooManyKind::Bucket | TooManyKind::Shared => Some((false, too_many.retry_after)),
                _ => None,
            }),
        }
    }
}

/// A call of an isolate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Call {
    /// May a request on `route` with the major parameter `major` go?
    Acquire {
        route: String,
        major: Option<String>,
    },
    /// The response to a request that was let go.
    Complete {
        route: String,
        major: Option<String>,
        report: Report,
    },
}

impl Call {
    /// The call about the route `key`.
    pub(crate) fn acquire(key: RouteKey) -> Self {
        Self::Acquire {
            route: route_field(key),
            major: major_part(key.major),
        }
    }

    /// The report about the route `key`.
    pub(crate) fn complete(key: RouteKey, report: Report) -> Self {
        Self::Complete {
            route: route_field(key),
            major: major_part(key.major),
            report,
        }
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = vec![FORMAT];
        let (op, route, major) = match self {
            Self::Acquire { route, major } => (1, route, major),
            Self::Complete { route, major, .. } => (2, route, major),
        };
        out.push(op);
        text(&mut out, route);
        match major {
            Some(major) => {
                out.push(1);
                text(&mut out, major);
            }
            None => out.push(0),
        }
        if let Self::Complete { report, .. } = self {
            match &report.headers {
                Some(seen) => {
                    out.push(1);
                    text(&mut out, &seen.hash);
                    out.extend_from_slice(&seen.limit.to_be_bytes());
                    out.extend_from_slice(&seen.remaining.to_be_bytes());
                    out.extend_from_slice(&millis(seen.reset_after).to_be_bytes());
                }
                None => out.push(0),
            }
            let (kind, retry) = match report.too_many {
                None => (0, Duration::ZERO),
                Some((true, retry)) => (1, retry),
                Some((false, retry)) => (2, retry),
            };
            out.push(kind);
            out.extend_from_slice(&millis(retry).to_be_bytes());
        }
        out
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = Input(bytes);
        if input.u8()? != FORMAT {
            return None;
        }
        let op = input.u8()?;
        let route = input.text()?;
        let major = match input.u8()? {
            0 => None,
            1 => Some(input.text()?),
            _ => return None,
        };
        let call = match op {
            1 => Self::Acquire { route, major },
            2 => {
                let headers = match input.u8()? {
                    0 => None,
                    1 => Some(Seen {
                        hash: input.text()?,
                        limit: input.u32()?,
                        remaining: input.u32()?,
                        reset_after: Duration::from_millis(input.u64()?),
                    }),
                    _ => return None,
                };
                let kind = input.u8()?;
                let retry = Duration::from_millis(input.u64()?);
                let too_many = match kind {
                    0 => None,
                    1 => Some((true, retry)),
                    2 => Some((false, retry)),
                    _ => return None,
                };
                Self::Complete {
                    route,
                    major,
                    report: Report { headers, too_many },
                }
            }
            _ => return None,
        };
        input.0.is_empty().then_some(call)
    }
}

/// Encodes the answer to a call: a grant, or `None` for a report.
pub(crate) fn encode_grant(grant: Option<Grant>) -> Vec<u8> {
    let mut out = vec![FORMAT];
    match grant {
        None => out.push(0),
        Some(Grant::Go) => out.push(1),
        Some(Grant::Wait(wait)) => {
            out.push(2);
            out.extend_from_slice(&millis(wait).to_be_bytes());
        }
    }
    out
}

/// Decodes the answer to a call.
pub(crate) fn decode_grant(bytes: &[u8]) -> Option<Option<Grant>> {
    let mut input = Input(bytes);
    if input.u8()? != FORMAT {
        return None;
    }
    let grant = match input.u8()? {
        0 => None,
        1 => Some(Grant::Go),
        2 => Some(Grant::Wait(Duration::from_millis(input.u64()?))),
        _ => return None,
    };
    input.0.is_empty().then_some(grant)
}

/// The rate limit state of one bot: the learned route map, the buckets by
/// hash and major parameter, and the global limit. Times are milliseconds
/// on the object's clock.
#[derive(Debug)]
pub(crate) struct SharedBuckets {
    global_limit: u32,
    /// The start of the current one-second window and its requests.
    window_start: i64,
    window_used: u32,
    /// Until when a global 429 closed the limit.
    closed_until: i64,
    /// Route (method and template) to bucket hash, `-` for none.
    routes: HashMap<String, String>,
    /// Routes whose bucket a request in flight is learning, and until when.
    learning: HashMap<String, i64>,
    buckets: HashMap<String, Bucket>,
    reports: u32,
}

#[derive(Debug, Clone, Copy)]
struct Bucket {
    limit: u32,
    remaining: u32,
    reset: i64,
    /// The longest window seen, for refilling a bucket whose reset passed.
    window: i64,
}

impl SharedBuckets {
    /// No state yet, allowing `global_per_second` requests per second.
    pub(crate) fn new(global_per_second: u32) -> Self {
        Self {
            global_limit: global_per_second.max(1),
            window_start: i64::MIN,
            window_used: 0,
            closed_until: i64::MIN,
            routes: HashMap::new(),
            learning: HashMap::new(),
            buckets: HashMap::new(),
            reports: 0,
        }
    }

    /// Answers `call` at `now`: a grant for an acquire, `None` for a
    /// report.
    pub(crate) fn answer(&mut self, call: Call, now: i64) -> Option<Grant> {
        match call {
            Call::Acquire { route, major } => Some(self.acquire(&route, major.as_deref(), now)),
            Call::Complete {
                route,
                major,
                report,
            } => {
                self.complete(&route, major.as_deref(), &report, now);
                None
            }
        }
    }

    /// Takes a slot for a request on `route` with `major` (`None` when
    /// the major parameter is not one isolates agree on), or says how long
    /// to wait. Nothing is taken when it waits.
    pub(crate) fn acquire(&mut self, route: &str, major: Option<&str>, now: i64) -> Grant {
        if now < self.closed_until {
            return wait(self.closed_until - now);
        }
        if now >= self.window_start.saturating_add(1000) {
            self.window_start = now;
            self.window_used = 0;
        }
        if self.window_used >= self.global_limit {
            return wait(self.window_start + 1000 - now);
        }
        match self.routes.get(route).map(String::as_str) {
            None => {
                if let Some(&busy) = self.learning.get(route)
                    && busy > now
                {
                    return wait((busy - now).min(LEARN_POLL));
                }
                self.learning
                    .insert(route.to_owned(), now.saturating_add(LEARN));
            }
            Some("-") => {}
            Some(hash) => {
                if let Some(key) = major.map(|major| bucket_key(hash, major))
                    && let Some(bucket) = self.buckets.get_mut(&key)
                {
                    if now >= bucket.reset {
                        bucket.remaining = bucket.limit;
                        bucket.reset = now.saturating_add(bucket.window);
                    }
                    if bucket.remaining == 0 {
                        return wait(bucket.reset - now);
                    }
                    bucket.remaining -= 1;
                }
            }
        }
        self.window_used += 1;
        Grant::Go
    }

    /// Learns from the response to a request on `route` that
    /// [`acquire`](Self::acquire) let go.
    pub(crate) fn complete(&mut self, route: &str, major: Option<&str>, report: &Report, now: i64) {
        self.learning.remove(route);
        if let Some(seen) = &report.headers {
            self.routes.insert(route.to_owned(), seen.hash.clone());
        }
        // A 429 without headers closes the bucket the route is known to have.
        let hash = report
            .headers
            .as_ref()
            .map(|seen| seen.hash.clone())
            .or_else(|| self.routes.get(route).cloned())
            .filter(|hash| hash != "-");
        let key = hash
            .zip(major)
            .map(|(hash, major)| bucket_key(&hash, major));
        if let (Some(key), Some(seen)) = (&key, &report.headers) {
            let after = wait_millis(seen.reset_after);
            let bucket = self.buckets.entry(key.clone()).or_insert(Bucket {
                limit: seen.limit,
                remaining: seen.remaining,
                reset: i64::MIN,
                window: 0,
            });
            if now >= bucket.reset {
                // A new window: the response is the newest information.
                bucket.remaining = seen.remaining;
                bucket.reset = now.saturating_add(after);
            } else {
                // Responses of one window arrive out of order: keep the
                // most pessimistic view.
                bucket.remaining = bucket.remaining.min(seen.remaining);
                bucket.reset = bucket.reset.max(now.saturating_add(after));
            }
            bucket.limit = seen.limit;
            bucket.window = bucket.window.max(after);
        }
        match report.too_many {
            Some((true, retry)) => {
                self.closed_until = self
                    .closed_until
                    .max(now.saturating_add(wait_millis(retry)));
            }
            Some((false, retry)) => {
                if let Some(key) = key {
                    let until = now.saturating_add(wait_millis(retry));
                    let bucket = self.buckets.entry(key).or_insert(Bucket {
                        limit: 1,
                        remaining: 0,
                        reset: until,
                        window: 0,
                    });
                    bucket.remaining = 0;
                    bucket.reset = bucket.reset.max(until);
                }
            }
            None => {}
        }
        self.reports = self.reports.wrapping_add(1);
        if self.reports.is_multiple_of(SWEEP_EVERY) {
            self.sweep(now);
        }
    }

    /// Forgets buckets whose window ended long ago and stale learning
    /// marks, so the state stays as small as the bot's active routes.
    fn sweep(&mut self, now: i64) {
        self.buckets
            .retain(|_, bucket| bucket.reset.saturating_add(BUCKET_SLACK) > now);
        self.learning.retain(|_, until| *until > now);
    }
}

/// The API path of a request path: `/api/v10/channels/1` gives
/// `/channels/1`. `None` when the path is not under `/api`.
pub(crate) fn api_path(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/api")?;
    let Some(versioned) = rest.strip_prefix("/v") else {
        return Some(rest).filter(|rest| rest.starts_with('/'));
    };
    let digits = versioned.bytes().take_while(u8::is_ascii_digit).count();
    let rest = &versioned[digits..];
    (digits > 0 && rest.starts_with('/')).then_some(rest)
}

/// The route map's field of a route: method and path template.
fn route_field(key: RouteKey) -> String {
    format!("{} {}", key.method, key.template)
}

/// The part of a bucket key for `major`, or `None` when it is not one all
/// isolates agree on (a token hash is keyed per isolate).
fn major_part(major: Major) -> Option<String> {
    match major {
        Major::None => Some("-".to_owned()),
        Major::Channel(id) => Some(format!("c{id}")),
        Major::Guild(id) => Some(format!("g{id}")),
        Major::Webhook(id, 0) => Some(format!("w{id}")),
        _ => None,
    }
}

fn bucket_key(hash: &str, major: &str) -> String {
    format!("{hash}:{major}")
}

/// The bucket hash as kept: `-` for a response without one, and for a
/// hash that is not plausibly Discord's.
fn usable_hash(hash: Option<&str>) -> String {
    match hash {
        Some(hash)
            if !hash.is_empty()
                && hash.len() <= MAX_HASH
                && !hash.contains([':', ' '])
                && hash != "-" =>
        {
            hash.to_owned()
        }
        _ => "-".to_owned(),
    }
}

fn wait(millis: i64) -> Grant {
    Grant::Wait(Duration::from_millis(
        u64::try_from(millis.max(1)).unwrap_or(1),
    ))
}

/// The longest wait a response can impose: headers asking for more are
/// read as this, so a malformed value can neither overflow the time math
/// nor close a route for good.
const MAX_WAIT_MS: i64 = 60 * 60 * 1000;

/// `duration` in milliseconds for the time math, at most [`MAX_WAIT_MS`].
fn wait_millis(duration: Duration) -> i64 {
    i64::try_from(duration.as_millis()).map_or(MAX_WAIT_MS, |ms| ms.min(MAX_WAIT_MS))
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn text(out: &mut Vec<u8>, value: &str) {
    let len = u32::try_from(value.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

struct Input<'a>(&'a [u8]);

impl Input<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        if self.0.len() < n {
            return None;
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|bytes| bytes[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4)?.try_into().ok().map(u32::from_be_bytes)
    }
    fn u64(&mut self) -> Option<u64> {
        self.take(8)?.try_into().ok().map(u64::from_be_bytes)
    }
    fn text(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
}

#[cfg(test)]
mod tests {
    use rda_http::route::{Method, Route};

    use super::*;

    const ROUTE: &str = "POST /channels/{channel_id}/messages";

    fn seen(hash: &str, limit: u32, remaining: u32, reset_ms: u64) -> Report {
        Report {
            headers: Some(Seen {
                hash: hash.into(),
                limit,
                remaining,
                reset_after: Duration::from_millis(reset_ms),
            }),
            too_many: None,
        }
    }

    fn ms(millis: u64) -> Grant {
        Grant::Wait(Duration::from_millis(millis))
    }

    #[test]
    fn an_unknown_route_is_learned_by_one_request_at_a_time() {
        let mut limits = SharedBuckets::new(50);
        assert_eq!(limits.acquire(ROUTE, Some("c1"), 0), Grant::Go);
        // Another isolate waits for the first response.
        assert_eq!(limits.acquire(ROUTE, Some("c1"), 5), ms(25));
        limits.complete(ROUTE, Some("c1"), &seen("abc", 5, 4, 5000), 10);
        assert_eq!(limits.acquire(ROUTE, Some("c1"), 11), Grant::Go);
        // A request whose sender died frees the route after a while.
        let other = "GET /guilds/{guild_id}";
        assert_eq!(limits.acquire(other, Some("g1"), 0), Grant::Go);
        assert_eq!(limits.acquire(other, Some("g1"), LEARN - 1), ms(1));
        assert_eq!(limits.acquire(other, Some("g1"), LEARN), Grant::Go);
    }

    #[test]
    fn a_bucket_runs_out_and_refills_at_its_reset() {
        let mut limits = SharedBuckets::new(50);
        limits.acquire(ROUTE, Some("c1"), 0);
        limits.complete(ROUTE, Some("c1"), &seen("abc", 2, 1, 1000), 0);
        assert_eq!(limits.acquire(ROUTE, Some("c1"), 10), Grant::Go);
        assert_eq!(limits.acquire(ROUTE, Some("c1"), 20), ms(980));
        // Another channel has its own bucket (not known yet: it goes).
        assert_eq!(limits.acquire(ROUTE, Some("c2"), 20), Grant::Go);
        // After the reset the bucket refills to its limit.
        assert_eq!(limits.acquire(ROUTE, Some("c1"), 1000), Grant::Go);
        assert_eq!(limits.acquire(ROUTE, Some("c1"), 1001), Grant::Go);
        assert_eq!(limits.acquire(ROUTE, Some("c1"), 1002), ms(998));
    }

    #[test]
    fn out_of_order_reports_keep_the_pessimistic_view() {
        let mut limits = SharedBuckets::new(50);
        limits.acquire(ROUTE, Some("c1"), 0);
        limits.complete(ROUTE, Some("c1"), &seen("abc", 5, 1, 2000), 0);
        // A late response of the same window says more remain.
        limits.complete(ROUTE, Some("c1"), &seen("abc", 5, 3, 1000), 100);
        assert_eq!(limits.acquire(ROUTE, Some("c1"), 200), Grant::Go);
        assert_eq!(limits.acquire(ROUTE, Some("c1"), 300), ms(1700));
    }

    #[test]
    fn the_global_limit_is_a_one_second_window() {
        let mut limits = SharedBuckets::new(2);
        let route = "GET /users/@me";
        limits.acquire(route, Some("-"), 0);
        limits.complete(route, Some("-"), &seen("-", 0, 0, 0), 1);
        assert_eq!(limits.acquire(route, Some("-"), 2), Grant::Go);
        assert_eq!(limits.acquire(route, Some("-"), 3), ms(997));
        assert_eq!(limits.acquire(route, Some("-"), 1000), Grant::Go);
    }

    #[test]
    fn a_global_429_closes_every_route() {
        let mut limits = SharedBuckets::new(50);
        limits.acquire(ROUTE, Some("c1"), 0);
        let report = Report {
            headers: None,
            too_many: Some((true, Duration::from_millis(1500))),
        };
        limits.complete(ROUTE, Some("c1"), &report, 100);
        assert_eq!(limits.acquire("GET /users/@me", Some("-"), 200), ms(1400));
        assert_eq!(limits.acquire("GET /users/@me", Some("-"), 1600), Grant::Go);
    }

    #[test]
    fn a_huge_retry_after_closes_for_an_hour_without_overflowing() {
        let mut limits = SharedBuckets::new(50);
        limits.acquire(ROUTE, Some("c1"), i64::MAX - 10);
        let report = Report {
            headers: None,
            too_many: Some((true, Duration::from_secs(u64::MAX / 2))),
        };
        limits.complete(ROUTE, Some("c1"), &report, 1_000);
        assert_eq!(
            limits.acquire("GET /users/@me", Some("-"), 1_000),
            Grant::Wait(Duration::from_millis(MAX_WAIT_MS.unsigned_abs()))
        );
        let near_end = Report {
            headers: None,
            too_many: Some((true, Duration::from_secs(u64::MAX / 2))),
        };
        // Near the end of the clock's range the sum saturates instead of
        // wrapping to the past.
        limits.complete(ROUTE, Some("c1"), &near_end, i64::MAX - 10);
        assert_ne!(
            limits.acquire("GET /users/@me", Some("-"), i64::MAX - 10),
            Grant::Go
        );
    }

    #[test]
    fn a_bucket_429_without_headers_closes_the_known_bucket() {
        let mut limits = SharedBuckets::new(50);
        limits.acquire(ROUTE, Some("c1"), 0);
        limits.complete(ROUTE, Some("c1"), &seen("abc", 5, 4, 1000), 0);
        limits.acquire(ROUTE, Some("c1"), 10);
        let report = Report {
            headers: None,
            too_many: Some((false, Duration::from_millis(3000))),
        };
        limits.complete(ROUTE, Some("c1"), &report, 20);
        assert_eq!(limits.acquire(ROUTE, Some("c1"), 30), ms(2990));
        assert_eq!(limits.acquire(ROUTE, Some("c2"), 30), Grant::Go);
    }

    #[test]
    fn expired_buckets_are_swept() {
        let mut limits = SharedBuckets::new(50);
        limits.acquire(ROUTE, Some("c1"), 0);
        limits.complete(ROUTE, Some("c1"), &seen("abc", 5, 4, 1000), 0);
        assert_eq!(limits.buckets.len(), 1);
        let later = 1000 + BUCKET_SLACK + 1;
        for _ in 0..SWEEP_EVERY {
            limits.complete("GET /users/@me", Some("-"), &Report::default(), later);
        }
        assert!(limits.buckets.is_empty());
    }

    #[test]
    fn keys_name_the_route_and_a_shared_major_parameter() {
        let route = Route::recognize(Method::Post, "/channels/12/messages").unwrap();
        let Call::Acquire { route, major } = Call::acquire(route.key()) else {
            unreachable!();
        };
        assert_eq!((route.as_str(), major.as_deref()), (ROUTE, Some("c12")));
        assert_eq!(major_part(Major::Guild(3)).as_deref(), Some("g3"));
        assert_eq!(major_part(Major::webhook(4, None)).as_deref(), Some("w4"));
        assert_eq!(major_part(Major::webhook(4, Some("token"))), None);
        assert_eq!(usable_hash(Some("a:b")), "-");
        assert_eq!(usable_hash(None), "-");
        assert_eq!(usable_hash(Some("abcd")), "abcd");
    }

    #[test]
    fn api_paths_drop_the_prefix_and_version() {
        assert_eq!(api_path("/api/v10/channels/1"), Some("/channels/1"));
        assert_eq!(api_path("/api/channels/1"), Some("/channels/1"));
        assert_eq!(api_path("/api/v/channels"), None);
        assert_eq!(api_path("/api/v10"), None);
        assert_eq!(api_path("/other/v10/channels"), None);
    }

    #[test]
    fn messages_survive_the_round_trip() {
        let report = Report {
            headers: Some(Seen {
                hash: "abc".into(),
                limit: 5,
                remaining: 2,
                reset_after: Duration::from_millis(1234),
            }),
            too_many: Some((false, Duration::from_millis(77))),
        };
        let calls = [
            Call::Acquire {
                route: ROUTE.into(),
                major: Some("c1".into()),
            },
            Call::Acquire {
                route: ROUTE.into(),
                major: None,
            },
            Call::Complete {
                route: ROUTE.into(),
                major: Some("-".into()),
                report,
            },
            Call::Complete {
                route: ROUTE.into(),
                major: None,
                report: Report::default(),
            },
        ];
        for call in calls {
            assert_eq!(Call::decode(&call.encode()), Some(call));
        }
        for grant in [None, Some(Grant::Go), Some(ms(42))] {
            assert_eq!(decode_grant(&encode_grant(grant)), Some(grant));
        }
        assert_eq!(Call::decode(&[FORMAT, 9]), None);
        assert_eq!(decode_grant(&[FORMAT + 1, 1]), None);
    }
}
