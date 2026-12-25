//! Whatever is sent, and however slow the network is: a bucket never gets
//! more requests than it takes, and every request goes in the end.

use std::collections::HashMap;
use std::time::Duration;

use proptest::prelude::*;
use rda_base::time::Mono;

use super::headers::RateLimitHeaders;
use super::state::{Decision, Limiter};
use crate::route::{Major, Method, RouteKey, RouteKind};

/// Two routes that share a bucket, the first one in another channel, and a
/// route with a bucket of its own.
const ROUTES: [(RouteKey, &str, u32, u64); 4] = [
    (route(Method::Post, 1), "messages", 5, 5000),
    (route(Method::Patch, 1), "messages", 5, 5000),
    (route(Method::Post, 2), "messages", 5, 5000),
    (route(Method::Delete, 1), "delete", 1, 700),
];

const fn route(method: Method, channel: u64) -> RouteKey {
    RouteKey {
        method,
        template: "/channels/{channel_id}/messages",
        major: Major::Channel(channel),
    }
}

/// One request a bot wants to make.
#[derive(Clone, Debug)]
struct Wanted {
    route: usize,
    /// Milliseconds after the request before it.
    after: u64,
    /// How long it takes to Discord, and its response back.
    there: u64,
    back: u64,
    /// The caller goes away before it is sent.
    given_up: bool,
}

fn wanted() -> impl Strategy<Value = Wanted> {
    let after = prop_oneof![3 => Just(0), 1 => 0..6000u64];
    let there = prop_oneof![3 => 1..120u64, 1 => 1..3000u64];
    (0..ROUTES.len(), after, there, 1..400u64, 0..8u8).prop_map(
        |(route, after, there, back, chance)| Wanted {
            route,
            after,
            there,
            back,
            given_up: chance == 0,
        },
    )
}

/// What happens to a request next, and when.
#[derive(Clone, Copy, Debug)]
enum Next {
    Ask,
    Arrive,
    Respond { remaining: u32, reset_after: u64 },
    GiveBack,
}

/// Discord's side of a bucket: a window begins with its first request.
#[derive(Default)]
struct Window {
    ends: u64,
    used: u32,
}

fn at(millis: u64) -> Mono {
    Mono::ZERO + Duration::from_millis(millis)
}

fn headers(bucket: &str, limit: u32, remaining: u32, reset_after: u64) -> RateLimitHeaders {
    let (limit, remaining) = (limit.to_string(), remaining.to_string());
    let reset_after = format!("{:.3}", reset_after as f64 / 1000.0);
    RateLimitHeaders::parse(|name| match name {
        "x-ratelimit-bucket" => Some(bucket),
        "x-ratelimit-limit" => Some(&limit),
        "x-ratelimit-remaining" => Some(&remaining),
        "x-ratelimit-reset-after" => Some(&reset_after),
        _ => None,
    })
    .unwrap()
}

/// Sends `all` through a limiter to a Discord that counts; gives when the
/// last one was sent, or why it went wrong.
fn run(all: &[Wanted]) -> Result<u64, TestCaseError> {
    let mut limiter = Limiter::new(1_000_000);
    let mut windows: HashMap<(&str, Major), Window> = HashMap::new();
    // The time, the number of the request and what happens; the request that
    // came first goes first.
    let mut next: Vec<(u64, usize, Next)> = Vec::new();
    // Requests that wait for a response to teach the bucket.
    let mut learning: Vec<usize> = Vec::new();
    let mut time = 0;
    for (index, one) in all.iter().enumerate() {
        time += one.after;
        next.push((time, index, Next::Ask));
    }
    let (mut steps, mut last) = (0, 0);
    while let Some(first) = (0..next.len()).min_by_key(|&i| (next[i].0, next[i].1)) {
        let (now, index, what) = next.swap_remove(first);
        steps += 1;
        prop_assert!(steps < 200 * all.len(), "requests ask again and again");
        let one = &all[index];
        let (key, bucket, limit, window) = ROUTES[one.route];
        match what {
            Next::Ask => match limiter.check(key, RouteKind::Standard, at(now)) {
                Decision::Go if one.given_up => next.push((now + one.there, index, Next::GiveBack)),
                Decision::Go => {
                    last = last.max(now);
                    next.push((now + one.there, index, Next::Arrive));
                }
                Decision::Until(until) => {
                    let until = until.saturating_duration_since(Mono::ZERO).as_millis() as u64;
                    prop_assert!(until > now, "a wait that is over");
                    next.push((until, index, Next::Ask));
                }
                Decision::AfterResponse => learning.push(index),
            },
            Next::Arrive => {
                let there = windows.entry((bucket, key.major)).or_default();
                if now >= there.ends {
                    *there = Window {
                        ends: now + window,
                        used: 0,
                    };
                }
                there.used += 1;
                prop_assert!(there.used <= limit, "a 429 at {now} ms on {key:?}");
                let respond = Next::Respond {
                    remaining: limit - there.used,
                    reset_after: there.ends - now,
                };
                next.push((now + one.back, index, respond));
            }
            Next::Respond {
                remaining,
                reset_after,
            } => {
                let headers = headers(bucket, limit, remaining, reset_after);
                limiter.update(key, RouteKind::Standard, Some(&headers), None, at(now));
                next.extend(learning.drain(..).map(|index| (now, index, Next::Ask)));
            }
            Next::GiveBack => {
                limiter.refund(key, RouteKind::Standard);
                next.extend(learning.drain(..).map(|index| (now, index, Next::Ask)));
            }
        }
    }
    prop_assert!(learning.is_empty(), "requests wait for good");
    Ok(last)
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 2000, failure_persistence: None, max_shrink_iters: 20_000, ..ProptestConfig::default() })]

    #[test]
    fn no_order_of_requests_brings_a_429(all in prop::collection::vec(wanted(), 1..40)) {
        // First once each: nobody can know that two new routes share a bucket.
        let learn = (0..ROUTES.len()).map(|route| Wanted {
            route,
            after: 10_000,
            there: 1,
            back: 1,
            given_up: false,
        });
        let mut all: Vec<_> = learn.chain(all).collect();
        all[ROUTES.len()].after += 10_000;
        run(&all)?;
    }

    #[test]
    fn a_full_bucket_is_used_up_in_every_window(
        count in 1..60usize,
        there in 1..100u64,
        back in 1..100u64,
    ) {
        let one = Wanted { route: 0, after: 0, there, back, given_up: false };
        let last = run(&vec![one; count])?;
        // Five in each window, which the limiter sees end a little later.
        let windows = (count as u64 - 1) / 5;
        prop_assert!(last <= windows * (5000 + there + back) + there + back, "{last} ms");
    }
}
