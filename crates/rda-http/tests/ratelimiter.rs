//! The rate limiter task, driven by a paused test clock.

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Wall, ms, secs};
use rda_http::client::Priority;
use rda_http::ratelimit::{AcquireError, RateLimitHeaders, RateLimiter, TooMany, TooManyKind};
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

/// Whether a request got a permit within `max_wait`, and how long that took.
async fn try_for(limiter: &RateLimiter, clock: &TestClock, max_wait: Duration) -> (bool, Duration) {
    let (route, start) = (route(), clock.mono());
    let permit = limiter.acquire(&route, Priority::Realtime, max_wait);
    let granted = permit.await.map(drop).is_ok();
    (granted, clock.mono() - start)
}

#[tokio::test(start_paused = true)]
async fn nobody_waits_longer_than_they_said_behind_others() {
    let (limiter, clock, _tracker) = start();
    let sent = limiter
        .acquire(&route(), Priority::Realtime, secs(1))
        .await
        .unwrap();
    // Waits for the response to the first one, and has time.
    let patient = tokio::spawn({
        let (limiter, clock) = (limiter.clone(), clock.clone());
        async move { try_for(&limiter, &clock, secs(3600)).await }
    });
    tokio::task::yield_now().await;
    let now = Duration::ZERO;
    assert_eq!(try_for(&limiter, &clock, now).await, (false, now));
    assert_eq!(try_for(&limiter, &clock, secs(5)).await, (false, secs(5)));
    assert!(!patient.is_finished());
    sent.complete(Some(headers(1, "1")), None);
    assert_eq!(patient.await.unwrap(), (true, secs(5)));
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

/// Uses up the global window that starts now, on routes of its own.
async fn use_global_window(limiter: &RateLimiter) {
    for id in 10_000..10_050 {
        limiter
            .acquire(&channel_route(id), Priority::Realtime, Duration::ZERO)
            .await
            .unwrap()
            .complete(None, None);
    }
}

/// Asks for a permit on `route` in a task and returns its result.
fn ask(
    limiter: &RateLimiter,
    route: Route,
    max_wait: Duration,
) -> tokio::task::JoinHandle<Result<(), AcquireError>> {
    let limiter = limiter.clone();
    tokio::spawn(async move {
        limiter
            .acquire(&route, Priority::Realtime, max_wait)
            .await
            .map(drop)
    })
}

#[tokio::test(start_paused = true)]
async fn waiters_learn_at_once_that_the_global_gate_opens_too_late() {
    let (limiter, clock, _tracker) = start();
    let sent = limiter
        .acquire(&channel_route(1), Priority::Realtime, Duration::ZERO)
        .await
        .unwrap();
    for id in 10_001..10_050 {
        limiter
            .acquire(&channel_route(id), Priority::Realtime, Duration::ZERO)
            .await
            .unwrap()
            .complete(None, None);
    }
    // One that the window ends too late for, and two that can wait for it.
    let short = ask(&limiter, channel_route(2), ms(400));
    let medium = ask(&limiter, channel_route(3), secs(5));
    let long = ask(&limiter, channel_route(4), secs(60));
    settle().await;
    assert_eq!(
        short.await.unwrap(),
        Err(AcquireError::RateLimited {
            retry_after: secs(1)
        })
    );
    assert!(!medium.is_finished() && !long.is_finished());
    // A global 429 closes the gate for 30 seconds.
    sent.complete(None, Some(TooMany::new(TooManyKind::Global, secs(30))));
    settle().await;
    assert_eq!(
        medium.await.unwrap(),
        Err(AcquireError::RateLimited {
            retry_after: secs(30)
        })
    );
    assert!(!long.is_finished());
    let before = clock.mono();
    long.await.unwrap().unwrap();
    assert_eq!(clock.mono() - before, secs(30));
}

#[tokio::test(start_paused = true)]
async fn a_429_reaches_the_waiters_of_other_routes_in_its_bucket() {
    let (limiter, clock, _tracker) = start();
    let other = || {
        Route::new(
            Method::Patch,
            "/channels/{channel_id}/messages/{message_id}",
            Major::Channel(1),
            RouteKind::Standard,
            "/channels/1/messages/2".to_owned(),
        )
    };
    // Two routes learn that they share one bucket.
    let last = limiter
        .acquire(&route(), Priority::Realtime, Duration::ZERO)
        .await
        .unwrap();
    limiter
        .acquire(&other(), Priority::Realtime, Duration::ZERO)
        .await
        .unwrap()
        .complete(Some(headers(0, "2")), None);
    let short = ask(&limiter, other(), secs(3));
    let long = ask(&limiter, other(), secs(60));
    settle().await;
    assert!(!short.is_finished());
    last.complete(
        Some(headers(0, "2")),
        Some(TooMany::new(TooManyKind::Bucket, secs(20))),
    );
    settle().await;
    assert_eq!(
        short.await.unwrap(),
        Err(AcquireError::RateLimited {
            retry_after: secs(20)
        })
    );
    let before = clock.mono();
    long.await.unwrap().unwrap();
    assert_eq!(clock.mono() - before, secs(20));
}

#[tokio::test(start_paused = true)]
async fn an_abandoned_first_waiter_does_not_hide_the_one_behind_it() {
    let (limiter, _clock, _tracker) = start();
    use_global_window(&limiter).await;
    let abandoned = ask(&limiter, channel_route(1), secs(60));
    settle().await;
    abandoned.abort();
    settle().await;
    // Behind the abandoned one, and in no mood to wait.
    let result = ask(&limiter, channel_route(1), ms(100)).await.unwrap();
    assert_eq!(
        result,
        Err(AcquireError::RateLimited {
            retry_after: secs(1)
        })
    );
}

#[tokio::test(start_paused = true)]
async fn requests_fail_once_the_task_is_gone() {
    let clock = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (limiter, task) = RateLimiter::spawn(&runtime, clock, 50);
    // The first request teaches the bucket, so the second one waits.
    let _first = limiter
        .acquire(&route(), Priority::Realtime, secs(60))
        .await
        .unwrap();
    let waiting = ask(&limiter, route(), secs(60));
    settle().await;
    assert!(!waiting.is_finished());
    task.abort();
    assert_eq!(waiting.await.unwrap(), Err(AcquireError::Unavailable));
    let later = ask(&limiter, channel_route(2), secs(60));
    assert_eq!(later.await.unwrap(), Err(AcquireError::Unavailable));
}

/// The limiter may read a response only when the next request asks: the
/// window still counts from when the response came.
#[tokio::test(start_paused = true)]
async fn a_window_counts_from_its_response_however_late_the_next_request_is() {
    let (limiter, clock, _tracker) = start();
    let route = route();
    limiter
        .acquire(&route, Priority::Realtime, secs(1))
        .await
        .unwrap()
        .complete(Some(headers(0, "2")), None);
    clock.advance(ms(1500)).await;
    let error = limiter
        .acquire(&route, Priority::Realtime, ms(400))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        AcquireError::RateLimited {
            retry_after: ms(500)
        }
    );
    clock.advance(ms(500)).await;
    limiter
        .acquire(&route, Priority::Realtime, Duration::ZERO)
        .await
        .expect("the window is over")
        .complete(None, None);
}

/// Many responses while nobody asks for a permit: every one counts.
#[tokio::test(start_paused = true)]
async fn responses_without_a_next_request_are_all_counted() {
    let (limiter, _clock, _tracker) = start();
    let mut permits = Vec::new();
    for id in 1..=49 {
        let permit = limiter
            .acquire(&channel_route(id), Priority::Realtime, Duration::ZERO)
            .await
            .unwrap();
        permits.push(permit);
    }
    for permit in permits {
        permit.complete(Some(headers(0, "5")), None);
    }
    for id in 1..=49 {
        let error = limiter
            .acquire(&channel_route(id), Priority::Realtime, Duration::ZERO)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            AcquireError::RateLimited {
                retry_after: secs(5)
            }
        );
    }
}

/// The first response to an interaction has three seconds and no limit, so
/// it never depends on the limiter task.
#[tokio::test(start_paused = true)]
async fn an_interaction_callback_goes_without_the_limiter_task() {
    let clock = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (limiter, task) = RateLimiter::spawn(&runtime, clock, 1);
    let callback = Route::new(
        Method::Post,
        "/interactions/{interaction_id}/{interaction_token}/callback",
        Major::None,
        RouteKind::Interaction,
        "/interactions/5/interaction-token/callback".to_owned(),
    );
    let now = || async {
        let mut asking = Box::pin(limiter.acquire(&callback, Priority::Interaction, secs(1)));
        std::future::poll_fn(|cx| std::task::Poll::Ready(asking.as_mut().poll(cx))).await
    };
    for _ in 0..3 {
        let std::task::Poll::Ready(permit) = now().await else {
            panic!("the permit is there at once");
        };
        let global = TooMany::new(TooManyKind::Global, secs(60));
        permit
            .unwrap()
            .complete(Some(headers(0, "60")), Some(global));
    }
    limiter
        .acquire(&route(), Priority::Realtime, Duration::ZERO)
        .await
        .expect("a 429 of an interaction closes nothing for the bot")
        .complete(None, None);

    task.abort();
    settle().await;
    assert!(matches!(now().await, std::task::Poll::Ready(Ok(_))));
}
