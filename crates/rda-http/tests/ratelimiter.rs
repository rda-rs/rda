//! The rate limiter task, driven by a paused test clock.

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Wall, millis, secs};
use rda_http::ratelimit::{AcquireError, RateLimitHeaders, RateLimiter};
use rda_http::route::{Major, Method, Route, RouteKind};
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};

fn route() -> Route {
    Route::new(
        Method::Post,
        "/channels/{channel_id}/messages",
        Major::Channel(1),
        RouteKind::Standard,
        "/channels/1/messages".to_owned(),
    )
}

fn headers(remaining: u32, reset_after: &str) -> RateLimitHeaders {
    let pairs = [
        ("x-ratelimit-bucket", "abc".to_owned()),
        ("x-ratelimit-limit", "2".to_owned()),
        ("x-ratelimit-remaining", remaining.to_string()),
        ("x-ratelimit-reset-after", reset_after.to_owned()),
    ];
    RateLimitHeaders::parse(|name| {
        pairs
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.as_str())
    })
    .unwrap()
}

fn start() -> (RateLimiter, TestClock, TaskTracker) {
    let clock = TestClock::new(Wall::from_unix_millis(0));
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (limiter, _task) = RateLimiter::spawn(&runtime, Arc::new(clock.clone()), 50);
    (limiter, clock, tracker)
}

#[tokio::test(start_paused = true)]
async fn an_unknown_route_waits_for_the_first_response() {
    let (limiter, _clock, _tracker) = start();
    let first = limiter.acquire(&route(), secs(10)).await.unwrap();
    let second = tokio::spawn({
        let limiter = limiter.clone();
        async move { limiter.acquire(&route(), secs(10)).await.map(drop) }
    });
    tokio::task::yield_now().await;
    assert!(
        !second.is_finished(),
        "the second request waits for the first response"
    );
    first.complete(Some(headers(1, "1")), None);
    second.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn an_empty_bucket_waits_for_its_reset_or_rejects_past_max_wait() {
    let (limiter, clock, _tracker) = start();
    let route = route();
    limiter
        .acquire(&route, secs(1))
        .await
        .unwrap()
        .complete(Some(headers(0, "2")), None);
    let start = clock.mono();
    assert_eq!(
        limiter.acquire(&route, secs(1)).await.unwrap_err(),
        AcquireError::RateLimited {
            retry_after: secs(2)
        }
    );
    limiter
        .acquire(&route, secs(5))
        .await
        .unwrap()
        .complete(Some(headers(1, "2")), None);
    assert_eq!(clock.mono() - start, secs(2));
    assert!(
        limiter.acquire(&route, Duration::ZERO).await.is_ok(),
        "one slot is left"
    );
}

#[tokio::test(start_paused = true)]
async fn an_abandoned_request_gives_its_slot_back() {
    let (limiter, clock, _tracker) = start();
    let route = route();
    limiter
        .acquire(&route, secs(1))
        .await
        .unwrap()
        .complete(Some(headers(0, "1")), None);
    // Waits for the reset, then is dropped before it is granted.
    let abandoned = tokio::time::timeout(millis(500), limiter.acquire(&route, secs(5))).await;
    assert!(abandoned.is_err());
    clock.advance(millis(600)).await;
    let a = limiter.acquire(&route, Duration::ZERO).await.unwrap();
    let b = limiter.acquire(&route, Duration::ZERO).await.unwrap();
    drop((a, b));
}

#[tokio::test(start_paused = true)]
async fn the_task_ends_with_the_last_handle() {
    let (limiter, clock, tracker) = start();
    let permit = limiter.acquire(&route(), secs(1)).await.unwrap();
    drop(limiter);
    tokio::task::yield_now().await;
    assert_eq!(tracker.len(), 1, "a permit keeps the task alive");
    drop(permit);
    tracker.shutdown(&clock, secs(1)).await.unwrap();
}
