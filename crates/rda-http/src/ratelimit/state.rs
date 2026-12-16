//! The rate limiter's bookkeeping, without IO or timers.
//!
//! [`Limiter`] decides whether a request may go now, must wait until an
//! instant, or must wait for a response that teaches it the route's bucket.
//! The actor drives it with the clock's current time, so every rule here is
//! tested without sleeping.

use std::collections::HashMap;
use std::time::Duration;

use rda_base::time::Mono;

use super::headers::{RateLimitHeaders, TooMany, TooManyKind};
use crate::route::{Major, RouteKey, RouteKind};

/// The length of the global limit's window.
const GLOBAL_WINDOW: Duration = Duration::from_secs(1);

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
    /// The longest `reset_after` seen: the best estimate of the window.
    window: Duration,
}

impl Bucket {
    /// Refills the bucket when its window has passed.
    ///
    /// The refilled window gets a provisional end one window from now, so
    /// at most `limit` requests go before a response reports the real reset;
    /// without it every later check at the same instant would refill again.
    /// The responses of the new window then only move the end later (see
    /// [`Limiter::update`]).
    fn refresh(&mut self, now: Mono) {
        if now >= self.reset_at {
            self.remaining = self.limit;
            self.reset_at = now + self.window;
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

/// The rate limit state of one client.
#[derive(Debug)]
pub(crate) struct Limiter {
    /// Learned route → bucket hash; `None` for routes without a bucket.
    routes: HashMap<RouteKey, Option<String>>,
    buckets: HashMap<(String, Major), Bucket>,
    /// Routes whose bucket is unknown and that have a request in flight.
    learning: HashMap<RouteKey, ()>,
    global: Global,
}

impl Limiter {
    /// A limiter allowing `per_second` global requests.
    pub(crate) fn new(per_second: u32) -> Self {
        Self {
            routes: HashMap::new(),
            buckets: HashMap::new(),
            learning: HashMap::new(),
            global: Global {
                per_second: per_second.max(1),
                window_start: Mono::ZERO,
                used: 0,
                closed_until: Mono::ZERO,
            },
        }
    }

    /// Whether a request on `key` may go at `now`. On [`Decision::Go`] the
    /// request's slots are taken; give them back with [`refund`](Self::refund)
    /// if it is not sent after all.
    pub(crate) fn check(&mut self, key: RouteKey, kind: RouteKind, now: Mono) -> Decision {
        let global = kind == RouteKind::Standard;
        if global {
            if now < self.global.closed_until {
                return Decision::Until(self.global.closed_until);
            }
            if now >= self.global.window_start + GLOBAL_WINDOW {
                self.global.window_start = now;
                self.global.used = 0;
            }
            if self.global.used >= self.global.per_second {
                return Decision::Until(self.global.window_start + GLOBAL_WINDOW);
            }
        }
        if tracks_bucket(key) {
            match self.routes.get(&key) {
                Some(Some(hash)) => {
                    if let Some(bucket) = self.buckets.get_mut(&(hash.clone(), key.major)) {
                        bucket.refresh(now);
                        if bucket.remaining == 0 {
                            return Decision::Until(bucket.reset_at);
                        }
                        bucket.remaining -= 1;
                    }
                }
                Some(None) => {}
                None => {
                    if self.learning.insert(key, ()).is_some() {
                        return Decision::AfterResponse;
                    }
                }
            }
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
        match self.routes.get(&key) {
            Some(Some(hash)) => {
                if let Some(bucket) = self.buckets.get_mut(&(hash.clone(), key.major)) {
                    bucket.remaining = (bucket.remaining + 1).min(bucket.limit);
                }
            }
            Some(None) => {}
            None => {
                self.learning.remove(&key);
            }
        }
    }

    /// Learns from the response to a request on `key`: its rate limit headers
    /// and, for a 429, its classification. Returns whether the route's bucket
    /// changed, so waiters moved to the new one can be woken.
    pub(crate) fn update(
        &mut self,
        key: RouteKey,
        headers: Option<&RateLimitHeaders>,
        too_many: Option<TooMany>,
        now: Mono,
    ) -> bool {
        self.learning.remove(&key);
        let hash = headers.and_then(|headers| headers.bucket.clone());
        // Only a response with rate limit headers teaches the bucket: a 5xx or a
        // network error leaves the route as it was (unknown routes stay unknown).
        let changed = headers.is_some() && self.routes.get(&key) != Some(&hash);
        if changed {
            self.routes.insert(key, hash.clone());
        }
        if let (Some(headers), Some(hash)) = (headers, hash) {
            let reset_at = now + headers.reset_after;
            let bucket = self.buckets.entry((hash, key.major)).or_insert(Bucket {
                limit: headers.limit,
                remaining: headers.remaining,
                reset_at,
                window: headers.reset_after,
            });
            bucket.limit = headers.limit;
            bucket.window = bucket.window.max(headers.reset_after);
            if now >= bucket.reset_at {
                // A new window: the response is the newest information.
                bucket.remaining = headers.remaining;
                bucket.reset_at = reset_at;
            } else {
                // Responses of one window can arrive out of order: keep the
                // most pessimistic view.
                bucket.remaining = bucket.remaining.min(headers.remaining);
                bucket.reset_at = bucket.reset_at.max(reset_at);
            }
        }
        if let Some(too_many) = too_many {
            let until = now + too_many.retry_after;
            match too_many.kind {
                TooManyKind::Global => {
                    self.global.closed_until = self.global.closed_until.max(until)
                }
                TooManyKind::Bucket | TooManyKind::Shared => self.close_bucket(key, until),
                _ => {}
            }
        }
        changed
    }

    fn close_bucket(&mut self, key: RouteKey, until: Mono) {
        if let Some(Some(hash)) = self.routes.get(&key)
            && let Some(bucket) = self.buckets.get_mut(&(hash.clone(), key.major))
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
    !key.template.ends_with("/callback")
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
        assert!(limiter.update(MESSAGES, Some(&headers("abc", 5, 4, 5000)), None, at(10)));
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
        limiter.update(MESSAGES, Some(&headers("abc", 5, 0, 1000)), None, at(0));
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
        limiter.update(MESSAGES, Some(&headers("abc", 5, 4, 1000)), None, at(1050));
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
        assert!(!limiter.update(MESSAGES, None, None, at(5)));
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
        limiter.update(MESSAGES, Some(&headers("abc", 1, 0, 1000)), None, at(1));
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
        limiter.update(MESSAGES, Some(&headers("abc", 5, 2, 1000)), None, at(1));
        limiter.update(MESSAGES, Some(&headers("abc", 5, 4, 900)), None, at(2));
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
        limiter.update(MESSAGES, Some(&headers("abc", 1, 1, 1000)), None, at(1));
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
        limiter.update(me, Some(&headers("me", 100, 99, 1000)), None, at(0));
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
        limiter.update(me, None, Some(global), at(1000));
        assert_eq!(
            limiter.check(me, RouteKind::Standard, at(1500)),
            Decision::Until(at(4000))
        );
    }

    #[test]
    fn a_bucket_429_closes_the_bucket_and_hash_changes_are_reported() {
        let mut limiter = Limiter::new(50);
        limiter.check(MESSAGES, RouteKind::Standard, at(0));
        limiter.update(MESSAGES, Some(&headers("abc", 5, 3, 1000)), None, at(0));
        let bucket = TooMany {
            kind: TooManyKind::Bucket,
            retry_after: Duration::from_secs(2),
        };
        assert!(!limiter.update(
            MESSAGES,
            Some(&headers("abc", 5, 3, 1000)),
            Some(bucket),
            at(10)
        ));
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(20)),
            Decision::Until(at(2010))
        );
        assert!(limiter.update(MESSAGES, Some(&headers("xyz", 5, 4, 1000)), None, at(30)));
        assert_eq!(
            limiter.check(MESSAGES, RouteKind::Standard, at(40)),
            Decision::Go
        );
    }
}
