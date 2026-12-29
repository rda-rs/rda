//! The Http client against a scripted in-memory transport.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall, secs};
use rda_http::api::CreateMessageInteractionCallbackRequest;
use rda_http::client::{Body, Http};
use rda_http::error::{HttpError, codes};
use rda_http::local::{LocalRequest, LocalResponse};
use rda_http::ratelimit::TooManyKind;
use rda_http::route::{Major, Method, Route, RouteKind};
use rda_http::transport::{Transport, TransportError, TransportErrorKind};
use rda_model::id::{ApplicationId, InteractionId, MessageId};
use rda_model::interaction::InteractionCallbackType;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};

type Reply = Result<http::Response<Bytes>, TransportError>;

/// Answers requests from a script and records what it was sent.
#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Reply>>,
    seen: Mutex<Vec<http::Request<Bytes>>>,
}

impl Script {
    fn new(replies: impl IntoIterator<Item = Reply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into_iter().collect()),
            seen: Mutex::default(),
        })
    }
}

impl Transport for Script {
    fn send(&self, request: http::Request<Bytes>) -> BoxFuture<'static, Reply> {
        self.seen.lock().unwrap().push(request);
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("an unscripted request");
        Box::pin(async move { reply })
    }
}

fn response(status: u16, headers: &[(&str, &str)], body: &'static str) -> Reply {
    let mut builder = http::Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    Ok(builder.body(Bytes::from_static(body.as_bytes())).unwrap())
}

fn client(script: &Arc<Script>) -> (Http, TestClock) {
    let clock = TestClock::new(Wall::from_unix_millis(0));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .base_url("https://discord.test/api/v10/")
        .transport(script.clone())
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    (http, clock)
}

fn route(method: Method, kind: RouteKind) -> Route {
    Route::new(
        method,
        "/channels/{channel_id}/messages",
        Major::Channel(1),
        kind,
        "/channels/1/messages".to_owned(),
    )
}

#[tokio::test(start_paused = true)]
async fn requests_carry_url_authorization_and_user_agent() {
    let script = Script::new([response(200, &[], r#"{"id": 7}"#), response(204, &[], "")]);
    let (http, _clock) = client(&script);
    let reply = http
        .request(
            &route(Method::Post, RouteKind::Standard),
            Some(Body::json(&b"{}"[..])),
            secs(1),
        )
        .await
        .unwrap();
    let value = reply.model::<rda_model::raw::RawValue>().unwrap();
    assert_eq!(value.get("id").and_then(|id| id.as_i64()), Some(7));
    http.request(&route(Method::Get, RouteKind::Webhook), None, secs(1))
        .await
        .unwrap();
    let seen = script.seen.lock().unwrap();
    assert_eq!(
        seen[0].uri(),
        "https://discord.test/api/v10/channels/1/messages"
    );
    assert_eq!(seen[0].headers()["authorization"], "Bot abc.def");
    assert!(seen[0].headers()["authorization"].is_sensitive());
    assert_eq!(seen[0].headers()["content-type"], "application/json");
    assert!(
        seen[0].headers()["user-agent"]
            .to_str()
            .unwrap()
            .starts_with("DiscordBot (")
    );
    assert!(
        !seen[1].headers().contains_key("authorization"),
        "webhook routes carry no bot token"
    );
}

#[tokio::test(start_paused = true)]
async fn the_latest_date_header_is_kept_with_its_arrival() {
    let script = Script::new([
        response(200, &[("date", "Sun, 06 Nov 1994 08:49:37 GMT")], "{}"),
        response(200, &[("date", "not a date")], "{}"),
    ]);
    let (http, clock) = client(&script);
    assert_eq!(http.server_date(), None);
    let get = route(Method::Get, RouteKind::Standard);
    http.request(&get, None, secs(1)).await.unwrap();
    let first = http.server_date().unwrap();
    assert_eq!(first.date, Wall::from_unix_millis(784_111_777_000));
    assert_eq!(first.received, clock.mono());
    clock.sleep(secs(1)).await;
    http.request(&get, None, secs(1)).await.unwrap();
    assert_eq!(
        http.server_date(),
        Some(first),
        "an unreadable date is skipped"
    );
}

#[tokio::test(start_paused = true)]
async fn a_bucket_429_is_retried_after_its_wait() {
    let limited = [
        ("x-ratelimit-bucket", "abc"),
        ("x-ratelimit-limit", "5"),
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-after", "2"),
        ("via", "1.1 google"),
    ];
    let script = Script::new([
        response(429, &limited, r#"{"retry_after": 2}"#),
        response(200, &[], "{}"),
    ]);
    let (http, clock) = client(&script);
    let start = clock.mono();
    http.request(&route(Method::Post, RouteKind::Standard), None, secs(5))
        .await
        .unwrap();
    assert_eq!(clock.mono() - start, secs(2));
    assert_eq!(script.seen.lock().unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn follow_ups_wait_for_their_bucket_and_the_first_answer_does_not() {
    let empty = [
        ("x-ratelimit-bucket", "abc"),
        ("x-ratelimit-limit", "5"),
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-after", "2"),
        ("via", "1.1 google"),
    ];
    let script = Script::new([
        response(204, &empty, ""),
        response(204, &[], ""),
        response(204, &[], ""),
        response(429, &empty, r#"{"retry_after": 2}"#),
    ]);
    let (http, clock) = client(&script);
    let start = clock.mono();
    let follow_up = || {
        let (application, message) = (ApplicationId::new(1).unwrap(), MessageId::new(2).unwrap());
        http.api()
            .delete_followup_message(application, "token", message)
    };
    follow_up().await.unwrap();
    let (second, third) = tokio::join!(follow_up(), follow_up());
    second.unwrap();
    third.unwrap();
    assert!(clock.mono() - start >= secs(2));

    let before = clock.mono();
    let kind = InteractionCallbackType::DeferredChannelMessageWithSource;
    let answer = CreateMessageInteractionCallbackRequest::new(kind);
    let first_answer = http
        .api()
        .create_interaction_response(InteractionId::new(3).unwrap(), "token", answer)
        .await;
    assert!(matches!(first_answer, Err(HttpError::RateLimited { .. })));
    assert_eq!(clock.mono(), before);
}

#[tokio::test(start_paused = true)]
async fn a_sublimit_429_is_retried_after_its_wait_within_max_wait() {
    // No rate limit headers and a JSON body: a sublimit, which the limiter
    // knows nothing about.
    let sublimit = || {
        response(
            429,
            &[("via", "1.1 google")],
            r#"{"message": "You are being rate limited.", "retry_after": 2, "global": false}"#,
        )
    };
    let script = Script::new([sublimit(), response(200, &[], "{}"), sublimit()]);
    let (http, clock) = client(&script);
    let start = clock.mono();
    http.request(&route(Method::Patch, RouteKind::Standard), None, secs(5))
        .await
        .unwrap();
    assert_eq!(clock.mono() - start, secs(2), "the retry waited");
    let error = http
        .request(&route(Method::Patch, RouteKind::Standard), None, secs(1))
        .await
        .unwrap_err();
    assert!(
        matches!(error, HttpError::RateLimited { retry_after, .. } if retry_after == secs(2)),
        "{error}"
    );
    assert_eq!(clock.mono() - start, secs(2), "no wait past max_wait");
    assert_eq!(
        script.seen.lock().unwrap().len(),
        3,
        "no retry past max_wait"
    );
}

#[tokio::test(start_paused = true)]
async fn a_limit_with_a_code_of_its_own_is_told_in_the_error() {
    let daily = response(
        429,
        &[("via", "1.1 google")],
        r#"{"message": "Max number of daily application command creates has been reached (200)",
            "code": 30034, "retry_after": 40000.5, "global": false}"#,
    );
    let (http, _clock) = client(&Script::new([daily]));
    let route = route(Method::Post, RouteKind::Standard);
    let error = http.request(&route, None, secs(5)).await.unwrap_err();
    assert_eq!(error.code(), Some(codes::MAX_DAILY_COMMAND_CREATES));
    assert!(error.to_string().contains("daily"), "{error}");
    let HttpError::RateLimited {
        kind, retry_after, ..
    } = error
    else {
        panic!("{error}");
    };
    assert_eq!(kind, Some(TooManyKind::Sublimit));
    assert_eq!(retry_after, Duration::from_millis(40_000_500));
}

#[tokio::test(start_paused = true)]
async fn a_global_429_on_a_webhook_route_is_waited_out_by_the_client() {
    let global = [
        ("x-ratelimit-global", "true"),
        ("x-ratelimit-scope", "global"),
        ("via", "1.1 google"),
    ];
    let script = Script::new([
        response(429, &global, r#"{"retry_after": 3, "global": true}"#),
        response(200, &[], "{}"),
    ]);
    let (http, clock) = client(&script);
    let start = clock.mono();
    http.request(&route(Method::Post, RouteKind::Webhook), None, secs(5))
        .await
        .unwrap();
    assert_eq!(clock.mono() - start, secs(3));
}

#[tokio::test(start_paused = true)]
async fn reject_on_ratelimit_fails_instead_of_retrying() {
    let limited = [
        ("x-ratelimit-bucket", "abc"),
        ("x-ratelimit-limit", "5"),
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-after", "2"),
        ("via", "1.1 google"),
    ];
    let script = Script::new([
        response(429, &limited, r#"{"retry_after": 2}"#),
        response(200, &[], "{}"),
    ]);
    let (http, clock) = client(&script);
    let start = clock.mono();
    let result = rda_http::request::Request::<rda_http::client::RawResponse>::new(
        &http,
        route(Method::Post, RouteKind::Standard),
    )
    .reject_on_ratelimit()
    .await;
    assert!(
        matches!(result, Err(HttpError::RateLimited { .. })),
        "{result:?}"
    );
    assert_eq!(clock.mono(), start, "it did not wait");
    assert_eq!(script.seen.lock().unwrap().len(), 1, "no second try");
}

#[tokio::test(start_paused = true)]
async fn server_errors_are_retried_only_for_idempotent_methods() {
    let script = Script::new([
        response(502, &[], ""),
        response(200, &[], "{}"),
        response(502, &[], ""),
    ]);
    let (http, _clock) = client(&script);
    http.request(&route(Method::Get, RouteKind::Standard), None, secs(1))
        .await
        .unwrap();
    let error = http
        .request(&route(Method::Post, RouteKind::Standard), None, secs(1))
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(502));
}

#[tokio::test(start_paused = true)]
async fn a_post_that_is_safe_to_repeat_is_retried() {
    let failed = || Err(TransportError::new(TransportErrorKind::Connect, None));
    let script = Script::new([failed(), response(503, &[], ""), response(200, &[], "{}")]);
    let (http, _clock) = client(&script);
    let post = |http| {
        rda_http::request::Request::<rda_http::client::RawResponse>::new(
            http,
            route(Method::Post, RouteKind::Standard),
        )
    };
    post(&http).idempotent().await.unwrap();
    assert_eq!(script.seen.lock().unwrap().len(), 3);
    // A request that never left is repeated in any case, so this one timed
    // out.
    let timed_out = Err(TransportError::new(TransportErrorKind::Timeout, None));
    script.replies.lock().unwrap().push_back(timed_out);
    let error = post(&http).idempotent().idempotent_if(false).await;
    assert!(matches!(error, Err(HttpError::Transport { .. })));
    assert_eq!(script.seen.lock().unwrap().len(), 4, "sent once");
}

#[tokio::test(start_paused = true)]
async fn connection_errors_are_retried_for_idempotent_methods() {
    let failed = || Err(TransportError::new(TransportErrorKind::Connect, None));
    let script = Script::new([failed(), failed(), failed()]);
    let (http, _clock) = client(&script);
    let error = http
        .request(&route(Method::Delete, RouteKind::Standard), None, secs(1))
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::Transport { .. }), "{error}");
    assert_eq!(
        script.seen.lock().unwrap().len(),
        3,
        "three attempts in all"
    );
}

#[tokio::test(start_paused = true)]
async fn a_post_that_never_left_is_retried_and_one_that_may_have_is_not() {
    let failed = |kind| Err(TransportError::new(kind, None));
    let script = Script::new([
        failed(TransportErrorKind::Connect),
        response(200, &[], "{}"),
        failed(TransportErrorKind::Timeout),
    ]);
    let (http, _clock) = client(&script);
    let post = route(Method::Post, RouteKind::Standard);
    http.request(&post, None, secs(1)).await.unwrap();
    http.request(&post, None, secs(1)).await.unwrap_err();
    assert_eq!(script.seen.lock().unwrap().len(), 3, "no fourth request");
}

#[tokio::test(start_paused = true)]
async fn a_ban_also_stops_a_request_that_waits_for_its_bucket() {
    let used_up = [
        ("x-ratelimit-bucket", "abc"),
        ("x-ratelimit-limit", "1"),
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-after", "2"),
    ];
    let script = Script::new([
        response(200, &used_up, "{}"),
        response(429, &[("cf-ray", "1"), ("retry-after", "600")], "<html>"),
    ]);
    let (http, clock) = client(&script);
    let get = route(Method::Get, RouteKind::Standard);
    http.request(&get, None, secs(5)).await.unwrap();
    let waiting = tokio::spawn({
        let http = http.clone();
        async move { http.request(&get, None, secs(5)).await }
    });
    clock.sleep(secs(1)).await;
    // Another route, which does not wait for the used-up bucket.
    let other = Route::new(
        Method::Get,
        "/users/@me",
        Major::None,
        RouteKind::Standard,
        "/users/@me".to_owned(),
    );
    let ban = http.request(&other, None, secs(5)).await;
    assert!(matches!(ban, Err(HttpError::CloudflareBan { .. })));
    let refused = waiting.await.unwrap().unwrap_err();
    assert!(
        matches!(refused, HttpError::CloudflareBan { retry_after, .. } if retry_after < secs(600)),
        "{refused}"
    );
    assert_eq!(script.seen.lock().unwrap().len(), 2, "it was never sent");
}

#[tokio::test(start_paused = true)]
async fn cloudflare_bans_and_discord_errors_are_reported() {
    let script = Script::new([
        response(429, &[("cf-ray", "1"), ("retry-after", "600")], "<html>"),
        response(204, &[], ""),
        response(404, &[], r#"{"message": "Unknown Channel", "code": 10003}"#),
    ]);
    let (http, clock) = client(&script);
    let ban = http
        .request(&route(Method::Get, RouteKind::Standard), None, secs(1))
        .await
        .unwrap_err();
    assert!(
        matches!(ban, HttpError::CloudflareBan { retry_after, .. } if retry_after == Duration::from_secs(600))
    );
    // During the ban, only interaction responses are sent.
    clock.advance(secs(100)).await;
    for kind in [RouteKind::Standard, RouteKind::Webhook] {
        let refused = http
            .request(&route(Method::Get, kind), None, secs(1))
            .await
            .unwrap_err();
        assert!(
            matches!(refused, HttpError::CloudflareBan { retry_after, .. } if retry_after == secs(500)),
            "{refused}"
        );
    }
    assert_eq!(script.seen.lock().unwrap().len(), 1, "nothing was sent");
    http.request(&route(Method::Post, RouteKind::Interaction), None, secs(1))
        .await
        .unwrap();
    clock.advance(secs(500)).await;
    let missing = http
        .request(&route(Method::Get, RouteKind::Standard), None, secs(1))
        .await
        .unwrap_err();
    assert_eq!((missing.status(), missing.code()), (Some(404), Some(10003)));
    assert_eq!(
        missing.to_string(),
        "GET /channels/{channel_id}/messages failed with HTTP 404: Unknown Channel (code 10003)"
    );
}

#[tokio::test(start_paused = true)]
async fn a_401_confirmed_by_users_me_stops_all_bot_requests() {
    let script = Script::new([
        response(401, &[], r#"{"message": "401: Unauthorized", "code": 0}"#),
        response(401, &[], ""),
    ]);
    let (http, _clock) = client(&script);
    let error = http
        .request(&route(Method::Get, RouteKind::Standard), None, secs(1))
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::Unauthorized { .. }), "{error}");
    let again = http
        .request(&route(Method::Get, RouteKind::Standard), None, secs(1))
        .await
        .unwrap_err();
    assert!(matches!(again, HttpError::Unauthorized { .. }));
    let seen = script.seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "the later request was not sent");
    assert_eq!(seen[1].uri().path(), "/api/v10/users/@me");
}

/// Like [`Script`], but `GET /users/@me` never answers.
struct SilentMe(Arc<Script>);

impl Transport for SilentMe {
    fn send(&self, request: http::Request<Bytes>) -> BoxFuture<'static, Reply> {
        if request.uri().path().ends_with("/users/@me") {
            self.0.seen.lock().unwrap().push(request);
            return Box::pin(std::future::pending());
        }
        self.0.send(request)
    }
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_401_check_releases_the_requests_it_held() {
    let script = Script::new([response(401, &[], ""), response(200, &[], "{}")]);
    let clock = TestClock::new(Wall::from_unix_millis(0));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .base_url("https://discord.test/api/v10/")
        .transport(Arc::new(SilentMe(script.clone())))
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    // POST, so the requests are not coalesced into the leader's.
    let request = |http: Http| async move {
        http.request(&route(Method::Post, RouteKind::Standard), None, secs(1))
            .await
    };
    // Gets the 401 and starts the check, which never gets an answer.
    let leader = tokio::spawn(request(http.clone()));
    settle().await;
    let held = tokio::spawn(request(http.clone()));
    settle().await;
    assert!(!held.is_finished(), "held while the token is checked");
    leader.abort();
    settle().await;
    assert!(held.is_finished(), "released when the check was cancelled");
    held.await.unwrap().unwrap();
    // Later requests are not held either.
    script
        .replies
        .lock()
        .unwrap()
        .push_back(response(200, &[], "{}"));
    let start = clock.mono();
    request(http).await.unwrap();
    assert_eq!(clock.mono(), start);
}

async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_401_on_one_route_with_a_working_token_fails_only_that_request() {
    use rda_base::metrics::{self, Registry};

    let script = Script::new([
        response(401, &[], ""),
        response(200, &[], "{}"),
        response(200, &[], "{}"),
        // A check without a clear answer proves no mismatch.
        response(401, &[], ""),
        response(503, &[], ""),
    ]);
    let (http, _clock) = client(&script);
    let registry = Arc::new(Registry::new());
    assert!(http.attach_metrics(registry.clone()));
    let mismatches = || {
        registry.value(
            metrics::REST_AUTH_MISMATCH_TOTAL,
            &["/channels/{channel_id}/messages"],
        )
    };
    let error = http
        .request(&route(Method::Get, RouteKind::Standard), None, secs(1))
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(401));
    assert_eq!(mismatches(), Some(1.0));
    http.request(&route(Method::Get, RouteKind::Standard), None, secs(1))
        .await
        .unwrap();
    let error = http
        .request(&route(Method::Get, RouteKind::Standard), None, secs(1))
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(401));
    assert_eq!(mismatches(), Some(1.0));
}

#[tokio::test(start_paused = true)]
async fn the_brake_stops_requests_near_the_invalid_request_limit() {
    let script = Script::new(
        (0..19).map(|_| response(403, &[], r#"{"message": "Missing Access", "code": 50001}"#)),
    );
    let clock = TestClock::new(Wall::from_unix_millis(0));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(script.clone())
        .invalid_request_limit(20)
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    for _ in 0..19 {
        let error = http
            .request(&route(Method::Get, RouteKind::Standard), None, secs(1))
            .await
            .unwrap_err();
        assert_eq!(error.code(), Some(50001));
    }
    let braked = http
        .request(&route(Method::Get, RouteKind::Standard), None, secs(1))
        .await
        .unwrap_err();
    assert!(
        matches!(braked, HttpError::InvalidRequestBrake { count: 19, .. }),
        "{braked}"
    );
    assert_eq!(http.brake_level(), rda_http::ratelimit::BrakeLevel::Brake);
}

#[tokio::test(start_paused = true)]
async fn requests_429s_retries_and_bans_are_counted_by_route_template() {
    use rda_base::metrics::{self, Registry};

    let limited = [
        ("x-ratelimit-bucket", "abc"),
        ("x-ratelimit-limit", "5"),
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-after", "1"),
        ("x-ratelimit-scope", "user"),
        ("via", "1.1 google"),
    ];
    let script = Script::new([
        response(429, &limited, r#"{"retry_after": 1}"#),
        response(200, &[], "{}"),
        response(404, &[], r#"{"code": 10003, "message": "Unknown Channel"}"#),
        response(429, &[("retry-after", "60")], "error code: 1015"),
    ]);
    let (http, _clock) = client(&script);
    assert!(http.metrics().is_none(), "no sink unless one is given");
    let registry = Arc::new(Registry::new());
    assert!(http.attach_metrics(registry.clone()));
    assert!(
        !http.attach_metrics(Arc::new(Registry::new())),
        "the first sink stays"
    );
    let post = route(Method::Post, RouteKind::Standard);
    http.request(&post, None, secs(5)).await.unwrap();
    let get = route(Method::Get, RouteKind::Standard);
    assert!(http.request(&get, None, secs(5)).await.is_err());
    assert!(matches!(
        http.request(&post, None, secs(5)).await,
        Err(HttpError::CloudflareBan { .. })
    ));

    let template = "/channels/{channel_id}/messages";
    let value = |name, labels: &[&str]| registry.value(name, labels).unwrap_or(0.0);
    assert_eq!(
        value(metrics::REST_REQUESTS_TOTAL, &[template, "POST", "429"]),
        2.0
    );
    assert_eq!(
        value(metrics::REST_REQUESTS_TOTAL, &[template, "POST", "200"]),
        1.0
    );
    assert_eq!(
        value(metrics::REST_REQUESTS_TOTAL, &[template, "GET", "404"]),
        1.0
    );
    assert_eq!(value(metrics::REST_429_TOTAL, &["user"]), 1.0);
    assert_eq!(value(metrics::REST_429_TOTAL, &["cloudflare"]), 1.0);
    assert_eq!(value(metrics::CLOUDFLARE_BAN_TOTAL, &[]), 1.0);
    assert_eq!(value(metrics::REST_RETRIES_TOTAL, &[]), 1.0);
    assert_eq!(
        value(metrics::REST_REQUEST_DURATION_SECONDS, &[template]),
        4.0,
        "one duration per response"
    );
    assert_eq!(
        value(metrics::REST_RATELIMIT_WAIT_SECONDS, &["realtime"]),
        4.0,
        "one wait per attempt"
    );
    assert_eq!(
        http.invalid_requests(),
        2,
        "the two 429s; a 404 is not an invalid request"
    );
}

#[tokio::test(start_paused = true)]
async fn responses_report_the_rate_limit_waits_and_429s_they_absorbed() {
    let limited = [
        ("x-ratelimit-bucket", "abc"),
        ("x-ratelimit-limit", "5"),
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-after", "2"),
        ("via", "1.1 google"),
    ];
    let script = Script::new([
        response(429, &limited, r#"{"retry_after": 2}"#),
        // A sublimit: no rate limit headers, a JSON body.
        response(
            429,
            &[("via", "1.1 google")],
            r#"{"message": "You are being rate limited.", "retry_after": 0.5, "global": false}"#,
        ),
        response(200, &[], "{}"),
        response(200, &[], "{}"),
    ]);
    let (http, _clock) = client(&script);
    let response = http
        .request(&route(Method::Post, RouteKind::Standard), None, secs(5))
        .await
        .unwrap();
    let stats = response.rate_limit();
    assert_eq!(stats.too_many_requests, 2);
    assert_eq!(stats.sublimits, 1);
    assert_eq!(stats.attempts, 3);
    assert!(stats.waited >= secs(2), "{stats:?}");
    assert!(stats.was_limited(secs(10)));

    let response = http
        .request(&route(Method::Post, RouteKind::Standard), None, secs(5))
        .await
        .unwrap();
    let stats = response.rate_limit();
    assert_eq!((stats.too_many_requests, stats.attempts), (0, 1));
    assert!(!stats.was_limited(secs(5)), "{stats:?}");
}

#[tokio::test(start_paused = true)]
async fn send_with_stats_reports_failed_requests_too() {
    let limited = || {
        response(
            429,
            &[
                ("x-ratelimit-bucket", "abc"),
                ("x-ratelimit-limit", "5"),
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset-after", "1"),
                ("via", "1.1 google"),
            ],
            r#"{"retry_after": 1}"#,
        )
    };
    let script = Script::new([limited(), limited(), limited(), response(200, &[], "{}")]);
    let (http, _clock) = client(&script);
    let (result, stats) = rda_http::request::Request::<rda_http::client::Response<()>>::new(
        &http,
        route(Method::Post, RouteKind::Standard),
    )
    .max_wait(secs(30))
    .send_with_stats()
    .await;
    assert!(
        matches!(result, Err(HttpError::RateLimited { .. })),
        "{result:?}"
    );
    assert_eq!((stats.too_many_requests, stats.attempts), (3, 3));
    assert_eq!(stats.sublimits, 0);
    assert!(stats.waited >= secs(2), "{stats:?}");

    // The typed response carries the same numbers as the raw one.
    let (result, stats) = rda_http::request::Request::<rda_http::client::Response<()>>::new(
        &http,
        route(Method::Post, RouteKind::Standard),
    )
    .send_with_stats()
    .await;
    let response = result.unwrap();
    assert_eq!(response.rate_limit(), stats);
    assert_eq!(stats.attempts, 1);
}

#[tokio::test(start_paused = true)]
async fn retries_of_all_requests_together_are_capped() {
    // More server errors than the requests below can use.
    let script = Script::new((0..120).map(|_| response(502, &[], "")));
    let clock = TestClock::new(Wall::from_unix_millis(0));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .base_url("https://discord.test/api/v10/")
        .transport(script.clone())
        // Without breakers, which would stop the retries first.
        .without_circuit_breakers()
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    // Thirty reads fail at once; each would be retried twice, sixty
    // retries in all, but a quiet client may retry fifty times in ten
    // seconds.
    // Different channels, so they are neither coalesced nor queued
    // behind one bucket.
    let requests: Vec<_> = (1..=30)
        .map(|channel| {
            let http = http.clone();
            let route = Route::new(
                Method::Get,
                "/channels/{channel_id}/messages",
                Major::Channel(channel),
                RouteKind::Standard,
                format!("/channels/{channel}/messages"),
            );
            tokio::spawn(async move { http.request(&route, None, secs(5)).await })
        })
        .collect();
    for request in requests {
        let error = request.await.unwrap().unwrap_err();
        assert_eq!(error.status(), Some(502));
    }
    assert_eq!(script.seen.lock().unwrap().len(), 30 + 50);
}

#[tokio::test]
async fn build_default_runs_on_the_current_runtime() {
    let script = Script::new([response(200, &[], r#"{"id": 7}"#)]);
    let http = Http::builder(Token::new("abc.def").unwrap())
        .base_url("https://discord.test/api/v10")
        .transport(script.clone())
        .build_default()
        .unwrap();
    http.request(&route(Method::Get, RouteKind::Standard), None, secs(1))
        .await
        .unwrap();
    assert_eq!(script.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn new_needs_only_a_token() {
    let http = Http::new(Token::new("abc.def").unwrap());
    assert_eq!(http.invalid_requests(), 0);
    assert!(http.dry_run().is_none());
}

#[tokio::test(start_paused = true)]
async fn raw_requests_on_known_paths_use_the_operations_route() {
    let script = Script::new([response(204, &[], "")]);
    let (http, _clock) = client(&script);
    let request = http.raw(Method::Delete, "/channels/7/messages/9");
    assert_eq!(
        request.route().template(),
        "/channels/{channel_id}/messages/{message_id}"
    );
    assert_eq!(request.route().major(), Major::Channel(7));
    let response = request.reason("Cleaning up").await.unwrap();
    assert_eq!(response.status(), 204);
    let seen = script.seen.lock().unwrap();
    assert_eq!(seen[0].method(), "DELETE");
    assert_eq!(
        seen[0].uri(),
        "https://discord.test/api/v10/channels/7/messages/9"
    );
    assert_eq!(seen[0].headers()["authorization"], "Bot abc.def");
    assert_eq!(seen[0].headers()["x-audit-log-reason"], "Cleaning%20up");
}

#[tokio::test(start_paused = true)]
async fn raw_webhook_requests_go_without_the_bot_token_and_a_401_leaves_it_alone() {
    // Only one reply is scripted: a bot-token check (`GET /users/@me`)
    // after the 401 would find none and fail the test.
    let script = Script::new([response(
        401,
        &[],
        r#"{"message": "Invalid Webhook Token", "code": 50027}"#,
    )]);
    let (http, _clock) = client(&script);
    let request = http.raw(Method::Post, "/webhooks/4/webhook-secret");
    assert_eq!(request.route().kind(), RouteKind::Webhook);
    let error = request.await.unwrap_err();
    assert!(
        !matches!(error, HttpError::Unauthorized { .. }),
        "{error:?}"
    );
    let seen = script.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(!seen[0].headers().contains_key("authorization"));
}

#[tokio::test(start_paused = true)]
async fn raw_requests_on_unknown_paths_get_a_fallback_route_and_429s_still_wait() {
    let limited = [
        ("x-ratelimit-bucket", "new"),
        ("x-ratelimit-limit", "1"),
        ("x-ratelimit-remaining", "0"),
        ("x-ratelimit-reset-after", "3"),
    ];
    let script = Script::new([
        response(429, &limited, r#"{"retry_after": 3}"#),
        response(200, &[], r#"{"answer": 42}"#),
    ]);
    let (http, clock) = client(&script);
    let request = http
        .raw(Method::Post, "/guilds/5/brand-new")
        .query("dry", true)
        .json(&serde_json::json!({ "on": true }))
        .header(
            http::HeaderName::from_static("x-new-option"),
            http::HeaderValue::from_static("1"),
        );
    assert_eq!(
        request.route().template(),
        "/guilds/{guild_id}/{unrecognized}"
    );
    assert_eq!(request.route().major(), Major::Guild(5));
    let start = clock.mono();
    let response = request.await.unwrap();
    assert_eq!(clock.mono() - start, secs(3), "the 429's wait was kept");
    let value: serde_json::Value = response.json().unwrap();
    assert_eq!(value["answer"], 42);
    let seen = script.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        seen[1].uri(),
        "https://discord.test/api/v10/guilds/5/brand-new?dry=true"
    );
    assert_eq!(seen[1].headers()["content-type"], "application/json");
    assert_eq!(seen[1].headers()["x-new-option"], "1");
    assert_eq!(seen[1].body().as_ref(), br#"{"on":true}"#);
}

#[tokio::test(start_paused = true)]
async fn invalid_raw_paths_and_managed_headers_are_refused_without_sending() {
    let script = Script::new([]);
    let (http, _clock) = client(&script);
    for path in [
        "/channels/../users/@me",
        "/users/@me?x=1",
        "users/@me",
        "/a%2Fb",
    ] {
        let error = http.raw(Method::Get, path).await.unwrap_err();
        assert!(
            matches!(error, HttpError::InvalidRequest { .. }),
            "{path}: {error}"
        );
        assert!(!error.to_string().contains("users/@me?x"), "{error}");
    }
    let error = http
        .raw(Method::Get, "/users/@me")
        .header(
            http::header::AUTHORIZATION,
            http::HeaderValue::from_static("Bot other"),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::InvalidRequest { .. }), "{error}");
    assert!(script.seen.lock().unwrap().is_empty());
}

/// `PATCH /channels/1`, whose `name` and `topic` edits have a sublimit.
fn channel_patch() -> Route {
    Route::new(
        Method::Patch,
        "/channels/{channel_id}",
        Major::Channel(1),
        RouteKind::Standard,
        "/channels/1".to_owned(),
    )
}

fn channel_sublimit() -> Reply {
    response(
        429,
        &[("via", "1.1 google")],
        r#"{"message": "You are being rate limited.", "retry_after": 600, "global": false}"#,
    )
}

#[tokio::test(start_paused = true)]
async fn a_remembered_sublimit_refuses_the_same_shape_without_a_request() {
    let script = Script::new([
        channel_sublimit(),
        response(200, &[], "{}"),
        response(200, &[], "{}"),
    ]);
    let (http, clock) = client(&script);
    let rename = || Some(Body::json(&br#"{"name": "general"}"#[..]));
    let error = http
        .request(&channel_patch(), rename(), secs(5))
        .await
        .unwrap_err();
    assert!(
        matches!(error, HttpError::RateLimited { retry_after, .. } if retry_after == secs(600)),
        "{error}"
    );
    assert_eq!(script.seen.lock().unwrap().len(), 1);

    clock.advance(secs(100)).await;
    // A topic edit has the same shape: refused at once, nothing sent.
    let error = http
        .request(
            &channel_patch(),
            Some(Body::json(&br#"{"topic": null}"#[..])),
            secs(5),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, HttpError::RateLimited { retry_after, .. } if retry_after == secs(500)),
        "{error}"
    );
    assert_eq!(script.seen.lock().unwrap().len(), 1, "no request was sent");

    // Another shape on the same channel is not held.
    http.request(
        &channel_patch(),
        Some(Body::json(&br#"{"position": 3}"#[..])),
        secs(5),
    )
    .await
    .unwrap();
    assert_eq!(script.seen.lock().unwrap().len(), 2);

    // Once the sublimit resets, the shape goes again.
    clock.advance(secs(500)).await;
    http.request(&channel_patch(), rename(), secs(5))
        .await
        .unwrap();
    assert_eq!(script.seen.lock().unwrap().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_sublimit_with_bucket_headers_leaves_the_bucket_open() {
    let script = Script::new([
        response(
            429,
            &[
                ("via", "1.1 google"),
                ("x-ratelimit-bucket", "abc"),
                ("x-ratelimit-limit", "5"),
                ("x-ratelimit-remaining", "3"),
                ("x-ratelimit-reset-after", "15"),
                ("x-ratelimit-scope", "user"),
            ],
            r#"{"message": "You are being rate limited.", "retry_after": 500, "global": false}"#,
        ),
        response(200, &[], "{}"),
    ]);
    let (http, clock) = client(&script);
    let start = clock.mono();
    let edit = |body: &'static [u8]| Some(Body::json(body));
    let error = http
        .request(&channel_patch(), edit(br#"{"name": "general"}"#), secs(5))
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::RateLimited { .. }), "{error}");
    http.request(&channel_patch(), edit(br#"{"position": 3}"#), secs(5))
        .await
        .unwrap();
    assert_eq!(clock.mono(), start, "another shape does not wait");
}

#[tokio::test(start_paused = true)]
async fn a_remembered_sublimit_is_waited_out_within_max_wait() {
    let script = Script::new([
        channel_sublimit(),
        response(200, &[], "{}"),
        response(200, &[], "{}"),
    ]);
    let (http, clock) = client(&script);
    let rename = || Some(Body::json(&br#"{"name": "general"}"#[..]));
    let start = clock.mono();
    // The first request waits out its own 429 and is retried.
    http.request(&channel_patch(), rename(), secs(700))
        .await
        .unwrap();
    assert_eq!(clock.mono() - start, secs(600));
    assert_eq!(script.seen.lock().unwrap().len(), 2);
    // A sublimit is remembered for its key only: another channel is free.
    let other = Route::new(
        Method::Patch,
        "/channels/{channel_id}",
        Major::Channel(2),
        RouteKind::Standard,
        "/channels/2".to_owned(),
    );
    http.request(&other, rename(), secs(1)).await.unwrap();
    assert_eq!(clock.mono() - start, secs(600));
}

#[tokio::test(start_paused = true)]
async fn a_shared_429_without_bucket_headers_is_remembered_but_not_counted() {
    // discord: discord-api-docs topics/rate-limits.mdx, "Invalid Request
    // Limit": 429s with the scope `shared` are not counted.
    let shared = response(
        429,
        &[("via", "1.1 google"), ("x-ratelimit-scope", "shared")],
        r#"{"message": "The resource is being rate limited.", "retry_after": 30, "global": false}"#,
    );
    let script = Script::new([shared, response(200, &[], "{}")]);
    let (http, clock) = client(&script);
    let send = |max_wait| {
        let http = http.clone();
        async move {
            http.request(&route(Method::Patch, RouteKind::Standard), None, max_wait)
                .await
        }
    };
    let error = send(secs(1)).await.unwrap_err();
    assert!(matches!(error, HttpError::RateLimited { .. }), "{error}");
    assert_eq!(http.invalid_requests(), 0);
    // The next request waits for the reset instead of drawing another 429.
    let start = clock.mono();
    send(secs(60)).await.unwrap();
    assert_eq!(clock.mono() - start, secs(30));
    assert_eq!(script.seen.lock().unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_sublimit_on_another_route_holds_the_whole_route() {
    let sublimit = response(
        429,
        &[("via", "1.1 google")],
        r#"{"message": "You are being rate limited.", "retry_after": 30, "global": false}"#,
    );
    let script = Script::new([sublimit, response(200, &[], "{}")]);
    let (http, clock) = client(&script);
    let error = http
        .request(&route(Method::Patch, RouteKind::Standard), None, secs(1))
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::RateLimited { .. }), "{error}");
    let start = clock.mono();
    http.request(
        &route(Method::Patch, RouteKind::Standard),
        Some(Body::json(&br#"{"content": "hello"}"#[..])),
        secs(60),
    )
    .await
    .unwrap();
    assert_eq!(clock.mono() - start, secs(30), "waited for the reset first");
    assert_eq!(script.seen.lock().unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_local_token_is_answered_by_its_newest_handler_while_it_lives() {
    let script = Script::new([]);
    let (http, _clock) = client(&script);
    let asked = Arc::new(Mutex::new(Vec::new()));
    let says = |name: &'static str| {
        let asked = asked.clone();
        move |_: LocalRequest| {
            asked.lock().unwrap().push(name);
            LocalResponse::no_content()
        }
    };
    let delete = async |token: &str| {
        http.api()
            .delete_original_interaction_response(ApplicationId::new(1).unwrap(), token)
            .await
            .unwrap();
        asked.lock().unwrap().pop()
    };
    let old = http.answer_locally("web", says("old"));
    let new = http.answer_locally("web", says("new"));
    // Dropping the replaced one leaves its replacement alone.
    drop(old);
    assert_eq!(delete("web").await, Some("new"));
    drop(new);
    // Tokens that are written in another way in a path.
    for token in ["web:42", "a/b", "gr\u{fc}n"] {
        let kept = http.answer_locally(token, says("here"));
        assert_eq!(delete(token).await, Some("here"), "{token}");
        drop(kept);
    }
    assert!(script.seen.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_warning_level_halves_background_requests_and_stops_bulk_ones() {
    use rda_http::client::Priority;
    use rda_http::ratelimit::BrakeLevel;

    let forbidden = || response(403, &[], r#"{"message": "Missing Access", "code": 50001}"#);
    let ok = || response(200, &[], "{}");
    let script = Script::new((0..16).map(|_| forbidden()).chain((0..20).map(|_| ok())));
    let clock = TestClock::new(Wall::from_unix_millis(0));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(script.clone())
        .invalid_request_limit(20)
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    let send = |priority: Priority| {
        http.raw(Method::Get, "/channels/1/messages")
            .priority(priority)
    };
    for _ in 0..16 {
        let error = send(Priority::Realtime).await.unwrap_err();
        assert_eq!(error.code(), Some(50001));
    }
    assert_eq!(http.brake_level(), BrakeLevel::Warning);

    // Background requests go one per 40 ms: half of the 50 per second
    // global limit.
    let started = clock.mono();
    for _ in 0..5 {
        send(Priority::Background).await.unwrap();
    }
    assert_eq!(clock.mono() - started, Duration::from_millis(160));

    // A background request that cannot wait for its turn fails at once.
    let impatient = send(Priority::Background)
        .reject_on_ratelimit()
        .await
        .unwrap_err();
    assert!(
        matches!(impatient, HttpError::RateLimited { retry_after, .. }
            if retry_after == Duration::from_millis(40)),
        "{impatient}"
    );

    // Realtime requests are not held back.
    let started = clock.mono();
    for _ in 0..5 {
        send(Priority::Realtime).await.unwrap();
    }
    assert_eq!(clock.mono(), started);

    let bulk = send(Priority::Bulk).await.unwrap_err();
    assert!(
        matches!(bulk, HttpError::InvalidRequestBrake { count: 16, .. }),
        "{bulk}"
    );
    assert_eq!(script.seen.lock().unwrap().len(), 26);

    // Once the invalid requests leave the window, background work goes at
    // full speed again.
    clock.advance(Duration::from_secs(600)).await;
    assert_eq!(http.brake_level(), BrakeLevel::Normal);
    let started = clock.mono();
    for _ in 0..5 {
        send(Priority::Background).await.unwrap();
    }
    assert_eq!(clock.mono(), started);
    assert_eq!(script.seen.lock().unwrap().len(), 31);
}

/// The timeout the client asked the transport for, when the transport's own
/// limit is 15 seconds.
fn asked(request: &http::Request<Bytes>) -> Duration {
    request
        .extensions()
        .get::<rda_http::transport::RequestTimeout>()
        .copied()
        .unwrap_or_default()
        .over(secs(15))
}

#[tokio::test(start_paused = true)]
async fn uploads_get_more_time_than_other_requests() {
    let ok = || response(200, &[], "{}");
    let script = Script::new([ok(), ok(), ok(), ok()]);
    let (http, _clock) = client(&script);
    let post = || route(Method::Post, RouteKind::Standard);
    let send = |body: Body| {
        let request = rda_http::request::Request::<()>::new(&http, post());
        request.body(body)
    };
    send(Body::json(&b"{}"[..])).await.unwrap();
    send(Body::new(&b"x"[..], "multipart/form-data; boundary=x"))
        .await
        .unwrap();
    // An image inside JSON.
    send(Body::json(vec![b' '; 300 * 1024])).await.unwrap();
    send(Body::new(&b"x"[..], "multipart/form-data; boundary=x"))
        .timeout(secs(600))
        .await
        .unwrap();
    let seen = script.seen.lock().unwrap();
    let times: Vec<_> = seen.iter().map(asked).collect();
    assert_eq!(times, [secs(15), secs(120), secs(120), secs(600)]);
}

#[tokio::test(start_paused = true)]
async fn the_builder_sets_the_timeouts_of_all_requests() {
    let ok = || response(200, &[], "{}");
    let script = Script::new([ok(), ok(), ok()]);
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(script.clone())
        .timeout(secs(5))
        .upload_timeout(secs(300))
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let post = route(Method::Post, RouteKind::Standard);
    http.request(&post, None, secs(1)).await.unwrap();
    let upload = Body::new(&b"x"[..], "multipart/form-data; boundary=x");
    http.request(&post, Some(upload), secs(1)).await.unwrap();
    rda_http::request::Request::<()>::new(&http, route(Method::Get, RouteKind::Standard))
        .timeout(secs(1))
        .await
        .unwrap();
    let seen = script.seen.lock().unwrap();
    let times: Vec<_> = seen.iter().map(asked).collect();
    assert_eq!(times, [secs(5), secs(300), secs(1)]);
}

#[tokio::test(start_paused = true)]
async fn uploads_that_time_out_do_not_open_a_circuit() {
    use rda_http::circuit::{CircuitClass, CircuitState};

    let timed_out = || Err(TransportError::new(TransportErrorKind::Timeout, None));
    let post = route(Method::Post, RouteKind::Standard);
    let state_after = async |body: fn() -> Body| {
        let script = Script::new((0..60).map(|_| timed_out()));
        let (http, clock) = client(&script);
        for _ in 0..60 {
            let _ = http.request(&post, Some(body()), secs(30)).await;
            clock.advance(Duration::from_millis(300)).await;
        }
        http.circuit_state(CircuitClass::DiscordHost)
    };
    let small = state_after(|| Body::json(&b"{}"[..])).await;
    assert_ne!(small, CircuitState::Closed, "the test sends too little");
    let upload = state_after(|| Body::new(&b"x"[..], "multipart/form-data; boundary=x")).await;
    assert_eq!(upload, CircuitState::Closed);
}

#[tokio::test(start_paused = true)]
async fn a_condition_is_asked_after_the_wait_and_before_every_retry() {
    use std::sync::atomic::{AtomicU32, Ordering};

    let script = Script::new([
        response(500, &[], "{}"),
        response(200, &[], "{}"),
        response(200, &[], "{}"),
    ]);
    let (http, _clock) = client(&script);
    let get =
        || rda_http::request::Request::<()>::new(&http, route(Method::Get, RouteKind::Standard));
    // Wanted for the first attempt only: the 500 is not retried.
    let asked = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&asked);
    let error = get()
        .only_if(move || count.fetch_add(1, Ordering::Relaxed) == 0)
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::NotWanted { .. }), "{error}");
    assert_eq!(asked.load(Ordering::Relaxed), 2);
    assert_eq!(script.seen.lock().unwrap().len(), 1);

    let error = get().only_if(|| false).await.unwrap_err();
    assert!(matches!(error, HttpError::NotWanted { .. }), "{error}");
    assert_eq!(script.seen.lock().unwrap().len(), 1);
    // The one that was not sent holds no place, and one with a condition is
    // not shared with one that has none.
    let (wanted, other) = tokio::join!(get().only_if(|| true), get());
    wanted.unwrap();
    other.unwrap();
    assert_eq!(script.seen.lock().unwrap().len(), 3);
}
