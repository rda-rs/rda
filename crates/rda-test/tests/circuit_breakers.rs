//! REST circuit breakers against the mock Discord API, on a test clock.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use rda_base::metrics::{self, Registry};
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Mono, Wall, secs};
use rda_http::circuit::{CircuitClass, CircuitState};
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::route::{Major, Method, Route, RouteKind};
use rda_http::transport::{Transport, TransportError};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const MESSAGES: &str = "/channels/{channel_id}/messages";
const ME: &str = "/users/@me";
const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
const WAIT: Duration = Duration::from_secs(60);

fn client(discord: &MockDiscord, breakers: bool) -> (Http, TestClock, Arc<Registry>) {
    client_on(discord.transport(), breakers)
}

fn client_on(transport: Arc<dyn Transport>, breakers: bool) -> (Http, TestClock, Arc<Registry>) {
    let clock = TestClock::new(Wall::from_unix_millis(0));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let registry = Arc::new(Registry::new());
    let (http, _task) = Http::builder(Token::new("test.token").unwrap())
        .transport(transport)
        .metrics(registry.clone())
        .without_circuit_breakers_if(!breakers)
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    (http, clock, registry)
}

fn messages(method: Method) -> Route {
    Route::new(
        method,
        MESSAGES,
        Major::Channel(10),
        RouteKind::Standard,
        "/channels/10/messages".to_owned(),
    )
}

fn me() -> Route {
    Route::new(
        Method::Get,
        ME,
        Major::None,
        RouteKind::Standard,
        ME.to_owned(),
    )
}

fn callback() -> Route {
    Route::new(
        Method::Post,
        CALLBACK,
        Major::None,
        RouteKind::Interaction,
        "/interactions/5/token/callback".to_owned(),
    )
}

fn gauge(registry: &Registry, class: CircuitClass) -> Option<f64> {
    registry.value(metrics::REST_CIRCUIT_STATE, &[class.as_str()])
}

/// Sends `GET messages` until the breaker refuses one; returns the refusal.
async fn fail_until_open(http: &Http) -> HttpError {
    for _ in 0..30 {
        match http.request(&messages(Method::Get), None, WAIT).await {
            Err(error @ HttpError::CircuitOpen { .. }) => return error,
            Err(error) => assert_eq!(error.status(), Some(500), "{error}"),
            Ok(_) => panic!("the mock answers 500"),
        }
    }
    panic!("the breaker never opened");
}

#[tokio::test(start_paused = true)]
async fn sustained_server_errors_open_only_the_failing_group() {
    let discord = MockDiscord::new();
    let (http, _clock, registry) = client(&discord, true);
    discord.respond_always(Method::Get, ME, MockResponse::json(200, "{}"));
    discord.respond_always(
        Method::Get,
        MESSAGES,
        MockResponse::error(500, 0, "500: Internal Server Error"),
    );
    // Enough working traffic that the host as a whole stays healthy.
    for _ in 0..25 {
        http.request(&me(), None, WAIT).await.unwrap();
    }

    let refused = fail_until_open(&http).await;
    let HttpError::CircuitOpen {
        class, retry_after, ..
    } = &refused
    else {
        unreachable!()
    };
    assert_eq!(*class, CircuitClass::Messages);
    assert!(*retry_after <= secs(15), "{retry_after:?}");
    assert!(
        refused.to_string().contains("`messages` circuit"),
        "{refused}"
    );
    assert_eq!(
        discord.calls_to(Method::Get, MESSAGES).len(),
        20,
        "it opened at 20 failed attempts and stopped retrying"
    );
    assert_eq!(
        http.circuit_state(CircuitClass::Messages),
        CircuitState::Open
    );
    assert_eq!(gauge(&registry, CircuitClass::Messages), Some(2.0));
    assert_eq!(
        http.circuit_state(CircuitClass::DiscordHost),
        CircuitState::Closed
    );
    assert!(!http.rest_unavailable());

    // Other groups are unaffected.
    http.request(&me(), None, WAIT).await.unwrap();
    // While open, nothing more is sent on the group.
    let before = discord.calls().len();
    let again = http.request(&messages(Method::Post), None, WAIT).await;
    assert!(
        matches!(again, Err(HttpError::CircuitOpen { .. })),
        "{again:?}"
    );
    assert_eq!(discord.calls().len(), before);
}

#[tokio::test(start_paused = true)]
async fn a_probe_closes_the_breaker_or_doubles_the_wait() {
    let discord = MockDiscord::new();
    let (http, clock, registry) = client(&discord, true);
    discord.respond_always(Method::Get, ME, MockResponse::json(200, "{}"));
    for _ in 0..25 {
        http.request(&me(), None, WAIT).await.unwrap();
    }
    discord.respond_always(
        Method::Get,
        MESSAGES,
        MockResponse::error(503, 0, "503: Service Unavailable"),
    );
    // A 503 is a server error like a 500.
    for _ in 0..30 {
        if let Err(HttpError::CircuitOpen { .. }) =
            http.request(&messages(Method::Get), None, WAIT).await
        {
            break;
        }
    }
    assert_eq!(
        http.circuit_state(CircuitClass::Messages),
        CircuitState::Open
    );

    // After 15 seconds the next request is the probe. It fails: the breaker
    // opens again for twice as long, and the probe is not retried.
    clock.advance(secs(15)).await;
    assert_eq!(
        http.circuit_state(CircuitClass::Messages),
        CircuitState::HalfOpen
    );
    let sent = discord.calls_to(Method::Get, MESSAGES).len();
    let probe = http.request(&messages(Method::Get), None, WAIT).await;
    assert_eq!(probe.unwrap_err().status(), Some(503));
    assert_eq!(discord.calls_to(Method::Get, MESSAGES).len(), sent + 1);
    let refused = http.request(&messages(Method::Get), None, WAIT).await;
    assert!(
        matches!(refused, Err(HttpError::CircuitOpen { retry_after, .. }) if retry_after == secs(30)),
        "{refused:?}"
    );
    assert_eq!(gauge(&registry, CircuitClass::Messages), Some(2.0));

    // The next probe succeeds: the breaker closes.
    clock.advance(secs(30)).await;
    discord.respond(Method::Get, MESSAGES, MockResponse::json(200, "[]"));
    http.request(&messages(Method::Get), None, WAIT)
        .await
        .unwrap();
    assert_eq!(
        http.circuit_state(CircuitClass::Messages),
        CircuitState::Closed
    );
    assert_eq!(gauge(&registry, CircuitClass::Messages), Some(0.0));
}

#[tokio::test(start_paused = true)]
async fn a_request_waiting_for_its_rate_limit_does_not_hold_the_probe() {
    let discord = MockDiscord::new();
    let (http, clock, _) = client(&discord, true);
    // The bucket for sending is empty for the next minute.
    discord.respond(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, "{}")
            .header("x-ratelimit-bucket", "send")
            .header("x-ratelimit-limit", "1")
            .header("x-ratelimit-remaining", "0")
            .header("x-ratelimit-reset-after", "50"),
    );
    http.request(&messages(Method::Post), None, WAIT)
        .await
        .unwrap();
    discord.respond_always(
        Method::Get,
        MESSAGES,
        MockResponse::error(500, 0, "500: Internal Server Error"),
    );
    fail_until_open(&http).await;
    clock.advance(secs(16)).await;
    assert_eq!(
        http.circuit_state(CircuitClass::Messages),
        CircuitState::HalfOpen
    );

    let sending = spawn_send(&http, &clock);
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(!sending.is_finished(), "it waits for its bucket");
    discord.respond(Method::Get, MESSAGES, MockResponse::json(200, "[]"));
    http.request(&messages(Method::Get), None, WAIT)
        .await
        .expect("this one is the probe");
    assert_eq!(
        http.circuit_state(CircuitClass::Messages),
        CircuitState::Closed
    );
    sending.abort();
}

#[tokio::test(start_paused = true)]
async fn rate_limits_and_client_errors_never_open_a_breaker() {
    let discord = MockDiscord::new();
    let (http, _clock, _registry) = client(&discord, true);
    discord.respond_always(
        Method::Get,
        MESSAGES,
        MockResponse::error(404, 10003, "Unknown Channel"),
    );
    for _ in 0..40 {
        let error = http
            .request(&messages(Method::Get), None, WAIT)
            .await
            .unwrap_err();
        assert_eq!(error.status(), Some(404));
    }
    // Sublimit 429s, each absorbed by a retry.
    for _ in 0..30 {
        discord.respond(
            Method::Post,
            MESSAGES,
            MockResponse::json(
                429,
                r#"{"message": "You are being rate limited.", "retry_after": 0.01, "global": false}"#,
            )
            .header("via", "1.1 google"),
        );
        discord.respond(Method::Post, MESSAGES, MockResponse::json(200, "{}"));
        http.request(&messages(Method::Post), None, WAIT)
            .await
            .unwrap();
    }
    assert_eq!(discord.calls_to(Method::Get, MESSAGES).len(), 40);
    for &class in CircuitClass::ALL {
        assert_eq!(http.circuit_state(class), CircuitState::Closed, "{class}");
    }
}

#[tokio::test(start_paused = true)]
async fn interaction_callbacks_pass_even_when_the_host_is_open() {
    let discord = MockDiscord::new();
    let (http, _clock, registry) = client(&discord, true);
    discord.respond_always(
        Method::Get,
        MESSAGES,
        MockResponse::transport_error(rda_http::transport::TransportErrorKind::Timeout),
    );
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    for _ in 0..30 {
        if let Err(HttpError::CircuitOpen { .. }) =
            http.request(&messages(Method::Get), None, WAIT).await
        {
            break;
        }
    }
    // Every request failed, so the host's breaker opened with the group's:
    // the bot's REST is unavailable.
    assert_eq!(
        http.circuit_state(CircuitClass::DiscordHost),
        CircuitState::Open
    );
    assert_eq!(gauge(&registry, CircuitClass::DiscordHost), Some(2.0));
    assert!(http.rest_unavailable());
    let other = http.request(&me(), None, WAIT).await;
    assert!(
        matches!(
            &other,
            Err(HttpError::CircuitOpen {
                class: CircuitClass::DiscordHost,
                ..
            })
        ),
        "{other:?}"
    );

    http.request(&callback(), None, WAIT).await.unwrap();
    assert_eq!(discord.calls_to(Method::Post, CALLBACK).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn breakers_can_be_turned_off() {
    let discord = MockDiscord::new();
    let (http, _clock, _registry) = client(&discord, false);
    discord.respond_always(
        Method::Post,
        MESSAGES,
        MockResponse::error(500, 0, "500: Internal Server Error"),
    );
    for _ in 0..30 {
        let error = http
            .request(&messages(Method::Post), None, WAIT)
            .await
            .unwrap_err();
        assert_eq!(error.status(), Some(500));
    }
    assert_eq!(discord.calls_to(Method::Post, MESSAGES).len(), 30);
    assert_eq!(
        http.circuit_state(CircuitClass::Messages),
        CircuitState::Closed
    );
}

#[tokio::test(start_paused = true)]
async fn a_guild_answering_403_ten_times_a_minute_is_paused() {
    const ROLES: &str = "/guilds/{guild_id}/roles";
    let roles = |guild: u64| {
        Route::new(
            Method::Get,
            ROLES,
            Major::Guild(guild),
            RouteKind::Standard,
            format!("/guilds/{guild}/roles"),
        )
    };
    let discord = MockDiscord::new();
    let (http, clock, _registry) = client(&discord, true);
    discord.respond_always(
        Method::Get,
        ROLES,
        MockResponse::error(403, 50013, "Missing Permissions"),
    );
    for _ in 0..10 {
        let error = http.request(&roles(1), None, WAIT).await.unwrap_err();
        assert_eq!(error.status(), Some(403));
    }
    let paused = http.request(&roles(1), None, WAIT).await.unwrap_err();
    let HttpError::GuildForbidden {
        guild_id,
        retry_after,
        ..
    } = &paused
    else {
        panic!("{paused}");
    };
    assert_eq!(guild_id.get(), 1);
    assert_eq!(*retry_after, secs(300));
    assert_eq!(discord.calls_to(Method::Get, ROLES).len(), 10);
    // 403s say nothing about an outage.
    assert_eq!(
        http.circuit_state(CircuitClass::GuildAdmin),
        CircuitState::Closed
    );

    // Other guilds are not affected, and the pause ends.
    let other = http.request(&roles(2), None, WAIT).await.unwrap_err();
    assert_eq!(other.status(), Some(403));
    clock.advance(secs(300)).await;
    let again = http.request(&roles(1), None, WAIT).await.unwrap_err();
    assert_eq!(again.status(), Some(403));
}

fn queued(registry: &Registry) -> Option<f64> {
    registry.value(metrics::REST_GATEWAY_ONLY_QUEUED, &[])
}

fn dropped(registry: &Registry, reason: &str) -> Option<f64> {
    registry.value(metrics::REST_GATEWAY_ONLY_DROPPED_TOTAL, &[reason])
}

/// Yields (without letting the paused clock move) until `count` requests
/// wait in gateway-only mode.
async fn wait_queued(registry: &Registry, count: f64) {
    for _ in 0..100_000 {
        if queued(registry) == Some(count) {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!(
        "{count} requests never waited; the gauge reads {:?}",
        queued(registry)
    );
}

/// Fails every request on the messages group until the host's breaker
/// opens with the group's: the bot is gateway-only.
async fn go_gateway_only(discord: &MockDiscord, http: &Http) {
    discord.respond_always(
        Method::Get,
        MESSAGES,
        MockResponse::error(500, 0, "500: Internal Server Error"),
    );
    fail_until_open(http).await;
    assert!(http.rest_unavailable());
}

/// Sends a message on a task of its own; resolves to the outcome and the
/// moment it ended.
fn spawn_send(
    http: &Http,
    clock: &TestClock,
) -> tokio::task::JoinHandle<(Result<rda_http::client::RawResponse, HttpError>, Mono)> {
    let (http, clock) = (http.clone(), clock.clone());
    tokio::spawn(async move {
        let outcome = http.request(&messages(Method::Post), None, WAIT).await;
        (outcome, clock.mono())
    })
}

/// The mock Discord API, answering one second late once `slow` is set.
struct Slow {
    inner: Arc<dyn Transport>,
    slow: Arc<AtomicBool>,
    clock: TestClock,
}

impl Transport for Slow {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        let slow = self.slow.load(Ordering::SeqCst);
        let response = self.inner.send(request);
        let delay = slow.then(|| self.clock.sleep(Duration::from_millis(500)));
        Box::pin(async move {
            if let Some(delay) = delay {
                delay.await;
            }
            response.await
        })
    }
}

#[tokio::test(start_paused = true)]
async fn gateway_only_messages_wait_for_the_breakers_to_close() {
    let discord = MockDiscord::new();
    let slow = Arc::new(AtomicBool::new(false));
    let transport = Arc::new(Slow {
        inner: discord.transport(),
        slow: slow.clone(),
        clock: TestClock::new(Wall::from_unix_millis(0)),
    });
    let (http, clock, registry) = client_on(transport, true);
    go_gateway_only(&discord, &http).await;
    discord.respond_always(Method::Post, MESSAGES, MockResponse::json(200, "{}"));
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());

    let started = clock.mono();
    let first = spawn_send(&http, &clock);
    let second = spawn_send(&http, &clock);
    wait_queued(&registry, 2.0).await;
    assert_eq!(discord.calls_to(Method::Post, MESSAGES).len(), 0);
    // Interaction responses do not wait behind them.
    http.request(&callback(), None, WAIT).await.unwrap();
    assert_eq!(clock.mono(), started);
    // From now on Discord answers half a second late, the probe too: the
    // other waiter, refused while the probe is in flight, would sleep a
    // second, but wakes when the probe's answer closes the breakers.
    slow.store(true, Ordering::SeqCst);

    // When the open time is over, one of them goes out as the probe; its
    // success closes the breakers and wakes the other at once.
    let (outcome, first_done) = first.await.unwrap();
    outcome.unwrap();
    let (outcome, second_done) = second.await.unwrap();
    outcome.unwrap();
    let (probe_done, other_done) = (first_done.min(second_done), first_done.max(second_done));
    let waited = probe_done.saturating_duration_since(started);
    assert!(
        waited > Duration::from_millis(500) && waited <= secs(15) + Duration::from_millis(500),
        "{waited:?}"
    );
    // The other one went out when the probe's answer closed the breakers,
    // and took half a second itself.
    assert_eq!(
        other_done.saturating_duration_since(probe_done),
        Duration::from_millis(500),
        "woken by the close, not by its timer"
    );
    assert_eq!(discord.calls_to(Method::Post, MESSAGES).len(), 2);
    assert!(!http.rest_unavailable());
    assert_eq!(
        http.circuit_state(CircuitClass::DiscordHost),
        CircuitState::Closed
    );
    assert_eq!(queued(&registry), Some(0.0));
    assert_eq!(dropped(&registry, "expired"), None);
}

#[tokio::test(start_paused = true)]
async fn gateway_only_messages_give_up_after_thirty_seconds() {
    let discord = MockDiscord::new();
    let (http, clock, registry) = client(&discord, true);
    go_gateway_only(&discord, &http).await;
    // Two failed probes: the breakers now stay open for 60 seconds.
    for wait in [15, 30] {
        clock.advance(secs(wait)).await;
        let probe = http.request(&messages(Method::Get), None, WAIT).await;
        assert_eq!(probe.unwrap_err().status(), Some(500));
    }

    let started = clock.mono();
    let refused = http.request(&messages(Method::Post), None, WAIT).await;
    assert_eq!(clock.mono().saturating_duration_since(started), secs(30));
    assert!(
        matches!(refused, Err(HttpError::CircuitOpen { retry_after, .. }) if retry_after == secs(30)),
        "{refused:?}"
    );
    assert_eq!(dropped(&registry, "expired"), Some(1.0));

    // A shorter `max_wait` gives up sooner.
    let started = clock.mono();
    let refused = http.request(&messages(Method::Post), None, secs(5)).await;
    assert!(matches!(refused, Err(HttpError::CircuitOpen { .. })));
    assert_eq!(clock.mono().saturating_duration_since(started), secs(5));
    assert_eq!(dropped(&registry, "expired"), Some(2.0));
    assert_eq!(discord.calls_to(Method::Post, MESSAGES).len(), 0);
    assert_eq!(queued(&registry), Some(0.0));
}

#[tokio::test(start_paused = true)]
async fn a_full_gateway_only_queue_refuses_at_once_and_cancelled_waits_leave_it() {
    let discord = MockDiscord::new();
    let (http, clock, registry) = client(&discord, true);
    go_gateway_only(&discord, &http).await;
    let waiters: Vec<_> = (0..1000).map(|_| spawn_send(&http, &clock)).collect();
    wait_queued(&registry, 1000.0).await;

    let started = clock.mono();
    let refused = http.request(&messages(Method::Post), None, WAIT).await;
    assert!(
        matches!(refused, Err(HttpError::CircuitOpen { .. })),
        "{refused:?}"
    );
    assert_eq!(clock.mono(), started, "refused without waiting");
    assert_eq!(dropped(&registry, "queue_full"), Some(1.0));

    // Dropping a waiting request frees its place.
    for waiter in &waiters {
        waiter.abort();
    }
    wait_queued(&registry, 0.0).await;
    for waiter in waiters {
        assert!(waiter.await.unwrap_err().is_cancelled());
    }
    assert_eq!(discord.calls_to(Method::Post, MESSAGES).len(), 0);
    assert_eq!(dropped(&registry, "expired"), None);
}

#[tokio::test(start_paused = true)]
async fn other_routes_and_a_single_open_group_still_fail_fast() {
    let discord = MockDiscord::new();
    let (http, clock, registry) = client(&discord, true);
    discord.respond_always(Method::Get, ME, MockResponse::json(200, "{}"));
    for _ in 0..25 {
        http.request(&me(), None, WAIT).await.unwrap();
    }
    discord.respond_always(
        Method::Get,
        MESSAGES,
        MockResponse::error(500, 0, "500: Internal Server Error"),
    );
    fail_until_open(&http).await;
    // Only the messages group is open: the bot is not gateway-only, so a
    // message send fails at once.
    assert!(!http.rest_unavailable());
    let started = clock.mono();
    let refused = http.request(&messages(Method::Post), None, WAIT).await;
    assert!(matches!(refused, Err(HttpError::CircuitOpen { .. })));
    assert_eq!(clock.mono(), started);

    // Gateway-only: every route but message sends still fails at once,
    // and so does a message send that may not wait.
    let discord = MockDiscord::new();
    let (http, clock, registry_b) = client(&discord, true);
    go_gateway_only(&discord, &http).await;
    let started = clock.mono();
    for (route, max_wait) in [
        (me(), WAIT),
        (messages(Method::Get), WAIT),
        (messages(Method::Post), Duration::ZERO),
    ] {
        let refused = http.request(&route, None, max_wait).await;
        assert!(
            matches!(refused, Err(HttpError::CircuitOpen { .. })),
            "{route}: {refused:?}"
        );
    }
    assert_eq!(clock.mono(), started);
    for registry in [&registry, &registry_b] {
        assert_eq!(queued(registry), None, "nothing waited");
    }
}
