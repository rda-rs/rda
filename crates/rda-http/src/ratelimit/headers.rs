//! Reading Discord's rate limit headers and classifying 429 responses.

// discord: discord-api-docs topics/rate-limits.mdx (Header Format, Exceeding A
// Rate Limit, Invalid Request Limit)

use std::fmt;
use std::time::Duration;

/// The value of `X-RateLimit-Scope`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Scope {
    /// The limit belongs to this bot (the default when the header is missing).
    User,
    /// The bot's global limit.
    Global,
    /// A limit shared by everyone using the resource; does not count as an
    /// invalid request.
    Shared,
}

/// The header's value: `user`, `global` or `shared`.
impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::User => "user",
            Self::Global => "global",
            Self::Shared => "shared",
        })
    }
}

/// The rate limit headers of one response.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RateLimitHeaders {
    /// `X-RateLimit-Bucket`: Discord's opaque bucket hash.
    pub bucket: Option<String>,
    /// `X-RateLimit-Limit`: requests per window.
    pub limit: u32,
    /// `X-RateLimit-Remaining`: requests left in this window.
    pub remaining: u32,
    /// `X-RateLimit-Reset-After`, rounded up to whole milliseconds.
    pub reset_after: Duration,
    /// `X-RateLimit-Scope`.
    pub scope: Scope,
    /// `X-RateLimit-Global`: the 429 hit the global limit.
    pub global: bool,
}

impl RateLimitHeaders {
    /// Reads the headers through `header`, which returns a header's value by its
    /// lowercase name. `None` when the response has no complete set of bucket
    /// headers (`limit`, `remaining` and `reset-after`).
    pub fn parse<'a>(header: impl Fn(&str) -> Option<&'a str>) -> Option<Self> {
        let number = |name: &str| header(name)?.trim().parse::<u32>().ok();
        Some(Self {
            bucket: header("x-ratelimit-bucket").map(|value| value.trim().to_owned()),
            limit: number("x-ratelimit-limit")?,
            remaining: number("x-ratelimit-remaining")?,
            reset_after: seconds(header("x-ratelimit-reset-after")?)?.min(MAX_RETRY_AFTER),
            scope: scope(header("x-ratelimit-scope")),
            global: header("x-ratelimit-global").is_some_and(|value| value.trim() == "true"),
        })
    }

    /// [`parse`](Self::parse) for the headers of a response. Every response
    /// is asked for all of them, so they are found in one pass instead of
    /// one lookup by name each.
    pub(crate) fn of(headers: &http::HeaderMap) -> Option<Self> {
        const NAMES: [&str; 6] = [
            "x-ratelimit-bucket",
            "x-ratelimit-limit",
            "x-ratelimit-remaining",
            "x-ratelimit-reset-after",
            "x-ratelimit-scope",
            "x-ratelimit-global",
        ];
        let place = |name: &str| NAMES.iter().position(|known| *known == name);
        let mut found = [None; NAMES.len()];
        for (name, value) in headers {
            let name = name.as_str();
            // The first of several counts, as in a lookup.
            if name.starts_with("x-ratelimit-")
                && let Some(place) = place(name)
            {
                found[place].get_or_insert(value);
            }
        }
        Self::parse(|name| found[place(name)?]?.to_str().ok())
    }
}

fn scope(value: Option<&str>) -> Scope {
    match value.map(str::trim) {
        Some("global") => Scope::Global,
        Some("shared") => Scope::Shared,
        _ => Scope::User,
    }
}

/// Fractional seconds rounded up to whole milliseconds; `None` for anything
/// that is not a finite, non-negative number.
pub(crate) fn seconds(value: &str) -> Option<Duration> {
    let seconds: f64 = value.trim().parse().ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    // Saturates for absurd values; the conversion is exact for real ones.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked above"
    )]
    let millis = (seconds * 1000.0).ceil().min(u64::MAX as f64) as u64;
    Some(Duration::from_millis(millis))
}

/// The wait used when a 429 says nothing usable.
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(5);

/// The wait when a Cloudflare ban gives no `Retry-After`.
const DEFAULT_BAN: Duration = Duration::from_secs(3600);

/// The longest wait a response is trusted with, for a 429 as for the end of
/// a bucket's window. Discord's waits are seconds to
/// minutes and a Cloudflare ban lasts about an hour; a larger value (from
/// a broken proxy, say) would otherwise close a bucket or the global gate
/// until the process restarts.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);

/// The longest wait an error reports: more than any limit of Discord, and
/// no value a program cannot add to the time.
const MAX_ASKED_WAIT: Duration = Duration::from_secs(7 * 24 * 3600);

/// What kind of 429 a response is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TooManyKind {
    /// The bot's global limit: every non-exempt request waits.
    Global,
    /// The route's bucket.
    Bucket,
    /// A limit shared by all users of the resource; not an invalid request.
    Shared,
    /// A limit below the bucket (for example renaming a channel): the response
    /// has no bucket headers, or they say that the bucket has requests left.
    /// It is keyed by the route and the shape of the body. The client remembers when it
    /// resets and holds later requests of the same shape until then; other
    /// requests on the route are not held. A 429 that says it is
    /// [`Shared`](Self::Shared) but names no bucket is held the same way.
    Sublimit,
    /// Cloudflare blocked the IP: all non-interaction traffic stops.
    Cloudflare,
}

impl TooManyKind {
    /// The value of the `scope` label of the
    /// [`REST_429_TOTAL`](rda_base::metrics::REST_429_TOTAL) metric:
    /// `global`, `user` (a route bucket), `shared`, `sublimit` or
    /// `cloudflare`.
    pub const fn scope(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Bucket => "user",
            Self::Shared => "shared",
            Self::Sublimit => "sublimit",
            Self::Cloudflare => "cloudflare",
        }
    }
}

/// A classified 429 response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TooMany {
    /// The kind of limit.
    pub kind: TooManyKind,
    /// How long to wait before trying again.
    pub retry_after: Duration,
}

impl TooMany {
    /// A 429 of `kind` that asks to wait `retry_after`.
    pub const fn new(kind: TooManyKind, retry_after: Duration) -> Self {
        Self { kind, retry_after }
    }

    /// Whether this 429 counts toward Discord's invalid request limit (every
    /// kind except [`Shared`](TooManyKind::Shared)).
    pub fn is_invalid_request(self) -> bool {
        self.kind != TooManyKind::Shared
    }
}

/// Classifies a 429 response.
///
/// `header` returns a header by lowercase name; `body` is the response body.
/// The wait comes, in order, from the body's `retry_after` (fractional
/// seconds), the `Retry-After` header (whole seconds), `X-RateLimit-Reset-After`,
/// or 5 seconds, and is capped at an hour. A 429 from Cloudflare instead of
/// Discord uses `Retry-After`, or an hour without it.
pub fn classify_429<'a>(header: impl Fn(&str) -> Option<&'a str> + Copy, body: &[u8]) -> TooMany {
    let json = body_retry_after(body);
    let headers = RateLimitHeaders::parse(header);
    let retry_header = retry_header(header);
    let retry_after =
        wait_of(json, retry_header, || Some(headers.as_ref()?.reset_after)).min(MAX_RETRY_AFTER);
    let global = json.is_some_and(|value| value.global);
    let shared = header("x-ratelimit-scope").is_some_and(|scope| scope == "shared");
    let kind = match &headers {
        Some(headers) if headers.global || headers.scope == Scope::Global => TooManyKind::Global,
        Some(headers) if headers.scope == Scope::Shared => TooManyKind::Shared,
        // A limit below the bucket: the bucket itself has requests left, so
        // its headers do not describe the limit that was hit. Community
        // knowledge (discord-api-docs issue 2190), not documented.
        Some(headers) if headers.remaining > 0 => TooManyKind::Sublimit,
        Some(_) => TooManyKind::Bucket,
        None if header("x-ratelimit-global").is_some() || global => TooManyKind::Global,
        None if json.is_none()
            || (!shared && header("cf-ray").is_some() && header("via").is_none()) =>
        {
            return TooMany {
                kind: TooManyKind::Cloudflare,
                retry_after: retry_header
                    .map_or(DEFAULT_BAN, Duration::from_secs)
                    .min(MAX_RETRY_AFTER),
            };
        }
        // discord: discord-api-docs topics/rate-limits.mdx, "Invalid Request
        // Limit" (a 429 with the scope `shared` is not counted), also when
        // it names no bucket.
        None if shared => TooManyKind::Shared,
        None => TooManyKind::Sublimit,
    };
    TooMany { kind, retry_after }
}

/// How long a 429 response asks to wait, also when that is longer than
/// anything is closed for: a daily limit may say hours. The parameters are those of [`classify_429`].
pub(crate) fn asked_wait<'a>(
    header: impl Fn(&str) -> Option<&'a str> + Copy,
    body: &[u8],
) -> Duration {
    wait_of(body_retry_after(body), retry_header(header), || {
        Some(RateLimitHeaders::parse(header)?.reset_after)
    })
}

/// The wait the body, the `Retry-After` header or the bucket headers ask for,
/// the first of them that names one.
fn wait_of(
    body: Option<Body>,
    retry_header: Option<u64>,
    reset_after: impl FnOnce() -> Option<Duration>,
) -> Duration {
    body.and_then(|value| value.retry_after)
        .or_else(|| retry_header.map(Duration::from_secs))
        .or_else(reset_after)
        .unwrap_or(DEFAULT_RETRY_AFTER)
        .min(MAX_ASKED_WAIT)
}

/// The whole seconds of the `Retry-After` header.
fn retry_header<'a>(header: impl Fn(&str) -> Option<&'a str>) -> Option<u64> {
    header("retry-after").and_then(|value| value.trim().parse().ok())
}

#[derive(Clone, Copy)]
struct Body {
    retry_after: Option<Duration>,
    global: bool,
}

/// The `retry_after` and `global` fields of a JSON 429 body; `None` when the
/// body is not a JSON object.
fn body_retry_after(body: &[u8]) -> Option<Body> {
    use rda_model::json::FromJson as _;
    use rda_model::raw::RawValue;

    let mut buffer = body.to_vec();
    let value = RawValue::from_json(&mut buffer).ok()?;
    if !matches!(value, RawValue::Object(_)) {
        return None;
    }
    let retry_after = match value.get("retry_after") {
        Some(RawValue::Float(number)) => seconds(&number.to_string()),
        Some(RawValue::Int(number)) => seconds(&number.to_string()),
        Some(RawValue::UInt(number)) => seconds(&number.to_string()),
        _ => None,
    };
    let global = matches!(value.get("global"), Some(RawValue::Bool(true)));
    Some(Body {
        retry_after,
        global,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<&'a str> + Copy {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| *value)
        }
    }

    #[test]
    fn the_headers_of_a_response_read_like_single_lookups() {
        let lines = [
            ("date", "Sun, 27 Dec 2026 08:00:00 GMT"),
            ("X-RateLimit-Bucket", "abcd1234"),
            ("X-RateLimit-Limit", "5"),
            ("X-RateLimit-Limit", "50"),
            ("X-RateLimit-Remaining", "0"),
            ("X-RateLimit-Reset", "1800000000.250"),
            ("X-RateLimit-Reset-After", "0.2501"),
            ("X-RateLimit-Global", "true"),
            ("X-RateLimit-Scope", "shared"),
        ];
        let map = |leave_out: &str| {
            let mut map = http::HeaderMap::new();
            for (name, value) in lines {
                if name != leave_out {
                    let name: http::HeaderName = name.parse().unwrap();
                    map.append(name, value.parse().unwrap());
                }
            }
            map
        };
        let lookups = |map: &http::HeaderMap| {
            RateLimitHeaders::parse(|name| map.get(name).and_then(|value| value.to_str().ok()))
        };
        let all = RateLimitHeaders::of(&map("")).unwrap();
        assert_eq!((all.limit, all.scope, all.global), (5, Scope::Shared, true));
        for (name, _) in lines {
            let map = map(name);
            assert_eq!(RateLimitHeaders::of(&map), lookups(&map), "without {name}");
        }
        let mut unreadable = map("");
        let value = http::HeaderValue::from_bytes(b"\xff").unwrap();
        unreadable.insert("x-ratelimit-remaining", value);
        assert_eq!(RateLimitHeaders::of(&unreadable), None);
    }

    const BUCKET: &[(&str, &str)] = &[
        ("x-ratelimit-bucket", "abcd1234"),
        ("x-ratelimit-limit", "5"),
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-after", "0.2501"),
        ("via", "1.1 google"),
        ("cf-ray", "1"),
    ];

    #[test]
    fn an_absurd_wait_is_capped_at_an_hour() {
        let too_many = classify_429(|_| None, br#"{"retry_after": 1e12, "global": true}"#);
        assert_eq!(too_many.kind, TooManyKind::Global);
        assert_eq!(too_many.retry_after, MAX_RETRY_AFTER);
    }

    #[test]
    fn bucket_headers_round_reset_after_up_to_milliseconds() {
        let headers = RateLimitHeaders::parse(lookup(BUCKET)).unwrap();
        assert_eq!(headers.bucket.as_deref(), Some("abcd1234"));
        assert_eq!((headers.limit, headers.remaining), (5, 0));
        assert_eq!(headers.reset_after, Duration::from_millis(251));
        assert_eq!(headers.scope, Scope::User);
        assert!(RateLimitHeaders::parse(lookup(&[("x-ratelimit-limit", "5")])).is_none());
        assert_eq!(seconds("-1"), None);
        assert_eq!(seconds("NaN"), None);
    }

    #[test]
    fn classify_by_scope_and_prefer_the_body_wait() {
        let body =
            br#"{"message": "You are being rate limited.", "retry_after": 1.5, "global": false}"#;
        let bucket = classify_429(lookup(BUCKET), body);
        assert_eq!(
            bucket,
            TooMany {
                kind: TooManyKind::Bucket,
                retry_after: Duration::from_millis(1500)
            }
        );

        let mut shared = BUCKET.to_vec();
        shared.extend([("x-ratelimit-scope", "shared"), ("retry-after", "3")]);
        let shared = classify_429(lookup(&shared), b"{}");
        assert_eq!(
            shared,
            TooMany {
                kind: TooManyKind::Shared,
                retry_after: Duration::from_secs(3)
            }
        );
        assert!(!shared.is_invalid_request());

        let global = classify_429(
            lookup(&[("via", "1.1 google")]),
            br#"{"retry_after": 0.5, "global": true}"#,
        );
        assert_eq!(global.kind, TooManyKind::Global);
    }

    #[test]
    fn a_429_with_requests_left_in_the_bucket_is_a_sublimit() {
        let mut pairs = BUCKET.to_vec();
        pairs[2].1 = "3";
        pairs[3].1 = "15";
        let body = br#"{"retry_after": 500, "global": false}"#;
        assert_eq!(
            classify_429(lookup(&pairs), body),
            TooMany {
                kind: TooManyKind::Sublimit,
                retry_after: Duration::from_secs(500)
            }
        );
        // The scopes that say which limit it is still count.
        for (scope, kind) in [
            ("shared", TooManyKind::Shared),
            ("global", TooManyKind::Global),
        ] {
            let mut pairs = pairs.clone();
            pairs.push(("x-ratelimit-scope", scope));
            assert_eq!(classify_429(lookup(&pairs), body).kind, kind);
        }
    }

    #[test]
    fn headerless_429s_are_sublimits_or_cloudflare_bans() {
        let sublimit = classify_429(
            lookup(&[("via", "1.1 google"), ("cf-ray", "1")]),
            br#"{"retry_after": 120}"#,
        );
        assert_eq!(
            sublimit,
            TooMany {
                kind: TooManyKind::Sublimit,
                retry_after: Duration::from_secs(120)
            }
        );
        let html = classify_429(lookup(&[("cf-ray", "1")]), b"<html>banned</html>");
        assert_eq!(
            html,
            TooMany {
                kind: TooManyKind::Cloudflare,
                retry_after: Duration::from_secs(3600)
            }
        );
        let edge = classify_429(lookup(&[("cf-ray", "1"), ("retry-after", "60")]), b"{}");
        assert_eq!(
            edge,
            TooMany {
                kind: TooManyKind::Cloudflare,
                retry_after: Duration::from_secs(60)
            }
        );
        assert_eq!(
            classify_429(lookup(&[("via", "x")]), b"{}").retry_after,
            Duration::from_secs(5)
        );
    }

    #[test]
    fn the_documented_429s_are_classified() {
        // discord: discord-api-docs topics/rate-limits.mdx, "Exceeding A Rate
        // Limit": the example responses for a user, a resource and a global
        // limit.
        let limits = [
            ("x-ratelimit-limit", "10"),
            ("x-ratelimit-reset", "1470173023.123"),
            ("x-ratelimit-reset-after", "64.57"),
            ("x-ratelimit-bucket", "abcd1234"),
        ];
        let mut user = limits.to_vec();
        user.extend([
            ("retry-after", "65"),
            ("x-ratelimit-remaining", "0"),
            ("x-ratelimit-scope", "user"),
        ]);
        let mut resource = limits.to_vec();
        resource.extend([
            ("retry-after", "1337"),
            ("x-ratelimit-remaining", "9"),
            ("x-ratelimit-scope", "shared"),
        ]);
        let global = [
            ("retry-after", "65"),
            ("x-ratelimit-global", "true"),
            ("x-ratelimit-scope", "global"),
        ];
        let wait = |ms| Duration::from_millis(ms);
        for (headers, body, expected) in [
            (
                &user[..],
                r#"{"message": "You are being rate limited.", "retry_after": 64.57, "global": false}"#,
                TooMany::new(TooManyKind::Bucket, wait(64_570)),
            ),
            (
                &resource[..],
                r#"{"message": "The resource is being rate limited.", "retry_after": 1336.57, "global": false}"#,
                TooMany::new(TooManyKind::Shared, wait(1_336_570)),
            ),
            (
                &global[..],
                r#"{"message": "You are being rate limited.", "retry_after": 64.57, "global": true}"#,
                TooMany::new(TooManyKind::Global, wait(64_570)),
            ),
        ] {
            assert_eq!(classify_429(lookup(headers), body.as_bytes()), expected);
        }
    }

    #[test]
    fn a_shared_429_without_bucket_headers_is_not_an_invalid_request() {
        // discord: discord-api-docs topics/rate-limits.mdx, "Invalid Request
        // Limit": 429s with the scope `shared` are not counted.
        let shared = classify_429(
            lookup(&[("via", "1.1 google"), ("x-ratelimit-scope", "shared")]),
            br#"{"retry_after": 120}"#,
        );
        assert_eq!(
            shared,
            TooMany::new(TooManyKind::Shared, Duration::from_secs(120))
        );
        assert!(!shared.is_invalid_request());
        // An answer of Cloudflare itself stays one.
        let ban = classify_429(lookup(&[("x-ratelimit-scope", "shared")]), b"<html>");
        assert_eq!(ban.kind, TooManyKind::Cloudflare);
    }
}
