//! The REST proxy against a mock Discord: forwarding, authentication,
//! route checks, shared rate limits, 429s, the brake, logs and shutdown.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use http::{Request, Response};
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Mono};
use rda_http::client::Http;
use rda_http::proxy::{ProxySecret, RestProxy};
use rda_http::ratelimit::{SharedCounters, SharedCountersError};
use rda_http::route::{Major, Method, Route, RouteKind};
use rda_http::transport::{Transport, TransportError, TransportErrorKind};
use rda_model::secret::Token;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use tokio::net::TcpListener;

use crate::forward::Proxy;
use crate::server::{Handler, Management, serve};

mod cluster;

const TOKEN: &str = "bot-token-value.abc";
const SECRET: &str = "proxy-secret-value";

/// What the mock answers: status, headers, delay.
type Answer = (u16, Vec<(&'static str, &'static str)>, Duration);

/// Picks the mock's answer to the request with the given index.
type Answerer =
    Box<dyn Fn(&Request<Bytes>, usize) -> Result<Answer, TransportErrorKind> + Send + Sync>;

/// A mock Discord: answers from a function and records every request it
/// received with the time it arrived.
struct Discord {
    answer: Answerer,
    seen: Mutex<Vec<(Request<Bytes>, Mono)>>,
    clock: RealClock,
}

impl Discord {
    fn new(
        answer: impl Fn(&Request<Bytes>, usize) -> Result<Answer, TransportErrorKind>
        + Send
        + Sync
        + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            answer: Box::new(answer),
            seen: Mutex::default(),
            clock: RealClock::new(),
        })
    }

    fn ok() -> Arc<Self> {
        Self::new(|_, _| Ok((200, Vec::new(), Duration::ZERO)))
    }

    fn seen(&self) -> Vec<(String, Mono)> {
        let seen = self.seen.lock().unwrap();
        seen.iter()
            .map(|(r, at)| (r.uri().to_string(), *at))
            .collect()
    }
}

impl Transport for Discord {
    fn send(
        &self,
        request: Request<Bytes>,
    ) -> BoxFuture<'static, Result<Response<Bytes>, TransportError>> {
        let index = self.seen.lock().unwrap().len();
        let answer = (self.answer)(&request, index);
        self.seen.lock().unwrap().push((request, self.clock.mono()));
        let clock = self.clock.clone();
        Box::pin(async move {
            let (status, headers, delay) =
                answer.map_err(|kind| TransportError::new(kind, None))?;
            clock.sleep(delay).await;
            let mut response = Response::builder().status(status);
            for (name, value) in headers {
                response = response.header(name, value);
            }
            Ok(response.body(Bytes::from_static(b"{}")).unwrap())
        })
    }
}

fn proxy(discord: &Arc<Discord>, invalid_limit: u32) -> Proxy {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (proxy, _tasks) = Proxy::new(
        vec![Token::new(TOKEN).unwrap()],
        Some(ProxySecret::new(SECRET).unwrap()),
        "https://discord.test/api/v10".to_owned(),
        50,
        invalid_limit,
        discord.clone(),
        &runtime,
        Arc::new(RealClock::new()),
    );
    proxy
}

fn request(method: &str, path: &str) -> http::request::Builder {
    Request::builder()
        .method(method)
        .uri(format!("http://proxy{path}"))
        .header("proxy-authorization", format!("Bearer {SECRET}"))
        .header("authorization", format!("Bot {TOKEN}"))
}

async fn send(proxy: &Arc<Proxy>, request: http::request::Builder) -> Response<Bytes> {
    proxy.handle(request.body(Bytes::new()).unwrap()).await
}

fn refusal(response: &Response<Bytes>) -> Option<&str> {
    response
        .headers()
        .get("x-rda-proxy")
        .and_then(|v| v.to_str().ok())
}

#[tokio::test]
async fn forwards_with_the_bot_token_and_only_safe_headers() {
    let discord = Discord::ok();
    let proxy = Arc::new(proxy(&discord, 10_000));
    let response = send(
        &proxy,
        request("PATCH", "/api/v10/guilds/3/members/4?x=1")
            .header("x-audit-log-reason", "spam")
            .header("x-rda-priority", "background")
            .header(
                "traceparent",
                "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            )
            .header("cookie", "a=b"),
    )
    .await;
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-rda-retried"], "0");
    let seen = discord.seen.lock().unwrap();
    let upstream = &seen[0].0;
    assert_eq!(
        upstream.uri(),
        "https://discord.test/api/v10/guilds/3/members/4?x=1"
    );
    let headers = upstream.headers();
    assert_eq!(headers["authorization"], format!("Bot {TOKEN}").as_str());
    assert!(headers["authorization"].is_sensitive());
    assert_eq!(headers["x-audit-log-reason"], "spam");
    for absent in [
        "proxy-authorization",
        "x-rda-priority",
        "traceparent",
        "cookie",
    ] {
        assert!(!headers.contains_key(absent), "{absent} was forwarded");
    }
}

#[cfg(feature = "otel-033")]
#[tokio::test]
async fn the_request_span_is_exported_below_the_client_span() {
    use rda_base::trace::TraceContext;
    use rda_http::otlp::{OtlpConfig, OtlpPipeline};

    use crate::telemetry::tests::{collector, contains, subscriber, wait_for};

    let discord = Discord::ok();
    let proxy = Arc::new(proxy(&discord, 10_000));
    let (endpoint, received) = collector();
    let pipeline = OtlpPipeline::start(
        &OtlpConfig::new(endpoint)
            .service_name("rda-proxy-rest")
            .without_metrics(),
    )
    .unwrap();
    let client = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    {
        // The test runtime runs everything on this thread.
        let _subscriber = tracing::subscriber::set_default(subscriber(&pipeline));
        let response = send(
            &proxy,
            request("GET", "/api/v10/channels/1").header("traceparent", client),
        )
        .await;
        assert_eq!(response.status(), 200);
    }
    pipeline.flush();
    let (line, body) = tokio::task::spawn_blocking(move || {
        wait_for(&received, "POST /v1/traces ", Duration::from_secs(60))
    })
    .await
    .unwrap();
    assert_eq!(line, "POST /v1/traces HTTP/1.1");
    assert!(contains(&body, b"proxy.request"));
    assert!(contains(&body, b"rda-proxy-rest"));
    // In the client's trace, with the client's span as its parent.
    let client = TraceContext::from_traceparent(client).unwrap();
    assert!(contains(&body, &client.trace_id().to_be_bytes()));
    assert!(contains(&body, &client.span_id().to_be_bytes()));
    pipeline.shutdown();
}

#[tokio::test]
async fn webhook_token_routes_go_without_the_bot_token() {
    let discord = Discord::ok();
    let proxy = Arc::new(proxy(&discord, 10_000));
    let execute = send(
        &proxy,
        request("POST", "/api/v10/webhooks/5/webhook-secret"),
    )
    .await;
    assert_eq!(execute.status(), 200);
    let edit = send(&proxy, request("GET", "/api/v10/webhooks/5")).await;
    assert_eq!(edit.status(), 200);
    let seen = discord.seen.lock().unwrap();
    assert!(
        !seen[0].0.headers().contains_key("authorization"),
        "the bot token went with a webhook-token route"
    );
    assert_eq!(
        seen[1].0.headers()["authorization"],
        format!("Bot {TOKEN}").as_str(),
        "a webhook route without its token needs the bot token"
    );
}

#[tokio::test]
async fn unauthenticated_and_unknown_requests_never_reach_discord() {
    let discord = Discord::ok();
    let proxy = Arc::new(proxy(&discord, 10_000));
    let with = |secret: &str, authorization: &str| {
        Request::get("http://proxy/api/v10/users/@me")
            .header("proxy-authorization", secret)
            .header("authorization", authorization)
    };
    let bearer_secret = format!("Bearer {SECRET}");
    let bot = format!("Bot {TOKEN}");
    let no_secret = Request::get("http://proxy/api/v10/users/@me").header("authorization", &bot);
    let wrong_secret = with("Bearer wrong", &bot);
    let wrong_token = with(&bearer_secret, "Bot other.x");
    let bearer = with(&bearer_secret, "Bearer user-token");
    let no_token = Request::get("http://proxy/api/v10/users/@me")
        .header("proxy-authorization", &bearer_secret);
    for builder in [no_secret, wrong_secret, wrong_token, bearer, no_token] {
        let response = send(&proxy, builder).await;
        assert_eq!(response.status(), 407);
        assert_eq!(refusal(&response), Some("auth"));
    }
    for path in [
        "/api/v10/channels/1/../../users/@me",
        "/api/v10/channels/1%2F..%2Fusers",
        "/api/v10/channels/1%2f..%2fusers",
        "/api/v10/channels/1/%2e%2E/users",
        "/api/v10/channels/1%5Cusers",
        "/api/v9/users/@me",
        "/api/v10/not/a/route",
        "/users/@me",
    ] {
        let response = send(&proxy, request("GET", path)).await;
        assert_eq!(response.status(), 404, "{path}");
        assert_eq!(refusal(&response), Some("route"), "{path}");
    }
    let response = send(&proxy, request("OPTIONS", "/api/v10/users/@me")).await;
    assert_eq!(refusal(&response), Some("route"));
    assert!(discord.seen().is_empty());
}

#[tokio::test]
async fn a_global_429_holds_the_next_request_and_counts_as_invalid() {
    let discord = Discord::new(|_, index| {
        Ok(match index {
            0 => (
                429,
                vec![
                    ("x-ratelimit-global", "true"),
                    ("x-ratelimit-scope", "global"),
                    ("retry-after", "1"),
                    ("content-type", "application/json"),
                ],
                Duration::ZERO,
            ),
            _ => (200, Vec::new(), Duration::ZERO),
        })
    });
    let proxy = Arc::new(proxy(&discord, 10_000));
    let first = send(&proxy, request("GET", "/api/v10/users/@me")).await;
    assert_eq!(first.status(), 429, "Discord's 429 is passed on");
    assert_eq!(refusal(&first), None);
    // The body has no `retry_after`, so the header's 1 s applies.
    let second = send(&proxy, request("GET", "/api/v10/channels/9")).await;
    assert_eq!(second.status(), 200);
    let seen = discord.seen();
    assert!(seen[1].1 - seen[0].1 >= Duration::from_millis(900));
    let metrics = proxy.metrics.render();
    assert!(
        metrics.contains("rda_rest_429_total{scope=\"global\"} 1"),
        "{metrics}"
    );
}

#[tokio::test]
async fn the_brake_stops_all_but_interactions_near_the_invalid_limit() {
    let discord = Discord::new(|request, _| {
        let status = if request.uri().path().contains("interactions") {
            204
        } else {
            403
        };
        Ok((status, Vec::new(), Duration::ZERO))
    });
    let proxy = Arc::new(proxy(&discord, 2));
    for _ in 0..2 {
        assert_eq!(
            send(&proxy, request("GET", "/api/v10/guilds/1"))
                .await
                .status(),
            403
        );
    }
    let braked = send(&proxy, request("GET", "/api/v10/guilds/1")).await;
    assert_eq!(braked.status(), 503);
    assert_eq!(refusal(&braked), Some("brake"));
    assert_eq!(braked.headers()["x-rda-invalid-requests"], "2");
    let callback = send(
        &proxy,
        request("POST", "/api/v10/interactions/5/interaction-token/callback"),
    )
    .await;
    assert_eq!(callback.status(), 204);
}

#[tokio::test]
async fn a_cloudflare_ban_holds_all_but_interactions_until_it_ends() {
    // A 429 from Cloudflare's edge: no rate limit headers, a `cf-ray` and
    // no `via` from Discord's servers.
    let discord = Discord::new(|request, _| {
        Ok(if request.uri().path().contains("interactions") {
            (204, Vec::new(), Duration::ZERO)
        } else {
            (
                429,
                vec![("retry-after", "600"), ("cf-ray", "8f0e1d2c3b4a5968-FRA")],
                Duration::ZERO,
            )
        })
    });
    let proxy = Arc::new(proxy(&discord, 10_000));
    let banned = send(&proxy, request("GET", "/api/v10/guilds/1")).await;
    assert_eq!(banned.status(), 429);
    let held = send(&proxy, request("GET", "/api/v10/channels/9")).await;
    assert_eq!(refusal(&held), Some("ratelimited"));
    assert_eq!(discord.seen().len(), 1, "the held request never left");
    let callback = send(
        &proxy,
        request("POST", "/api/v10/interactions/5/interaction-token/callback"),
    )
    .await;
    assert_eq!(callback.status(), 204);
    assert_eq!(discord.seen().len(), 2);
}

#[tokio::test]
async fn a_ban_also_stops_the_requests_that_already_wait() {
    let discord = Discord::new(|_, index| {
        Ok(if index == 0 {
            // One request at a time for this bucket.
            (
                200,
                vec![
                    ("x-ratelimit-limit", "1"),
                    ("x-ratelimit-remaining", "0"),
                    ("x-ratelimit-reset-after", "0.6"),
                    ("x-ratelimit-bucket", "one"),
                ],
                Duration::ZERO,
            )
        } else {
            (
                429,
                vec![("retry-after", "600"), ("cf-ray", "8f0e1d2c3b4a5968-FRA")],
                Duration::ZERO,
            )
        })
    });
    let proxy = Arc::new(proxy(&discord, 10_000));
    send(&proxy, request("GET", "/api/v10/channels/9")).await;
    let waiting = tokio::spawn({
        let proxy = Arc::clone(&proxy);
        async move { send(&proxy, request("GET", "/api/v10/channels/9")).await }
    });
    RealClock::new().sleep(Duration::from_millis(100)).await;
    let banned = send(&proxy, request("GET", "/api/v10/guilds/1")).await;
    assert_eq!(banned.status(), 429);
    let held = waiting.await.unwrap();
    assert_eq!(refusal(&held), Some("ratelimited"));
    assert_eq!(discord.seen().len(), 2, "the waiting request never left");
}

#[tokio::test]
async fn an_answer_counts_even_when_the_client_is_gone() {
    let discord = Discord::new(|_, _| Ok((403, Vec::new(), Duration::from_millis(200))));
    let proxy = Arc::new(proxy(&discord, 10_000));
    let client = tokio::spawn({
        let proxy = Arc::clone(&proxy);
        async move { send(&proxy, request("GET", "/api/v10/guilds/1")).await }
    });
    let clock = RealClock::new();
    while discord.seen().is_empty() {
        clock.sleep(Duration::from_millis(5)).await;
    }
    client.abort();
    let counted = async {
        while !proxy.metrics.render().contains("status=\"403\"") {
            clock.sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::select! {
        () = counted => {}
        () = clock.sleep(Duration::from_secs(5)) => panic!("the answer was not counted"),
    }
}

/// A shared counter in memory that starts near the limit.
struct Shared(Mutex<u32>);

impl SharedCounters for Shared {
    fn add_invalid(&self, count: u32) -> BoxFuture<'_, Result<u32, SharedCountersError>> {
        let mut total = self.0.lock().unwrap();
        *total += count;
        let total = *total;
        Box::pin(async move { Ok(total) })
    }
}

#[tokio::test]
async fn shared_counts_from_other_processes_brake_this_one() {
    let discord = Discord::new(|_, _| Ok((403, Vec::new(), Duration::ZERO)));
    let proxy =
        Arc::new(proxy(&discord, 10_000).with_shared_counters(Arc::new(Shared(Mutex::new(9_499)))));
    assert_eq!(
        send(&proxy, request("GET", "/api/v10/guilds/1"))
            .await
            .status(),
        403
    );
    let braked = send(&proxy, request("GET", "/api/v10/guilds/1")).await;
    assert_eq!(refusal(&braked), Some("brake"));
}

#[tokio::test]
async fn the_shared_count_is_refreshed_without_own_invalid_requests() {
    let discord = Discord::new(|_, _| Ok((200, Vec::new(), Duration::ZERO)));
    let proxy =
        Arc::new(proxy(&discord, 10_000).with_shared_counters(Arc::new(Shared(Mutex::new(9_500)))));
    let clock = RealClock::new();
    // Stops after the first read; the next would come five seconds later.
    proxy
        .refresh_shared(clock.sleep(Duration::from_millis(200)))
        .await;
    let braked = send(&proxy, request("GET", "/api/v10/guilds/1")).await;
    assert_eq!(refusal(&braked), Some("brake"));
    assert!(discord.seen().is_empty(), "nothing reached Discord");
}

/// Two proxies behind one address share their count through a real Redis
/// server; runs only when `RDA_TEST_REDIS_URL` is set.
#[tokio::test]
async fn proxies_share_the_count_through_redis() {
    use rda_redis::{RedisSharedCounters, RedisStore};

    let Some(url) = crate::test_redis::url() else {
        return;
    };
    // Unique per run; the counter expires ten minutes after its last write.
    let prefix = format!(
        "rda-test:proxy:{}:{}:",
        std::process::id(),
        RealClock::new().wall().as_unix_millis()
    );
    let counter = || async {
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        Arc::new(RedisSharedCounters::new(store, "egress"))
    };
    let failing = Discord::new(|_, _| Ok((403, Vec::new(), Duration::ZERO)));
    let one = Arc::new(proxy(&failing, 10).with_shared_counters(counter().await));
    for _ in 0..10 {
        let _ = send(&one, request("GET", "/api/v10/guilds/1")).await;
    }
    let healthy = Discord::new(|_, _| Ok((200, Vec::new(), Duration::ZERO)));
    let two = Arc::new(proxy(&healthy, 10).with_shared_counters(counter().await));
    two.refresh_shared(RealClock::new().sleep(Duration::from_millis(500)))
        .await;
    let braked = send(&two, request("GET", "/api/v10/guilds/1")).await;
    assert_eq!(refusal(&braked), Some("brake"));
    assert!(healthy.seen().is_empty());
}

#[tokio::test]
async fn upstream_failures_are_marked_and_never_retried() {
    let discord = Discord::new(|_, index| {
        Err(if index == 0 {
            TransportErrorKind::Connect
        } else {
            TransportErrorKind::Timeout
        })
    });
    let proxy = Arc::new(proxy(&discord, 10_000));
    let connect = send(&proxy, request("GET", "/api/v10/users/@me")).await;
    assert_eq!(
        (connect.status().as_u16(), refusal(&connect)),
        (502, Some("upstream"))
    );
    let timeout = send(&proxy, request("POST", "/api/v10/channels/1/messages")).await;
    assert_eq!(
        (timeout.status().as_u16(), refusal(&timeout)),
        (504, Some("upstream"))
    );
    assert_eq!(discord.seen().len(), 2);
}

/// Starts the proxy and its management port on loopback; returns their
/// addresses and the tracker and stop signal of the connections.
async fn start(proxy: Arc<Proxy>) -> (String, String, TaskTracker) {
    let data = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let management = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let urls = (
        format!("http://{}/api/v10", data.local_addr().unwrap()),
        format!("http://{}", management.local_addr().unwrap()),
    );
    let tracker = TaskTracker::new();
    let stop = tracker.cancellation().child();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    tokio::spawn(serve(
        data,
        proxy.clone(),
        1 << 20,
        tracker.clone(),
        stop.clone(),
        clock.clone(),
        None,
    ));
    let handler: Arc<dyn Handler> = Arc::new(Management(proxy));
    tokio::spawn(serve(
        management,
        handler,
        1 << 16,
        tracker.clone(),
        stop,
        clock,
        None,
    ));
    (urls.0, urls.1, tracker)
}

fn client(url: &str) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new(TOKEN).unwrap())
        .base_url("https://discord.test/api/v10")
        .rest_proxy(RestProxy::new(url).secret(ProxySecret::new(SECRET).unwrap()))
        .build(&runtime, Arc::new(RealClock::new()))
        .unwrap();
    http
}

fn messages() -> Route {
    Route::new(
        Method::Post,
        "/channels/{channel_id}/messages",
        Major::Channel(1),
        RouteKind::Standard,
        "/channels/1/messages".to_owned(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_clients_share_one_bucket_through_the_proxy() {
    // One request per 400 ms window on the bucket.
    let discord = Discord::new(|_, _| {
        Ok((
            200,
            vec![
                ("x-ratelimit-bucket", "b1"),
                ("x-ratelimit-limit", "1"),
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset-after", "0.4"),
            ],
            Duration::ZERO,
        ))
    });
    let proxy = Arc::new(proxy(&discord, 10_000));
    let (url, management, _tracker) = start(proxy).await;
    let (a, b) = (client(&url), client(&url));
    let route = messages();
    let wait = Duration::from_secs(5);
    let (first, second) =
        tokio::join!(a.request(&route, None, wait), b.request(&route, None, wait));
    first.unwrap();
    second.unwrap();
    let seen = discord.seen();
    assert_eq!(seen.len(), 2);
    assert!(
        seen[1].1 - seen[0].1 >= Duration::from_millis(350),
        "the second client waited for the shared bucket"
    );
    let metrics = reqwest_get(&format!("{management}/metrics")).await;
    assert!(
        metrics.contains(
            "route=\"/channels/{channel_id}/messages\",method=\"POST\",status=\"200\"} 2"
        ),
        "{metrics}"
    );
}

/// The answer to the request head `head`, whose body never follows.
async fn answer_to_head(address: &str, head: String) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    stream.write_all(head.as_bytes()).await.unwrap();
    let mut answer = String::new();
    // Up to the end of the connection.
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_string(&mut answer))
        .await
        .expect("the proxy does not wait for the body")
        .unwrap();
    answer
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_is_refused_before_its_body_arrives() {
    let discord = Discord::ok();
    let (url, _, _tracker) = start(Arc::new(proxy(&discord, 10_000))).await;
    let address = url
        .trim_start_matches("http://")
        .trim_end_matches("/api/v10");
    let secret = format!("proxy-authorization: Bearer {SECRET}\r\n");
    let bot = format!("authorization: Bot {TOKEN}\r\n");
    for (path, headers, status, reason) in [
        ("channels/1/messages", bot.clone(), "407", "auth"),
        ("channels/1/messages", secret.clone(), "407", "auth"),
        ("not/a/route", format!("{secret}{bot}"), "404", "route"),
    ] {
        let answer = answer_to_head(
            address,
            format!(
                "POST /api/v10/{path} HTTP/1.1\r\nhost: proxy\r\n{headers}content-length: 1000\r\n\r\n"
            ),
        )
        .await;
        assert!(
            answer.starts_with(&format!("HTTP/1.1 {status}")),
            "{answer}"
        );
        let answer = answer.to_lowercase();
        assert!(
            answer.contains(&format!("x-rda-proxy: {reason}")),
            "{answer}"
        );
        assert!(answer.contains("connection: close"), "{answer}");
    }
    assert!(discord.seen().is_empty());
}

/// A plain GET with the HTTP client the proxy uses for Discord.
async fn reqwest_get(url: &str) -> String {
    let transport = rda_http::transport::ReqwestTransport::new(&Default::default()).unwrap();
    let response = transport
        .send(Request::get(url).body(Bytes::new()).unwrap())
        .await
        .unwrap();
    String::from_utf8(response.into_body().to_vec()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_finishes_requests_in_flight() {
    let discord = Discord::new(|_, _| Ok((200, Vec::new(), Duration::from_millis(300))));
    let proxy = Arc::new(proxy(&discord, 10_000));
    let (url, management, tracker) = start(proxy.clone()).await;
    let http = client(&url);
    let in_flight = tokio::spawn(async move {
        http.request(&messages(), None, Duration::from_secs(5))
            .await
    });
    // Wait until the request reached Discord, so it is in flight when the
    // proxy stops accepting, however slow the machine is.
    let clock = RealClock::new();
    for _ in 0..500 {
        if !discord.seen().is_empty() {
            break;
        }
        clock.sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !discord.seen().is_empty(),
        "the request never reached Discord"
    );
    proxy.stop_accepting();
    assert!(
        reqwest_get(&format!("{management}/readyz"))
            .await
            .contains("shutting down")
    );
    tracker
        .shutdown(&RealClock::new(), Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(in_flight.await.unwrap().unwrap().status(), 200);
}

/// Runs [`log_capture`] alone in a child process of this test binary.
/// Tracing keeps process-wide state (the subscriber registry, cached
/// callsite interest, the level hint) that other tests running at the
/// same time disturb, so a capturing subscriber in the shared process
/// misses events at random.
#[test]
fn logs_never_show_tokens_or_secrets() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "tests::log_capture",
            "--ignored",
            "--test-threads=1",
            "--nocapture",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "the log capture failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("1 passed"),
        "the log capture did not run: {stdout}"
    );
}

/// Sends requests whose credentials must never reach the logs, with a
/// global subscriber capturing every level. Run through
/// [`logs_never_show_tokens_or_secrets`], as the only test in its process.
#[test]
#[ignore = "run by logs_never_show_tokens_or_secrets in a process of its own"]
fn log_capture() {
    let buffer = Arc::new(Mutex::new(Vec::new()));
    let writer = {
        let buffer = buffer.clone();
        move || Capture(buffer.clone())
    };
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(writer)
        .finish();
    // Global: this is the only test in its process.
    tracing::subscriber::set_global_default(subscriber).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let discord = Discord::new(|_, index| match index {
            0 => Ok((403, Vec::new(), Duration::ZERO)),
            1 => Ok((429, vec![("retry-after", "0")], Duration::ZERO)),
            _ => Err(TransportErrorKind::Other),
        });
        let proxy = Arc::new(proxy(&discord, 10_000));
        send(&proxy, request("GET", "/api/v10/guilds/1")).await;
        send(
            &proxy,
            request("POST", "/api/v10/webhooks/1/webhook-token-value"),
        )
        .await;
        send(
            &proxy,
            request(
                "POST",
                "/api/v10/interactions/5/interaction-token-value/callback",
            ),
        )
        .await;
    });
    let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("proxy.request"),
        "the test produced logs: {logs}"
    );
    for secret in [
        TOKEN,
        SECRET,
        "webhook-token-value",
        "interaction-token-value",
    ] {
        assert!(!logs.contains(secret), "`{secret}` leaked: {logs}");
    }
}

/// Writes log output into a shared buffer.
struct Capture(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// TLS with required client certificates from the test CA, as
/// `--tls-cert-file`, `--tls-key-file` and `--tls-client-ca-file` set it.
fn mutual_tls() -> crate::tls::ServerTls {
    let value = |flag: &str| {
        let file = match flag {
            "--tls-cert-file" => "server.pem",
            "--tls-key-file" => "server-key.pem",
            "--tls-client-ca-file" => "ca.pem",
            _ => return None,
        };
        Some((flag.to_owned(), file.to_owned()))
    };
    let read = |_: &str, file: &str| Ok(tls_fixture_text(file));
    crate::tls::load(&value, &read, crate::tls::ClientCa::Required)
        .unwrap()
        .unwrap()
}

fn tls_fixture_text(file: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/../rda-rt/tests/fixtures/tls/{file}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mutual_tls_admits_only_clients_with_a_certificate_from_the_ca() {
    use rda_http::proxy::{Identity, ProxyTls, TrustRoots};

    let discord = Discord::ok();
    let data = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}/api/v10", data.local_addr().unwrap());
    let tracker = TaskTracker::new();
    tokio::spawn(serve(
        data,
        Arc::new(proxy(&discord, 10_000)),
        1 << 20,
        tracker.clone(),
        tracker.cancellation().child(),
        Arc::new(RealClock::new()),
        Some(mutual_tls()),
    ));
    let pem = |file: &str| tls_fixture_text(file).into_bytes();
    let ca = TrustRoots::from_pem(&pem("ca.pem")).unwrap();
    let client_with = |tls: ProxyTls| {
        let runtime = TokioRuntime::new(TaskTracker::new());
        let (http, _task) = Http::builder(Token::new(TOKEN).unwrap())
            .base_url("https://discord.test/api/v10")
            .rest_proxy(
                RestProxy::new(&url)
                    .secret(ProxySecret::new(SECRET).unwrap())
                    .tls(tls),
            )
            .build(&runtime, Arc::new(RealClock::new()))
            .unwrap();
        http
    };
    let wait = Duration::from_secs(5);
    let worker = client_with(
        ProxyTls::new()
            .trust(ca.clone())
            .identity(Identity::from_pem(&pem("client.pem"), &pem("client-key.pem")).unwrap()),
    );
    worker.request(&messages(), None, wait).await.unwrap();
    assert_eq!(discord.seen().len(), 1);

    let anonymous = client_with(ProxyTls::new().trust(ca.clone()));
    assert!(anonymous.request(&messages(), None, wait).await.is_err());
    let intruder = client_with(ProxyTls::new().trust(ca).identity(
        Identity::from_pem(&pem("other-client.pem"), &pem("other-client-key.pem")).unwrap(),
    ));
    assert!(intruder.request(&messages(), None, wait).await.is_err());
    assert_eq!(
        discord.seen().len(),
        1,
        "refused clients never reach Discord"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn snapshots_over_tls_need_a_client_certificate_but_health_checks_do_not() {
    use rda_http::proxy::{Identity, ProxyTls, TrustRoots};
    use rda_http::transport::ReqwestTransport;

    use crate::gateway::{GatewayManagement, GatewayStats, health::Snapshots};

    let value = |flag: &str| {
        let file = match flag {
            "--tls-cert-file" => "server.pem",
            "--tls-key-file" => "server-key.pem",
            "--tls-client-ca-file" => "ca.pem",
            _ => return None,
        };
        Some((flag.to_owned(), file.to_owned()))
    };
    let read = |_: &str, file: &str| Ok(tls_fixture_text(file));
    let tls = crate::tls::load(&value, &read, crate::tls::ClientCa::Optional)
        .unwrap()
        .unwrap();
    let management = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("https://{}", management.local_addr().unwrap());
    let tracker = TaskTracker::new();
    let handler = GatewayManagement::new(Arc::new(GatewayStats::default())).snapshots(Snapshots {
        cache: Arc::new(rda_cache::Cache::new()),
        partitions: 4,
        secret: None,
        client_certificates: true,
    });
    tokio::spawn(serve(
        management,
        Arc::new(handler),
        1 << 16,
        tracker.clone(),
        tracker.cancellation().child(),
        Arc::new(RealClock::new()),
        Some(tls),
    ));
    let pem = |file: &str| tls_fixture_text(file).into_bytes();
    let ca = ProxyTls::new().trust(TrustRoots::from_pem(&pem("ca.pem")).unwrap());
    let worker = ca
        .clone()
        .identity(Identity::from_pem(&pem("client.pem"), &pem("client-key.pem")).unwrap());
    let status = |tls: ProxyTls, path: &str| {
        let url = format!("{base}{path}");
        async move {
            let transport = ReqwestTransport::with_proxy_tls(&Default::default(), &tls).unwrap();
            let request = Request::get(url).body(Bytes::new()).unwrap();
            transport.send(request).await.unwrap().status().as_u16()
        }
    };
    assert_eq!(status(ca.clone(), "/healthz").await, 200);
    assert_eq!(status(ca, "/snapshot/0").await, 407);
    assert_eq!(status(worker, "/snapshot/0").await, 200);
}

#[tokio::test]
async fn a_request_waits_as_long_as_its_client_allows() {
    // One request per second in the channel's bucket.
    let discord = Discord::new(|_, _| {
        Ok((
            200,
            vec![
                ("x-ratelimit-bucket", "b"),
                ("x-ratelimit-limit", "1"),
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset-after", "12"),
            ],
            Duration::ZERO,
        ))
    });
    let proxy = Arc::new(proxy(&discord, 10_000));
    let get = || request("GET", "/api/v10/channels/1");
    assert_eq!(send(&proxy, get()).await.status(), 200);
    // The default for its priority (10 s) is not enough, and is what a
    // client gets that does not send the header.
    let refused = send(&proxy, get()).await;
    assert_eq!(refusal(&refused), Some("ratelimited"));
    for never in ["0", "1000"] {
        let refused = send(&proxy, get().header("x-rda-max-wait", never)).await;
        assert_eq!(refusal(&refused), Some("ratelimited"), "{never}");
        let after = refused.headers()["retry-after"].to_str().unwrap();
        assert!((1..=12).contains(&after.parse::<u32>().unwrap()), "{after}");
    }
    let mut waiting = std::pin::pin!(send(&proxy, get().header("x-rda-max-wait", "30000")));
    let early = tokio::time::timeout(Duration::from_millis(500), &mut waiting).await;
    assert!(early.is_err(), "it waits instead of being refused");
    assert_eq!(discord.seen().len(), 1);
}

#[tokio::test]
async fn uploads_get_the_time_of_an_upload_on_the_way_to_discord() {
    use rda_http::transport::RequestTimeout;

    let discord = Discord::ok();
    let proxy = Arc::new(proxy(&discord, 10_000));
    let post = || request("POST", "/api/v10/channels/1/messages");
    let upload = post().header("content-type", "multipart/form-data; boundary=x");
    send(&proxy, upload).await;
    send(&proxy, post().header("content-type", "application/json")).await;
    let seen = discord.seen.lock().unwrap();
    let time = |index: usize| {
        let request: &Request<Bytes> = &seen[index].0;
        let timeout = request.extensions().get::<RequestTimeout>();
        timeout
            .copied()
            .unwrap_or_default()
            .over(Duration::from_secs(15))
    };
    assert_eq!(
        (time(0), time(1)),
        (Duration::from_secs(120), Duration::from_secs(15))
    );
}

/// A request as `bot`, answered with its status.
async fn status_for(proxy: &Arc<Proxy>, bot: &str) -> u16 {
    let request = Request::builder()
        .method("GET")
        .uri("http://proxy/api/v10/channels/1/messages")
        .header("proxy-authorization", format!("Bearer {SECRET}"))
        .header("authorization", format!("Bot {bot}"));
    send(proxy, request).await.status().as_u16()
}

#[tokio::test]
async fn a_changed_token_list_keeps_the_limits_of_the_bots_that_stay() {
    // The first answer empties a bucket that stays empty for an hour.
    let discord = Discord::new(|_, _| {
        Ok((
            200,
            vec![
                ("x-ratelimit-bucket", "b1"),
                ("x-ratelimit-limit", "1"),
                ("x-ratelimit-remaining", "0"),
                ("x-ratelimit-reset-after", "3600"),
            ],
            Duration::ZERO,
        ))
    });
    let proxy = Arc::new(proxy(&discord, 10_000));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let tokens = |list: &[&str]| -> Vec<Token> {
        list.iter().map(|text| Token::new(*text).unwrap()).collect()
    };
    assert_eq!(status_for(&proxy, TOKEN).await, 200);
    assert_eq!(status_for(&proxy, "second-bot.a").await, 407, "unknown");

    let (added, removed) = proxy.set_tokens(&tokens(&[TOKEN, "second-bot.a"]), &runtime);
    assert_eq!((added.len(), removed.len()), (1, 0));
    assert_eq!(status_for(&proxy, "second-bot.a").await, 200);
    assert_eq!(
        status_for(&proxy, TOKEN).await,
        503,
        "its empty bucket is still known"
    );

    let (added, removed) = proxy.set_tokens(&tokens(&["second-bot.a"]), &runtime);
    assert_eq!((added.len(), removed.len()), (0, 1));
    assert_eq!(status_for(&proxy, TOKEN).await, 407, "removed");
    let unchanged = proxy.set_tokens(&tokens(&["second-bot.a"]), &runtime);
    assert_eq!(unchanged, (vec![], vec![]));
}

#[tokio::test(start_paused = true)]
async fn the_tokens_file_is_followed_and_a_broken_one_changes_nothing() {
    let discord = Discord::new(|_, _| Ok((200, vec![], Duration::ZERO)));
    let proxy = Arc::new(proxy(&discord, 10_000));
    let directory = tempfile_directory("tokens-file");
    let path = directory.join("tokens.txt");
    let write = |text: &str| std::fs::write(&path, text).unwrap();
    write(TOKEN);
    let file = crate::config::TokensFile::new(path.to_str().unwrap().to_owned());
    let clock = Arc::new(rda_rt::test::TestClock::new(
        rda_base::time::Wall::from_unix_millis(0),
    ));
    let following = tokio::spawn({
        let (proxy, clock) = (proxy.clone(), clock.clone());
        async move {
            let runtime = TokioRuntime::new(TaskTracker::new());
            crate::reload::follow(&proxy, &file, &runtime, &*clock).await;
        }
    });
    // Paused time moves on only while nothing runs, the reading included.
    // A change counts from the second read that finds it.
    let settle = || clock.sleep(crate::reload::EVERY * 4);
    settle().await;
    write(&format!("{TOKEN}\nsecond-bot.a\n"));
    settle().await;
    assert_eq!(status_for(&proxy, "second-bot.a").await, 200);

    for broken in ["", "# no bots\n", "not a token\n"] {
        write(broken);
        settle().await;
        assert_eq!(status_for(&proxy, "second-bot.a").await, 200, "{broken:?}");
    }
    std::fs::remove_file(&path).unwrap();
    settle().await;
    assert_eq!(status_for(&proxy, "second-bot.a").await, 200);

    write("second-bot.a\n");
    settle().await;
    assert_eq!(status_for(&proxy, TOKEN).await, 407);
    following.abort();
    std::fs::remove_dir_all(&directory).unwrap();
}

/// A new empty directory for one test.
fn tempfile_directory(name: &str) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("rda-proxy-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}
