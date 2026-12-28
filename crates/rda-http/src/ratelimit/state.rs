//! The rate limiter's bookkeeping, without IO or timers.
//!
//! [`Limiter`] decides whether a request may go now, must wait until an
//! instant, or must wait for a response that teaches it the route's bucket.
//! The actor drives it with the clock's current time, so every rule here is
//! tested without sleeping.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Mono;

use super::headers::{RateLimitHeaders, TooMany, TooManyKind};
use crate::route::{Major, RouteKey, RouteKind};

/// The length of the global limit's window.
const GLOBAL_WINDOW: Duration = Duration::from_secs(1);

/// How many learned routes and buckets are kept before expired ones are
/// dropped. Every channel, guild, webhook token, interaction token and
/// OAuth2 user is a major parameter of its own, so without pruning a
/// long-running bot would keep one entry for each forever.
const PRUNE_FLOOR: usize = 4096;

/// What a request has to do before it is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Send now; a slot has been taken.
    Go,
    /// Try again at this instant.
    Until(Mono),
    /// The route's bucket is unknown and another request on it is in flight:
    /// try again when that response arrives.
    AfterResponse,
}

/// One of Discord's buckets for one major parameter.
#[derive(Clone, Copy, Debug)]
struct Bucket {
    limit: u32,
    remaining: u32,
    reset_at: Mono,
    /// Whether `reset_at` is only [`refresh`](Self::refresh)'s guess.
    provisional: bool,
    /// How long a window is: what the last response to the first request of
    /// one said, or the longest `reset_after` seen since.
    window: Duration,
    /// Requests that were let through and have no response yet, on all the
    /// routes that lead here.
    in_flight: u32,
}

impl Bucket {
    /// Refills the bucket when its window has passed.
    ///
    /// The refilled window gets a provisional end one window from now, so
    /// at most `limit` requests go before a response reports the real reset;
    /// without it every later check at the same instant would refill again.
    /// The response to the first request of the new window corrects it, the
    /// others only move the end later (see [`Limiter::update`]).
    ///
    /// Requests still in flight take a slot of the new window: Discord counts
    /// a request when it arrives, so a slow one that left in the old window
    /// may well be the first of the next.
    fn refresh(&mut self, now: Mono) {
        if now >= self.reset_at {
            // A limit of zero (Discord sends none; a proxy might) would
            // otherwise keep the bucket closed for good, as only a response
            // changes the limit.
            self.remaining = self.limit.max(1).saturating_sub(self.in_flight);
            self.reset_at = now + self.window;
            self.provisional = true;
        }
    }
}

/// The global limit: requests per second for the whole bot.
#[derive(Clone, Copy, Debug)]
struct Global {
    per_second: u32,
    window_start: Mono,
    used: u32,
    closed_until: Mono,
}

/// What responses taught about the bucket of a route.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Learned {
    /// Nothing yet: one request at a time goes, until a response tells.
    #[default]
    Unknown,
    /// The route has no bucket.
    NoBucket,
    /// The hash of its bucket.
    Bucket(Arc<str>),
}

impl Learned {
    /// Whether it is what a response naming the bucket `named` teaches.
    fn agrees(&self, named: Option<&str>) -> bool {
        match self {
            Self::Unknown => false,
            Self::NoBucket => named.is_none(),
            Self::Bucket(hash) => named == Some(&**hash),
        }
    }

    fn hash(&self) -> Option<Arc<str>> {
        match self {
            Self::Bucket(hash) => Some(Arc::clone(hash)),
            Self::Unknown | Self::NoBucket => None,
        }
    }
}

/// One route the limiter keeps something about.
#[derive(Debug, Default)]
struct RouteState {
    bucket: Learned,
    /// Requests that were let through and have no response yet. A bucket's
    /// `in_flight` is the sum over its routes.
    in_flight: u32,
}

impl RouteState {
    /// Counts one request as no longer in flight; whether one was.
    fn land(&mut self) -> bool {
        let counted = self.in_flight > 0;
        self.in_flight -= u32::from(counted);
        counted
    }

    /// Whether nothing would be lost by forgetting the route.
    fn is_blank(&self) -> bool {
        self.in_flight == 0 && self.bucket == Learned::Unknown
    }
}

/// The rate limit state of one client.
#[derive(Debug)]
pub(crate) struct Limiter {
    /// The routes that are learned or have requests in flight. Both are in
    /// one map because every request asks for both, and hashing the route
    /// is most of the cost of a lookup.
    routes: HashMap<RouteKey, RouteState>,
    buckets: HashMap<(Arc<str>, Major), Bucket>,
    global: Global,
    /// The number of routes and buckets past which [`prune`](Self::prune)
    /// runs; twice the size left after the last prune, at least
    /// [`PRUNE_FLOOR`], so pruning costs amortised constant time.
    prune_at: usize,
}

impl Limiter {
    /// A limiter allowing `per_second` global requests.
    pub(crate) fn new(per_second: u32) -> Self {
        Self {
            routes: HashMap::new(),
            buckets: HashMap::new(),
            global: Global {
                per_second: per_second.max(1),
                window_start: Mono::ZERO,
                used: 0,
                closed_until: Mono::ZERO,
            },
            prune_at: PRUNE_FLOOR,
        }
    }

    /// When the global limit lets the next request through, or `None` if it
    /// does at `now`. Only [`RouteKind::Standard`] requests count against it.
    pub(crate) fn gate(&self, now: Mono) -> Option<Mono> {
        if now < self.global.closed_until {
            return Some(self.global.closed_until);
        }
        let ends = self.global.window_start + GLOBAL_WINDOW;
        (now < ends && self.global.used >= self.global.per_second).then_some(ends)
    }

    /// Whether a request on `key` may go at `now`. On [`Decision::Go`] the
    /// request's slots are taken; give them back with [`refund`](Self::refund)
    /// if it is not sent after all.
    pub(crate) fn check(&mut self, key: RouteKey, kind: RouteKind, now: Mono) -> Decision {
        let global = kind == RouteKind::Standard;
        if global {
            if let Some(opens) = self.gate(now) {
                return Decision::Until(opens);
            }
            if now >= self.global.window_start + GLOBAL_WINDOW {
                self.global.window_start = now;
                self.global.used = 0;
            }
        }
        if tracks_bucket(key) {
            let route = self.routes.entry(key).or_default();
            match &route.bucket {
                Learned::Bucket(hash) => {
                    if let Some(bucket) = self.buckets.get_mut(&(Arc::clone(hash), key.major)) {
                        bucket.refresh(now);
                        if bucket.remaining == 0 {
                            return Decision::Until(bucket.reset_at);
                        }
                        bucket.remaining -= 1;
                        bucket.in_flight += 1;
                    }
                }
                Learned::NoBucket => {}
                Learned::Unknown => {
                    if route.in_flight > 0 {
                        return Decision::AfterResponse;
                    }
                }
            }
            route.in_flight += 1;
        }
        if global {
            self.global.used += 1;
        }
        Decision::Go
    }

    /// Gives back the slots of a request that got [`Decision::Go`] but was not
    /// sent (its caller went away first).
    pub(crate) fn refund(&mut self, key: RouteKey, kind: RouteKind) {
        if kind == RouteKind::Standard {
            self.global.used = self.global.used.saturating_sub(1);
        }
        let Entry::Occupied(mut route) = self.routes.entry(key) else {
            return;
        };
        let counted = route.get_mut().land();
        if let Some(hash) = route.get().bucket.hash()
            && let Some(bucket) = self.buckets.get_mut(&(hash, key.major))
        {
            bucket.in_flight = bucket.in_flight.saturating_sub(u32::from(counted));
            bucket.remaining = (bucket.remaining + 1).min(bucket.limit);
        }
        if route.get().is_blank() {
            route.remove();
        }
    }

    /// Learns from the response to a request on `key`: its rate limit headers
    /// and, for a 429, its classification. Returns whether the route's bucket
    /// changed, so waiters moved to the new one can be woken.
    pub(crate) fn update(
        &mut self,
        key: RouteKey,
        kind: RouteKind,
        headers: Option<&RateLimitHeaders>,
        too_many: Option<TooMany>,
        now: Mono,
    ) -> bool {
        let route = match self.routes.entry(key) {
            Entry::Occupied(route) => Some(route),
            Entry::Vacant(route) if headers.is_some() => {
                Some(route.insert_entry(RouteState::default()))
            }
            Entry::Vacant(_) => None,
        };
        let mut landed = 0;
        let mut others = 0;
        let mut changed = false;
        let mut hash = None;
        if let Some(mut route) = route {
            let state = route.get_mut();
            landed = u32::from(state.land());
            others = state.in_flight;
            let named = headers.and_then(|headers| headers.bucket.as_deref());
            // Only a response with rate limit headers teaches the bucket: a 5xx or a
            // network error leaves the route as it was (unknown routes stay unknown).
            changed = headers.is_some() && !state.bucket.agrees(named);
            if changed {
                let learned = named.map_or(Learned::NoBucket, |hash| Learned::Bucket(hash.into()));
                if let Learned::Bucket(left) = std::mem::replace(&mut state.bucket, learned)
                    && let Some(bucket) = self.buckets.get_mut(&(left, key.major))
                {
                    // The other requests in flight on this route go with it.
                    bucket.in_flight = bucket.in_flight.saturating_sub(landed + others);
                }
            }
            hash = state.bucket.hash();
            if state.is_blank() {
                route.remove();
            }
        }
        if let (None, Some(hash)) = (headers, &hash)
            && let Some(bucket) = self.buckets.get_mut(&(Arc::clone(hash), key.major))
        {
            bucket.in_flight = bucket.in_flight.saturating_sub(landed);
        }
        if let (Some(headers), Some(hash)) = (headers, hash) {
            let reset_at = now + headers.reset_after;
            let bucket = self.buckets.entry((hash, key.major)).or_insert(Bucket {
                limit: headers.limit,
                remaining: headers.remaining,
                reset_at,
                provisional: false,
                window: headers.reset_after,
                in_flight: 0,
            });
            if changed {
                bucket.in_flight += others;
            } else {
                bucket.in_flight = bucket.in_flight.saturating_sub(landed);
            }
            bucket.limit = headers.limit;
            // The answer to the first request of a window tells exactly how
            // long it is. One long window (Discord changes them, and some
            // limits are longer now and then) must not make all later ones
            // as long. A 429 is about a limit that may be another one.
            let first = too_many.is_none() && headers.remaining.saturating_add(1) >= headers.limit;
            if first {
                bucket.window = headers.reset_after;
            } else if too_many.is_none() {
                bucket.window = bucket.window.max(headers.reset_after);
            }
            if now >= bucket.reset_at {
                // A new window: the response is the newest information, but
                // does not know what has not arrived yet.
                bucket.remaining = headers.remaining.saturating_sub(bucket.in_flight);
                bucket.reset_at = reset_at;
                bucket.provisional = false;
            } else {
                // Responses of one window can arrive out of order: keep the
                // most pessimistic view.
                bucket.remaining = bucket.remaining.min(headers.remaining);
                bucket.reset_at = if first && bucket.provisional {
                    reset_at
                } else {
                    bucket.reset_at.max(reset_at)
                };
                bucket.provisional &= !first;
            }
        }
        if let Some(too_many) = too_many {
            let until = now + too_many.retry_after;
            match too_many.kind {
                // Only bot-authorized requests share the bot's global
                // limit. A global 429 on a webhook or bearer route is
                // another limit (requests without the bot token are
                // limited per IP or per user), so it closes only its route.
                // discord: discord-api-docs topics/rate-limits.mdx
                // (Global Rate Limit).
                TooManyKind::Global if kind == RouteKind::Standard => {
                    self.global.closed_until = self.global.closed_until.max(until)
                }
                TooManyKind::Global => self.close_bucket(key, until),
                TooManyKind::Bucket | TooManyKind::Shared => self.close_bucket(key, until),
                _ => {}
            }
        }
        if self.routes.len() + self.buckets.len() > self.prune_at {
            self.prune(now);
        }
        changed
    }

    /// Drops the buckets whose window has ended and the routes that no
    /// longer lead to a kept bucket.
    ///
    /// A bucket past its reset holds nothing a fresh response would not
    /// teach again, and a dropped route goes back to being learned: one
    /// request at a time until its response names the bucket. So pruning
    /// never lets more requests through than Discord allows; it only costs
    /// the first request on a forgotten route a round trip of waiting.
    /// Buckets closed by a 429 stay until the 429 has run out, and those with
    /// requests in flight until the responses are there.
    fn prune(&mut self, now: Mono) {
        self.buckets
            .retain(|_, bucket| now < bucket.reset_at || bucket.in_flight > 0);
        let buckets = &self.buckets;
        self.routes.retain(|key, route| {
            let kept = route
                .bucket
                .hash()
                .is_some_and(|hash| buckets.contains_key(&(hash, key.major)));
            if !kept {
                route.bucket = Learned::Unknown;
            }
            !route.is_blank()
        });
        self.prune_at = ((self.routes.len() + self.buckets.len()) * 2).max(PRUNE_FLOOR);
    }

    fn close_bucket(&mut self, key: RouteKey, until: Mono) {
        if let Some(hash) = self.routes.get(&key).and_then(|route| route.bucket.hash())
            && let Some(bucket) = self.buckets.get_mut(&(hash, key.major))
        {
            bucket.remaining = 0;
            bucket.reset_at = bucket.reset_at.max(until);
        }
    }
}

/// Whether [`Limiter::update`] makes the next request on `key` wait out a
/// 429 of `too_many`, so a retry asks the limiter and need not wait itself.
/// `has_bucket` is whether the 429 named its bucket (`X-RateLimit-Bucket`).
///
/// The global gate holds only requests counted against the global limit; a
/// bucket closes only when the route tracks one and the 429 named it; a
/// sublimit or a Cloudflare ban closes nothing.
pub(crate) fn limiter_holds_retry(
    key: RouteKey,
    kind: RouteKind,
    too_many: TooManyKind,
    has_bucket: bool,
) -> bool {
    match too_many {
        TooManyKind::Global => kind == RouteKind::Standard,
        TooManyKind::Bucket | TooManyKind::Shared => has_bucket && tracks_bucket(key),
        _ => false,
    }
}

/// Interaction callbacks are not tracked by bucket.
// discord: discord-api-docs interactions/receiving-and-responding.mdx
// (interaction responses are not bound to the bot's rate limits).
fn tracks_bucket(key: RouteKey) -> bool {
    !key.is_interaction_callback()
}

/// Whether [`Limiter::check`] lets every request on `key` go at once and
/// nothing about its responses matters: neither a bucket nor the global
/// limit covers it.
pub(crate) fn is_exempt(key: RouteKey, kind: RouteKind) -> bool {
    kind != RouteKind::Standard && !tracks_bucket(key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::Method;

    const MESSAGES: RouteKey = RouteKey {
        method: Method::Post,
        template: "/channels/{channel_id}/messages",
        major: Major::Channel(1),
    };

    fn at(millis: u64) -> Mono {
        Mono::ZERO + Duration::from_millis(millis)
    }

    fn headers(bucket: &str, limit: u32, remaining: u32, reset_after_ms: u64) -> RateLimitHeaders {
        let pairs = [
            ("x-ratelimit-bucket", bucket.to_owned()),
            ("x-ratelimit-limit", limit.to_string()),
            ("x-ratelimit-remaining", remaining.to_string()),
            (
                "x-ratelimit-reset-after",
                format!("{}", reset_after_ms as f64 / 1000.0),
            ),
        ];
        RateLimitHeaders::parse(|name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.as_str())
        })
        .unwrap()
    }

    fn webhook_route(token: u64) -> RouteKey {
        RouteKey {
            method: Method::Patch,
            template: "/webhooks/{application_id}/{interaction_token}/messages/@original",
            major: Major::Webhook(1, token),
        }
    }

    #[test]
    fn expired_routes_and_buckets_are_pruned() {
        let mut limiter = Limiter::new(50);
        for token in 0..(PRUNE_FLOOR as u64 * 4) {
            let key = webhook_route(token);
            limiter.check(key, RouteKind::Interaction, at(token));
            limiter.update(
                key,
                RouteKind::Interaction,
                Some(&headers("hook", 5, 4, 1000)),
                None,
                at(token),
            );
        }
        let kept = limiter.routes.len() + limiter.buckets.len();
        assert!(
            kept <= PRUNE_FLOOR * 2 + 2,
            "{kept} entries kept for interactions whose buckets expired"
        );
    }

    #[test]
    fn one_long_window_does_not_lengthen_the_later_ones() {
        let mut limiter = Limiter::new(50);
        let kind = RouteKind::Standard;
        let mut answered = |now, remaining, reset_after| {
            let headers = headers("b", 2, remaining, reset_after);
            limiter.check(MESSAGES, kind, at(now));
            limiter.update(MESSAGES, kind, Some(&headers), None, at(now));
        };
        answered(0, 1, 60_000);
        answered(1, 0, 59_999);
        // The next window has the usual five seconds.
        answered(60_000, 1, 5000);
        answered(60_001, 0, 4999);
        assert_eq!(
            limiter.check(MESSAGES, kind, at(60_002)),
            Decision::Until(at(65_000))
        );
        assert_eq!(limiter.check(MESSAGES, kind, at(65_000)), Decision::Go);
        assert_eq!(limiter.check(MESSAGES, kind, at(65_000)), Decision::Go);
        assert_eq!(
            limiter.check(MESSAGES, kind, at(65_000)),
            Decision::Until(at(70_000)),
            "the guess for the window after it is right too"
        );
    }

    #[test]
    fn a_429_does_not_teach_how_long_a_window_is() {
        let mut limiter = Limiter::new(50);
        let kind = RouteKind::Standard;
        limiter.check(MESSAGES, kind, at(0));
        let usual = headers("b", 1, 0, 1000);
        limiter.update(MESSAGES, kind, Some(&usual), None, at(0));
        limiter.check(MESSAGES, kind, at(1000));
        let too_many = TooMany {
            retry_after: Duration::from_secs(60),
            kind: TooManyKind::Bucket,
        };
        let long = headers("b", 1, 0, 60_000);
        limiter.update(MESSAGES, kind, Some(&long), Some(too_many), at(1000));
        assert_eq!(limiter.check(MESSAGES, kind, at(61_000)), Decision::Go);
        assert_eq!(
            limiter.check(MESSAGES, kind, at(61_001)),
            Decision::Until(at(62_000))
        );
    }

    #[test]
    fn a_pruned_route_is_learned_again_one_request_at_a_time() {
        let mut limiter = Limiter::new(50);
        let first = webhook_route(u64::MAX);
        limiter.check(first, RouteKind::Interaction, at(0));
        limiter.update(
            first,
            RouteKind::Interaction,
            Some(&headers("hook", 5, 4, 1000)),
            None,
            at(0),
        );
        limiter.prune(at(5000));
        assert!(limiter.routes.is_empty() && limiter.buckets.is_empty());
        assert_eq!(
            limiter.check(first, RouteKind::Interaction, at(5000)),
            Decision::Go
        );
        assert_eq!(
            limiter.check(first, RouteKind::Interaction, at(5000)),
            Decision::AfterResponse
        );
    }

    #[test]
    fn a_route_pruned_with_a_request_in_flight_waits_for_its_response() {
        let mut limiter = Limiter::new(50);
        let kind = RouteKind::Standard;
        // Learned as a route without a bucket, which pruning forgets.
        let unlimited = RateLimitHeaders {
            bucket: None,
            ..headers("none", 5, 4, 1000)
        };
        limiter.check(MESSAGES, kind, at(0));
        limiter.update(MESSAGES, kind, Some(&unlimited), None, at(0));
        assert_eq!(limiter.check(MESSAGES, kind, at(1)), Decision::Go);
        limiter.prune(at(1));
        assert_eq!(
            limiter.check(MESSAGES, kind, at(2)),
            Decision::AfterResponse,
            "the request in flight teaches the route again"
        );
        assert!(limiter.update(MESSAGES, kind, Some(&unlimited), None, at(3)));
        assert_eq!(limiter.check(MESSAGES, kind, at(4)), Decision::Go);
        assert_eq!(limiter.check(MESSAGES, kind, at(4)), Decision::Go);
    }

    #[test]
    fn nothing_is_kept_about_a_route_that_taught_nothing() {
        let mut limiter = Limiter::new(50);
        let kind = RouteKind::Standard;
        limiter.check(MESSAGES, kind, at(0));
        limiter.update(MESSAGES, kind, None, None, at(1));
        assert!(limiter.routes.is_empty(), "failed without a response");
        limiter.check(MESSAGES, kind, at(2));
        limiter.refund(MESSAGES, kind);
        assert!(limiter.routes.is_empty(), "never sent");
        // A report without a request, such as after a forgotten route.
        limiter.update(MESSAGES, kind, None, None, at(3));
        limiter.refund(MESSAGES, kind);
        assert!(limiter.routes.is_empty());
    }

    #[test]
    fn a_global_429_on_a_webhook_route_leaves_the_bot_gate_open() {
        let mut limiter = Limiter::new(50);
        let hook = RouteKey {
            method: Method::Post,
            template: "/webhooks/{webhook_id}/{webhook_token}",
            major: Major::Webhook(7, 9),
        };
        limiter.check(hook, RouteKind::Webhook, at(0));
        let too_many = TooMany::new(TooManyKind::Global, Duration::from_secs(10));
        limiter.update(hook, RouteKind::Webhook, None, Some(too_many), at(0));
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(1)),
            Decision::Go,
            "the bot's own requests are not held by the webhook's limit"
        );
        limiter.update(MESSAGES, RouteKind::Standard, None, Some(too_many), at(1));
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(2)),
            Decision::Until(at(10_001))
        );
    }

    #[test]
    fn a_bucket_closed_by_a_429_survives_pruning() {
        let mut limiter = Limiter::new(50);
        limiter.check(MESSAGES, RouteKind::Standard, at(0));
        limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("abc", 5, 4, 1000)),
            None,
            at(0),
        );
        limiter.close_bucket(MESSAGES, at(60_000));
        limiter.prune(at(5000));
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(5000)),
            Decision::Until(at(60_000))
        );
    }

    #[test]
    fn unknown_routes_allow_one_request_until_the_bucket_is_learned() {
        let mut limiter = Limiter::new(50);
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(0)),
            Decision::Go
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(0)),
            Decision::AfterResponse
        );
        assert!(limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("abc", 5, 4, 5000)),
            None,
            at(10)
        ));
        for _ in 0..4 {
            assert_eq!(
                limiter.check(MESSAGES, RouteKind::Standard, at(20)),
                Decision::Go
            );
        }
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(20)),
            Decision::Until(at(5010))
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(5010)),
            Decision::Go,
            "the window refilled"
        );
    }

    #[test]
    fn a_refilled_bucket_allows_only_its_limit_until_a_response_arrives() {
        let mut limiter = Limiter::new(1000);
        limiter.check(MESSAGES, RouteKind::Standard, at(0));
        limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("abc", 5, 0, 1000)),
            None,
            at(0),
        );
        let granted = (0..40)
            .filter(|_| limiter.check(MESSAGES, RouteKind::Standard, at(1000)) == Decision::Go)
            .count();
        assert_eq!(granted, 5, "one window's worth after the reset");
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(1000)),
            Decision::Until(at(2000)),
            "the provisional reset is one window later"
        );
        // A response of the new window reports a later real reset, which
        // moves the estimate.
        limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("abc", 5, 4, 1000)),
            None,
            at(1050),
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(2000)),
            Decision::Until(at(2050))
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(2050)),
            Decision::Go
        );
    }

    #[test]
    fn a_failed_first_request_keeps_the_route_unknown() {
        let mut limiter = Limiter::new(50);
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(0)),
            Decision::Go
        );
        assert!(!limiter.update(MESSAGES, RouteKind::Standard, None, None, at(5)));
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(6)),
            Decision::Go
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(6)),
            Decision::AfterResponse
        );
    }

    #[test]
    fn major_parameters_have_separate_buckets() {
        let mut limiter = Limiter::new(50);
        let other = RouteKey {
            major: Major::Channel(2),
            ..MESSAGES
        };
        limiter.check(MESSAGES, RouteKind::Standard, at(0));
        limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("abc", 1, 0, 1000)),
            None,
            at(1),
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(2)),
            Decision::Until(at(1001))
        );
        assert_eq!(
            limiter.check(other, RouteKind::Standard, at(2)),
            Decision::Go,
            "channel 2 is unknown, not limited"
        );
    }

    #[test]
    fn out_of_order_responses_keep_the_pessimistic_view() {
        let mut limiter = Limiter::new(50);
        limiter.check(MESSAGES, RouteKind::Standard, at(0));
        limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("abc", 5, 2, 1000)),
            None,
            at(1),
        );
        limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("abc", 5, 4, 900)),
            None,
            at(2),
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(3)),
            Decision::Go
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(3)),
            Decision::Go
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(3)),
            Decision::Until(at(1001))
        );
    }

    #[test]
    fn refunds_return_slots_of_unsent_requests() {
        let mut limiter = Limiter::new(1);
        limiter.check(MESSAGES, RouteKind::Standard, at(0));
        limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("abc", 1, 1, 1000)),
            None,
            at(1),
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(1100)),
            Decision::Go
        );
        limiter.refund(MESSAGES, RouteKind::Standard);
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(1100)),
            Decision::Go
        );
    }

    #[test]
    fn the_global_limit_spares_interactions_and_closes_on_a_global_429() {
        let mut limiter = Limiter::new(2);
        let callback = RouteKey {
            method: Method::Post,
            template: "/interactions/{interaction_id}/{interaction_token}/callback",
            major: Major::None,
        };
        let me = RouteKey {
            method: Method::Get,
            template: "/users/@me",
            major: Major::None,
        };
        limiter.check(me, RouteKind::Standard, at(0));
        limiter.update(
            me,
            RouteKind::Standard,
            Some(&headers("me", 100, 99, 1000)),
            None,
            at(0),
        );
        assert_eq!(limiter.check(me, RouteKind::Standard, at(0)), Decision::Go);
        assert_eq!(
            limiter.check(me, RouteKind::Standard, at(0)),
            Decision::Until(at(1000))
        );
        assert_eq!(
            limiter.check(callback, RouteKind::Interaction, at(0)),
            Decision::Go
        );
        assert_eq!(
            limiter.check(callback, RouteKind::Interaction, at(0)),
            Decision::Go,
            "callbacks are untracked"
        );
        let global = TooMany {
            kind: TooManyKind::Global,
            retry_after: Duration::from_secs(3),
        };
        limiter.update(me, RouteKind::Standard, None, Some(global), at(1000));
        assert_eq!(
            limiter.check(me, RouteKind::Standard, at(1500)),
            Decision::Until(at(4000))
        );
    }

    #[test]
    fn a_bucket_429_closes_the_bucket_and_hash_changes_are_reported() {
        let mut limiter = Limiter::new(50);
        limiter.check(MESSAGES, RouteKind::Standard, at(0));
        limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("abc", 5, 3, 1000)),
            None,
            at(0),
        );
        let bucket = TooMany {
            kind: TooManyKind::Bucket,
            retry_after: Duration::from_secs(2),
        };
        assert!(!limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("abc", 5, 3, 1000)),
            Some(bucket),
            at(10)
        ));
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(20)),
            Decision::Until(at(2010))
        );
        assert!(limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("xyz", 5, 4, 1000)),
            None,
            at(30)
        ));
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(40)),
            Decision::Go
        );
    }

    #[test]
    fn a_limit_of_zero_does_not_close_a_route_for_good() {
        let mut limiter = Limiter::new(50);
        limiter.check(MESSAGES, RouteKind::Standard, at(0));
        limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("abc", 0, 0, 1000)),
            None,
            at(0),
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(500)),
            Decision::Until(at(1000))
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(1000)),
            Decision::Go,
            "one request asks again after the window"
        );
    }

    #[test]
    fn a_shared_429_closes_the_bucket_for_its_whole_wait() {
        // discord: discord-api-docs topics/rate-limits.mdx, "Example
        // Exceeded Resource Rate Limit Response": requests remain and the
        // window ends long before the resource is free again.
        let mut limiter = Limiter::new(50);
        limiter.check(MESSAGES, RouteKind::Standard, at(0));
        limiter.update(
            MESSAGES,
            RouteKind::Standard,
            Some(&headers("abcd1234", 10, 9, 64_570)),
            Some(TooMany::new(
                TooManyKind::Shared,
                Duration::from_millis(1_336_570),
            )),
            at(0),
        );
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(100_000)),
            Decision::Until(at(1_336_570))
        );
    }
}
