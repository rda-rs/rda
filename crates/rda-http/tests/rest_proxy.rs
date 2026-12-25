//! A client set up with a REST proxy, against a scripted transport.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Wall, secs};
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::proxy::{ProxyRefusal, ProxySecret, RestProxy};
use rda_http::route::{Major, Method, Route, RouteKind};
use rda_http::transport::{Transport, TransportError, TransportErrorKind};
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

fn response(status: u16, headers: &[(&str, &str)]) -> Reply {
    let mut builder = http::Response::builder().status(status);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    Ok(builder.body(Bytes::from_static(b"{}")).unwrap())
}

fn client(replies: impl IntoIterator<Item = Reply>) -> (Http, Arc<Script>) {
    let script = Arc::new(Script {
        replies: Mutex::new(replies.into_iter().collect()),
        seen: Mutex::default(),
    });
    let clock = TestClock::new(Wall::from_unix_millis(0));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .base_url("https://discord.test/api/v10")
        .rest_proxy(
            RestProxy::new("http://127.0.0.1:9/api/v10/")
                .secret(ProxySecret::new("proxy-secret").unwrap()),
        )
        .transport(script.clone())
        .build(&runtime, Arc::new(clock))
        .unwrap();
    (http, script)
}

fn messages(method: Method) -> Route {
    Route::new(
        method,
        "/channels/{channel_id}/messages",
        Major::Channel(1),
        RouteKind::Standard,
        "/channels/1/messages".to_owned(),
    )
}

fn header<'a>(request: &'a http::Request<Bytes>, name: &str) -> Option<&'a str> {
    request.headers().get(name).and_then(|v| v.to_str().ok())
}

#[tokio::test(start_paused = true)]
async fn bot_routes_go_to_the_proxy_with_its_secret_and_the_priority() {
    let (http, script) = client([response(200, &[])]);
    http.request(&messages(Method::Get), None, secs(1))
        .await
        .unwrap();
    let seen = script.seen.lock().unwrap();
    let request = &seen[0];
    assert_eq!(
        request.uri().to_string(),
        "http://127.0.0.1:9/api/v10/channels/1/messages"
    );
    assert_eq!(header(request, "authorization"), Some("Bot abc.def"));
    assert_eq!(
        header(request, "proxy-authorization"),
        Some("Bearer proxy-secret")
    );
    assert!(request.headers()["proxy-authorization"].is_sensitive());
    assert_eq!(header(request, "x-rda-priority"), Some("realtime"));
}

#[tokio::test(start_paused = true)]
async fn a_priority_scope_sets_the_default_and_a_request_may_override_it() {
    use rda_http::client::Priority;
    use rda_model::id::ChannelId;

    let (http, script) = client([response(200, &[]), response(200, &[])]);
    Priority::Background
        .scope(async {
            http.request(&messages(Method::Get), None, secs(1))
                .await
                .unwrap();
            // The body does not parse; only the header matters here.
            let _ = http
                .api()
                .get_channel(ChannelId::new(1).unwrap())
                .priority(Priority::Bulk)
                .await;
        })
        .await;
    let seen = script.seen.lock().unwrap();
    assert_eq!(header(&seen[0], "x-rda-priority"), Some("background"));
    assert_eq!(header(&seen[1], "x-rda-priority"), Some("bulk"));
}

#[tokio::test(start_paused = true)]
async fn interaction_responses_go_straight_to_discord() {
    let (http, script) = client([response(204, &[])]);
    let callback = Route::new(
        Method::Post,
        "/interactions/{interaction_id}/{interaction_token}/callback",
        Major::webhook(5, Some("interaction-token")),
        RouteKind::Interaction,
        "/interactions/5/interaction-token/callback".to_owned(),
    );
    http.request(&callback, None, Duration::ZERO).await.unwrap();
    let seen = script.seen.lock().unwrap();
    assert!(
        seen[0]
            .uri()
            .to_string()
            .starts_with("https://discord.test/api/v10/interactions/5/")
    );
    assert_eq!(header(&seen[0], "proxy-authorization"), None);
    assert_eq!(header(&seen[0], "x-rda-priority"), None);
}

#[tokio::test(start_paused = true)]
async fn requests_inside_a_trace_send_it_to_the_proxy() {
    use rda_base::trace::TraceContext;

    const TRACE: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let (http, script) = client([response(200, &[]), response(200, &[]), response(204, &[])]);
    http.request(&messages(Method::Get), None, secs(1))
        .await
        .unwrap();
    let callback = Route::new(
        Method::Post,
        "/interactions/{interaction_id}/{interaction_token}/callback",
        Major::webhook(5, Some("interaction-token")),
        RouteKind::Interaction,
        "/interactions/5/interaction-token/callback".to_owned(),
    );
    TraceContext::from_traceparent(TRACE)
        .unwrap()
        .scope(async {
            http.request(&messages(Method::Get), None, secs(1))
                .await
                .unwrap();
            http.request(&callback, None, Duration::ZERO).await.unwrap();
        })
        .await;
    let seen = script.seen.lock().unwrap();
    assert_eq!(header(&seen[0], "traceparent"), None, "outside a trace");
    assert_eq!(header(&seen[1], "traceparent"), Some(TRACE));
    assert_eq!(
        header(&seen[2], "traceparent"),
        None,
        "never to Discord itself"
    );
}

#[tokio::test(start_paused = true)]
async fn proxy_auth_refusals_never_start_the_token_check() {
    let (http, script) = client([response(407, &[("x-rda-proxy", "auth")])]);
    let error = http
        .request(&messages(Method::Get), None, secs(1))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        HttpError::Proxy {
            refusal: ProxyRefusal::Auth,
            status: 407,
            ..
        }
    ));
    assert!(error.to_string().contains("proxy secret"), "{error}");
    // No `GET /users/@me` followed, and the next request is sent normally.
    assert_eq!(script.seen.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn proxy_rate_limits_and_brakes_become_the_usual_errors() {
    let (http, _script) = client([
        response(503, &[("x-rda-proxy", "ratelimited"), ("retry-after", "3")]),
        response(
            503,
            &[("x-rda-proxy", "brake"), ("x-rda-invalid-requests", "9600")],
        ),
    ]);
    let limited = http
        .request(&messages(Method::Post), None, secs(1))
        .await
        .unwrap_err();
    assert!(
        matches!(limited, HttpError::RateLimited { retry_after, .. } if retry_after == secs(3)),
        "{limited:?}"
    );
    let braked = http
        .request(&messages(Method::Post), None, secs(1))
        .await
        .unwrap_err();
    assert!(matches!(
        braked,
        HttpError::InvalidRequestBrake { count: 9600, .. }
    ));
}

#[tokio::test(start_paused = true)]
async fn upstream_failures_follow_the_network_error_rules() {
    let (http, script) = client([
        response(502, &[("x-rda-proxy", "upstream")]),
        response(200, &[]),
        response(504, &[("x-rda-proxy", "upstream")]),
    ]);
    // An idempotent GET is retried after the proxy could not connect.
    http.request(&messages(Method::Get), None, secs(1))
        .await
        .unwrap();
    // A POST is not: Discord may have applied it.
    let error = http
        .request(&messages(Method::Post), None, secs(1))
        .await
        .unwrap_err();
    match error {
        HttpError::Transport { source, .. } => {
            assert_eq!(source.kind(), TransportErrorKind::Timeout);
            assert!(source.maybe_applied());
        }
        other => panic!("expected a transport error, got {other:?}"),
    }
    assert_eq!(script.seen.lock().unwrap().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn discord_answers_forwarded_by_the_proxy_are_handled_as_usual() {
    let (http, _script) = client([response(404, &[("x-rda-retried", "0")])]);
    let error = http
        .request(&messages(Method::Get), None, secs(1))
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(404));
}

#[tokio::test]
async fn tls_settings_need_an_https_proxy() {
    use rda_http::proxy::{Identity, ProxyTls, TrustRoots};

    let fixture = |name: &str| {
        std::fs::read(format!(
            "{}/../rda-rt/tests/fixtures/tls/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    };
    let tls = ProxyTls::new()
        .trust(TrustRoots::from_pem(&fixture("ca.pem")).unwrap())
        .identity(Identity::from_pem(&fixture("client.pem"), &fixture("client-key.pem")).unwrap());
    assert!(!format!("{tls:?}").contains("PRIVATE"));
    let build = |url: &str| {
        let runtime = TokioRuntime::new(TaskTracker::new());
        Http::builder(Token::new("abc.def").unwrap())
            .rest_proxy(RestProxy::new(url).tls(tls.clone()))
            .build(
                &runtime,
                Arc::new(TestClock::new(Wall::from_unix_millis(0))),
            )
            .map(|(http, _task)| http)
    };
    let error = build("http://10.0.0.5:8080/api/v10").unwrap_err();
    assert!(error.to_string().contains("https://"), "{error}");
    assert!(build("https://rest-proxy:8443/api/v10").is_ok());
}

#[tokio::test(start_paused = true)]
async fn the_proxy_is_told_how_long_a_request_may_wait_and_given_that_time() {
    use rda_http::request::Request;
    use rda_http::transport::RequestTimeout;

    let ok = || response(200, &[]);
    let (http, script) = client([ok(), ok(), ok()]);
    http.request(&messages(Method::Post), None, secs(90))
        .await
        .unwrap();
    Request::<()>::new(&http, messages(Method::Post))
        .reject_on_ratelimit()
        .await
        .unwrap();
    // More than a proxy ever waits.
    http.request(&messages(Method::Post), None, secs(3600))
        .await
        .unwrap();
    let seen = script.seen.lock().unwrap();
    let header: Vec<_> = seen.iter().map(|r| header(r, "x-rda-max-wait")).collect();
    assert_eq!(header, [Some("90000"), Some("0"), Some("900000")]);
    let time = |request: &http::Request<Bytes>| {
        let timeout = request.extensions().get::<RequestTimeout>().unwrap();
        timeout.over(secs(15))
    };
    // The wait, the usual time, and a little so the proxy answers first.
    let times: Vec<_> = seen.iter().map(time).collect();
    assert_eq!(times, [secs(110), secs(20), secs(920)]);
}

#[tokio::test(start_paused = true)]
async fn requests_straight_to_discord_carry_no_proxy_headers() {
    let (http, script) = client([response(200, &[])]);
    let webhook = Route::new(
        Method::Get,
        "/webhooks/{webhook_id}/{webhook_token}",
        Major::webhook(5, Some("webhook-token")),
        RouteKind::Webhook,
        "/webhooks/5/webhook-token".to_owned(),
    );
    http.request(&webhook, None, secs(90)).await.unwrap();
    let seen = script.seen.lock().unwrap();
    assert_eq!(header(&seen[0], "x-rda-max-wait"), None);
}
