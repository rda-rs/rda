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
    /// The longest `reset_after` seen: the best estimate of the window.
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
    /// The responses of the new window then only move the end later (see
    /// [`Limiter::update`]).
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
    routes: HashMap<RouteKey, Option<Arc<str>>>,
    buckets: HashMap<(Arc<str>, Major), Bucket>,
    /// Requests that were let through and have no response yet, for routes
    /// that have any. A bucket's `in_flight` is the sum over its routes; a
    /// route whose bucket is unknown has one at most, which teaches it.
    in_flight: HashMap<RouteKey, u32>,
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
            in_flight: HashMap::new(),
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
            match self.routes.get(&key) {
                Some(Some(hash)) => {
                    if let Some(bucket) = self.buckets.get_mut(&(Arc::clone(hash), key.major)) {
                        bucket.refresh(now);
                        if bucket.remaining == 0 {
                            return Decision::Until(bucket.reset_at);
                        }
                        bucket.remaining -= 1;
                        bucket.in_flight += 1;
                    }
                }
                Some(None) => {}
                None => {
                    if self.in_flight.contains_key(&key) {
                        return Decision::AfterResponse;
                    }
                }
            }
            *self.in_flight.entry(key).or_default() += 1;
        }
        if global {
            self.global.used += 1;
        }
        Decision::Go
    }

    /// Counts one request on `key` as no longer in flight on its route;
    /// returns how many others still are, or `None` for a route whose
    /// requests are not counted. The bucket's own count is the caller's.
    fn landed(&mut self, key: RouteKey) -> Option<u32> {
        let Entry::Occupied(mut count) = self.in_flight.entry(key) else {
            return None;
        };
        *count.get_mut() -= 1;
        let others = *count.get();
        if others == 0 {
            count.remove();
        }
        Some(others)
    }

    /// Gives back the slots of a request that got [`Decision::Go`] but was not
    /// sent (its caller went away first).
    pub(crate) fn refund(&mut self, key: RouteKey, kind: RouteKind) {
        let counted = self.landed(key).is_some();
        if kind == RouteKind::Standard {
            self.global.used = self.global.used.saturating_sub(1);
        }
        if let Some(Some(hash)) = self.routes.get(&key)
            && let Some(bucket) = self.buckets.get_mut(&(Arc::clone(hash), key.major))
        {
            bucket.in_flight = bucket.in_flight.saturating_sub(u32::from(counted));
            bucket.remaining = (bucket.remaining + 1).min(bucket.limit);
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
        let counted = self.landed(key);
        let others = counted.unwrap_or(0);
        let known = self.routes.get(&key).cloned();
        let named = headers.and_then(|headers| headers.bucket.as_deref());
        // Only a response with rate limit headers teaches the bucket: a 5xx or a
        // network error leaves the route as it was (unknown routes stay unknown).
        let changed =
            headers.is_some() && known.as_ref().map(|hash| hash.as_deref()) != Some(named);
        let known = known.flatten();
        if let Some(hash) = &known
            && let Some(bucket) = self.buckets.get_mut(&(Arc::clone(hash), key.major))
        {
            // The other requests in flight on this route go with it.
            let gone = u32::from(counted.is_some()) + if changed { others } else { 0 };
            bucket.in_flight = bucket.in_flight.saturating_sub(gone);
        }
        let hash = if changed {
            let hash: Option<Arc<str>> = named.map(Arc::from);
            self.routes.insert(key, hash.clone());
            hash
        } else {
            known
        };
        if let (Some(headers), Some(hash)) = (headers, hash) {
            let reset_at = now + headers.reset_after;
            let bucket = self.buckets.entry((hash, key.major)).or_insert(Bucket {
                limit: headers.limit,
                remaining: headers.remaining,
                reset_at,
                window: headers.reset_after,
                in_flight: 0,
            });
            if changed {
                bucket.in_flight += others;
            }
            bucket.limit = headers.limit;
            bucket.window = bucket.window.max(headers.reset_after);
            if now >= bucket.reset_at {
                // A new window: the response is the newest information, but
                // does not know what has not arrived yet.
                bucket.remaining = headers.remaining.saturating_sub(bucket.in_flight);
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
        self.routes.retain(|key, hash| {
            hash.as_ref()
                .is_some_and(|hash| buckets.contains_key(&(Arc::clone(hash), key.major)))
        });
        self.prune_at = ((self.routes.len() + self.buckets.len()) * 2).max(PRUNE_FLOOR);
    }

    fn close_bucket(&mut self, key: RouteKey, until: Mono) {
        if let Some(Some(hash)) = self.routes.get(&key)
            && let Some(bucket) = self.buckets.get_mut(&(Arc::clone(hash), key.major))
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
