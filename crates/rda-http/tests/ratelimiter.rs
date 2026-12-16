//! The rate limiter task, driven by a paused test clock.

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Wall, ms, secs};
use rda_http::client::Priority;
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
    let first = limiter
        .acquire(&route(), Priority::Realtime, secs(10))
        .await
        .unwrap();
    let second = tokio::spawn({
        let limiter = limiter.clone();
        async move {
            limiter
                .acquire(&route(), Priority::Realtime, secs(10))
                .await
                .map(drop)
        }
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
        .acquire(&route, Priority::Realtime, secs(1))
        .await
        .unwrap()
        .complete(Some(headers(0, "2")), None);
    let start = clock.mono();
    assert_eq!(
        limiter
            .acquire(&route, Priority::Realtime, secs(1))
            .await
            .unwrap_err(),
        AcquireError::RateLimited {
            retry_after: secs(2)
        }
    );
    limiter
        .acquire(&route, Priority::Realtime, secs(5))
        .await
        .unwrap()
        .complete(Some(headers(1, "2")), None);
    assert_eq!(clock.mono() - start, secs(2));
    assert!(
        limiter
            .acquire(&route, Priority::Realtime, Duration::ZERO)
            .await
            .is_ok(),
        "one slot is left"
    );
}

#[tokio::test(start_paused = true)]
async fn an_abandoned_request_gives_its_slot_back() {
    let (limiter, clock, _tracker) = start();
    let route = route();
    limiter
        .acquire(&route, Priority::Realtime, secs(1))
        .await
        .unwrap()
        .complete(Some(headers(0, "1")), None);
    // Waits for the reset, then is dropped before it is granted.
    let abandoned = tokio::time::timeout(
        ms(500),
        limiter.acquire(&route, Priority::Realtime, secs(5)),
    )
    .await;
    assert!(abandoned.is_err());
    clock.advance(ms(600)).await;
    let a = limiter
        .acquire(&route, Priority::Realtime, Duration::ZERO)
        .await
        .unwrap();
    let b = limiter
        .acquire(&route, Priority::Realtime, Duration::ZERO)
        .await
        .unwrap();
    drop((a, b));
}

#[tokio::test(start_paused = true)]
async fn the_task_ends_with_the_last_handle() {
    let (limiter, clock, tracker) = start();
    let permit = limiter
        .acquire(&route(), Priority::Realtime, secs(1))
        .await
        .unwrap();
    drop(limiter);
    tokio::task::yield_now().await;
    assert_eq!(tracker.len(), 1, "a permit keeps the task alive");
    drop(permit);
    tracker.shutdown(&clock, secs(1)).await.unwrap();
}

fn channel_route(id: u64) -> Route {
    Route::new(
        Method::Post,
        "/channels/{channel_id}/messages",
        Major::Channel(id),
        RouteKind::Standard,
        format!("/channels/{id}/messages"),
    )
}

async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_contended_global_window_is_shared_by_priority() {
    let clock = TestClock::new(Wall::from_unix_millis(0));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (limiter, _task) = RateLimiter::spawn(&runtime, Arc::new(clock.clone()), 10);

    // Use up the first global window.
    let mut held = Vec::new();
    for id in 0..10 {
        held.push(
            limiter
                .acquire(&channel_route(id), Priority::Realtime, secs(60))
                .await
                .unwrap(),
        );
    }

    let granted = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut id = 100;
    for priority in [Priority::Bulk, Priority::Background, Priority::Realtime] {
        for _ in 0..30 {
            id += 1;
            let (limiter, granted, route) = (limiter.clone(), granted.clone(), channel_route(id));
            tokio::spawn(async move {
                let permit = limiter.acquire(&route, priority, secs(60)).await.unwrap();
                granted.lock().unwrap().push((priority, permit));
            });
        }
    }
    settle().await;
    assert!(
        granted.lock().unwrap().is_empty(),
        "the global window is used up"
    );

    clock.advance(secs(1)).await;
    settle().await;
    let count = |p: Priority| {
        granted
            .lock()
            .unwrap()
            .iter()
            .filter(|(q, _)| *q == p)
            .count()
    };
    assert_eq!(
        (
            count(Priority::Realtime),
            count(Priority::Background),
            count(Priority::Bulk)
        ),
        (6, 3, 1),
        "one window goes 60/30/10, although bulk asked first"
    );

    // An interaction-priority request on an ordinary route goes before all of them.
    let urgent = tokio::spawn({
        let limiter = limiter.clone();
        async move {
            limiter
                .acquire(&channel_route(999), Priority::Interaction, secs(60))
                .await
                .map(drop)
        }
    });
    settle().await;
    clock.advance(secs(1)).await;
    settle().await;
    assert!(urgent.is_finished());
    assert_eq!(
        granted.lock().unwrap().len(),
        19,
        "the interaction took one slot of the window"
    );
    drop(held);
}

#[tokio::test(start_paused = true)]
async fn a_grant_dropped_before_it_is_received_is_given_back() {
    let (limiter, _clock, _tracker) = start();
    let route = route();
    // Ask once, let the limiter grant, then drop the future without
    // polling it again: the grant is never received.
    let mut asking = Box::pin(limiter.acquire(&route, Priority::Realtime, secs(10)));
    let first = std::future::poll_fn(|cx| std::task::Poll::Ready(asking.as_mut().poll(cx))).await;
    assert!(first.is_pending());
    settle().await;
    drop(asking);
    settle().await;
    // The unknown route is no longer waiting for a response that never
    // comes: the next request goes without waiting.
    limiter
        .acquire(&route, Priority::Realtime, Duration::ZERO)
        .await
        .expect("the undelivered grant was given back")
        .complete(Some(headers(1, "1")), None);
}
