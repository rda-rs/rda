//! Coalescing of identical in-flight GET requests.

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall, secs};
use rda_http::client::{Body, Http, HttpBuilder};
use rda_http::error::HttpError;
use rda_http::route::{Major, Method, Route, RouteKind};
use rda_http::transport::{Transport, TransportError};
use rda_model::id::ChannelId;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use std::sync::{Arc, Mutex};

/// Answers every request with one fixed response after a delay, so that
/// concurrent requests overlap, and records each request's URI.
struct Slow {
    status: u16,
    clock: TestClock,
    seen: Mutex<Vec<String>>,
}

impl Slow {
    fn new(status: u16) -> Arc<Self> {
        Arc::new(Self {
            status,
            clock: TestClock::new(Wall::from_unix_millis(0)),
            seen: Mutex::default(),
        })
    }

    fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

impl Transport for Slow {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        self.seen.lock().unwrap().push(request.uri().to_string());
        let response = http::Response::builder()
            .status(self.status)
            .body(Bytes::from_static(br#"{"id": "7"}"#))
            .unwrap();
        let delay = self.clock.sleep(secs(1));
        Box::pin(async move {
            delay.await;
            Ok(response)
        })
    }
}

fn client(transport: &Arc<Slow>, configure: impl FnOnce(HttpBuilder) -> HttpBuilder) -> Http {
    let clock = transport.clock.clone();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let builder = Http::builder(Token::new("abc.def").unwrap())
        .base_url("https://discord.test/api/v10")
        .transport(transport.clone());
    let (http, _task) = configure(builder).build(&runtime, Arc::new(clock)).unwrap();
    http
}

fn route(method: Method, kind: RouteKind) -> Route {
    Route::new(
        method,
        "/channels/{channel_id}",
        Major::Channel(1),
        kind,
        "/channels/1".to_owned(),
    )
}

async fn get(http: &Http) -> Result<Bytes, HttpError> {
    let response = http
        .request(&route(Method::Get, RouteKind::Standard), None, secs(5))
        .await?;
    Ok(response.bytes().clone())
}

#[tokio::test(start_paused = true)]
async fn identical_concurrent_gets_send_one_request() {
    let transport = Slow::new(200);
    let http = client(&transport, |builder| builder);
    let (a, b, c) = tokio::join!(get(&http), get(&http), get(&http));
    assert_eq!(transport.calls(), 1);
    for body in [a, b, c] {
        assert_eq!(body.unwrap(), Bytes::from_static(br#"{"id": "7"}"#));
    }
}

#[tokio::test(start_paused = true)]
async fn queries_credentials_and_mutations_are_not_merged() {
    let transport = Slow::new(200);
    let http = client(&transport, |builder| builder);
    let channel = ChannelId::new(1).unwrap();
    let post = |http: &Http| {
        let http = http.clone();
        async move {
            let route = route(Method::Post, RouteKind::Standard);
            http.request(&route, Some(Body::json(&b"{}"[..])), secs(5))
                .await
        }
    };
    let webhook = async {
        http.request(&route(Method::Get, RouteKind::Webhook), None, secs(5))
            .await
    };
    let (first, second, third, standard, webhook, post_a, post_b) = tokio::join!(
        async { http.api().list_messages(channel).limit(1).await },
        async { http.api().list_messages(channel).limit(2).await },
        async { http.api().list_messages(channel).limit(2).await },
        get(&http),
        webhook,
        post(&http),
        post(&http),
    );
    for result in [first.map(drop), second.map(drop), third.map(drop)] {
        // The fixed body is not a message list; only the sending matters.
        assert!(matches!(result, Ok(()) | Err(HttpError::Json { .. })));
    }
    standard.unwrap();
    webhook.unwrap();
    post_a.unwrap();
    post_b.unwrap();
    let seen = transport.seen.lock().unwrap();
    let count = |uri: &str| seen.iter().filter(|seen| *seen == uri).count();
    assert_eq!(
        count("https://discord.test/api/v10/channels/1/messages?limit=1"),
        1
    );
    assert_eq!(
        count("https://discord.test/api/v10/channels/1/messages?limit=2"),
        1
    );
    // One bot-token GET and one webhook GET of the same path, two POSTs.
    assert_eq!(count("https://discord.test/api/v10/channels/1"), 4);
}

#[tokio::test(start_paused = true)]
async fn an_error_reaches_every_waiter() {
    let transport = Slow::new(404);
    let http = client(&transport, |builder| builder);
    let (a, b) = tokio::join!(get(&http), get(&http));
    assert_eq!(transport.calls(), 1);
    for result in [a, b] {
        assert_eq!(result.unwrap_err().status(), Some(404));
    }
}

#[tokio::test(start_paused = true)]
async fn the_others_get_the_answer_when_the_first_caller_is_dropped() {
    let transport = Slow::new(200);
    let http = client(&transport, |builder| builder);
    let first = tokio::spawn({
        let http = http.clone();
        async move { get(&http).await }
    });
    let second = tokio::spawn({
        let http = http.clone();
        async move { get(&http).await }
    });
    // Let both tasks start and join the one request.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(transport.calls(), 1);
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    second.await.unwrap().unwrap();
    assert_eq!(transport.calls(), 1, "the request was not sent again");
}

#[tokio::test(start_paused = true)]
async fn finished_requests_are_not_cached_and_coalescing_can_be_disabled() {
    let transport = Slow::new(200);
    let http = client(&transport, |builder| builder);
    get(&http).await.unwrap();
    get(&http).await.unwrap();
    assert_eq!(transport.calls(), 2, "a later GET is sent anew");

    let transport = Slow::new(200);
    let http = client(&transport, |builder| builder.without_shared_gets());
    let (a, b) = tokio::join!(get(&http), get(&http));
    a.unwrap();
    b.unwrap();
    assert_eq!(transport.calls(), 2);
}

/// Answers with the given statuses in turn, each after a second.
struct Sequence {
    clock: TestClock,
    statuses: Mutex<std::collections::VecDeque<u16>>,
}

impl Transport for Sequence {
    fn send(
        &self,
        _request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        let status = self.statuses.lock().unwrap().pop_front().expect("a status");
        let response = http::Response::builder()
            .status(status)
            .body(Bytes::from_static(br#"{"id": "7"}"#))
            .unwrap();
        let delay = self.clock.sleep(secs(1));
        Box::pin(async move {
            delay.await;
            Ok(response)
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_more_urgent_caller_raises_the_shared_request_and_is_counted() {
    use rda_base::metrics::{self, Registry};
    use rda_base::time::ms;
    use rda_http::client::Priority;

    let clock = TestClock::new(Wall::from_unix_millis(0));
    let transport = Arc::new(Sequence {
        clock: clock.clone(),
        statuses: Mutex::new([500, 200].into()),
    });
    let registry = Arc::new(Registry::new());
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .base_url("https://discord.test/api/v10")
        .transport(transport)
        .metrics(registry.clone())
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    // A background lookup starts the request; a handler asks for the same
    // channel while the first attempt is under way.
    let background = Priority::Background.scope(get(&http));
    let realtime = async {
        clock.sleep(ms(100)).await;
        get(&http).await
    };
    let (background, realtime) = tokio::join!(background, realtime);
    assert!(background.is_ok() && realtime.is_ok());

    let template = "/channels/{channel_id}";
    assert_eq!(
        registry.value(metrics::REST_COALESCED_TOTAL, &[template]),
        Some(1.0)
    );
    // The first attempt went at the starter's priority, the retry after
    // the 500 at the joiner's.
    let waits = |priority: &str| registry.value(metrics::REST_RATELIMIT_WAIT_SECONDS, &[priority]);
    assert_eq!(waits("background"), Some(1.0));
    assert_eq!(waits("realtime"), Some(1.0));
}
