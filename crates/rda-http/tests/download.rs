//! `Http::download` against a fake CDN: only Discord CDN links, no bot
//! token, statuses and size caps reported as errors.
#![cfg(not(target_arch = "wasm32"))]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_http::circuit::{CircuitClass, CircuitState};
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::route::{Major, Method, Route, RouteKind};
use rda_http::transport::{
    RequestTimeout, ResponseLimit, Transport, TransportError, TransportErrorKind,
};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};

const URL: &str =
    "https://cdn.discordapp.com/attachments/1/2/notes.txt?ex=65d903de&is=65c68ede&hm=24&";

/// Answers every request with one status and body, and keeps the
/// requests.
struct Cdn {
    status: u16,
    requests: Mutex<Vec<http::Request<Bytes>>>,
}

impl Transport for Cdn {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        self.requests.lock().unwrap().push(request);
        let response = http::Response::builder()
            .status(self.status)
            .body(Bytes::from_static(b"hello"))
            .unwrap();
        Box::pin(async move { Ok(response) })
    }
}

fn client(status: u16) -> (Http, Arc<Cdn>) {
    let cdn = Arc::new(Cdn {
        status,
        requests: Mutex::new(Vec::new()),
    });
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(cdn.clone())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    (http, cdn)
}

#[tokio::test(start_paused = true)]
async fn a_download_carries_no_token() {
    let (http, cdn) = client(200);
    assert_eq!(http.download(URL, 5).await.unwrap(), "hello");
    let media = "https://media.discordapp.net/attachments/1/2/a.png";
    assert_eq!(http.download(media, 5).await.unwrap(), "hello");

    let requests = cdn.requests.lock().unwrap();
    assert_eq!(requests[0].uri().to_string(), URL);
    assert_eq!(requests[0].method(), http::Method::GET);
    assert!(requests[0].headers().get("authorization").is_none());
    assert!(requests[0].headers().get("user-agent").is_some());
    assert_eq!(requests[1].uri().host(), Some("media.discordapp.net"));
}

#[tokio::test(start_paused = true)]
async fn a_download_brings_its_own_size_and_time() {
    let (http, cdn) = client(200);
    let limits = |index: usize| {
        let requests = cdn.requests.lock().unwrap();
        let time = requests[index].extensions().get::<RequestTimeout>();
        let time = time.map(|time| time.over(Duration::from_secs(15)));
        (ResponseLimit::of(&requests[index], 1), time)
    };
    http.download(URL, 100).await.unwrap();
    assert_eq!(limits(0), (100, None));
    let size = 50 * 1024 * 1024;
    http.download(URL, size).await.unwrap();
    let large = usize::try_from(size).unwrap();
    assert_eq!(limits(1), (large, Some(Duration::from_secs(120))));
}

#[tokio::test(start_paused = true)]
async fn other_links_are_refused_before_sending() {
    let (http, cdn) = client(200);
    for url in [
        "https://example.com/attachments/1/2/notes.txt",
        "http://cdn.discordapp.com/attachments/1/2/notes.txt",
        "https://cdn.discordapp.com:8443/attachments/1/2/notes.txt",
        "https://discord.com/api/v10/users/@me",
        "not a link",
    ] {
        let error = http.download(url, 5).await.unwrap_err();
        assert!(matches!(error, HttpError::InvalidRequest { .. }), "{url}");
    }
    assert!(cdn.requests.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn statuses_and_sizes_are_errors() {
    let (http, _) = client(404);
    let error = http.download(URL, 5).await.unwrap_err();
    assert_eq!(error.status(), Some(404));

    let (http, _) = client(200);
    let error = http.download(URL, 4).await.unwrap_err();
    assert!(matches!(
        error,
        HttpError::Transport { ref source, .. } if source.kind() == TransportErrorKind::BodyTooLarge
    ));
}

/// Answers API requests with `api` and CDN requests with `cdn`.
struct Split {
    api: u16,
    cdn: u16,
}

impl Transport for Split {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        let cdn = request.uri().host().is_some_and(|host| {
            host.ends_with("discordapp.com") || host.ends_with("discordapp.net")
        });
        let response = http::Response::builder()
            .status(if cdn { self.cdn } else { self.api })
            .header("content-type", "application/json")
            .body(Bytes::from_static(b"{}"))
            .unwrap();
        Box::pin(async move { Ok(response) })
    }
}

fn split(api: u16, cdn: u16) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(Arc::new(Split { api, cdn }))
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    http
}

fn me() -> Route {
    Route::new(
        Method::Get,
        "/users/@me",
        Major::None,
        RouteKind::Standard,
        "/users/@me".to_owned(),
    )
}

#[tokio::test(start_paused = true)]
async fn a_cdn_outage_opens_only_the_cdn_breaker() {
    let http = split(200, 503);
    let mut refused = None;
    for _ in 0..30 {
        match http.download(URL, 1024).await {
            Err(error @ HttpError::CircuitOpen { .. }) => {
                refused = Some(error);
                break;
            }
            Err(error) => assert_eq!(error.status(), Some(503), "{error}"),
            Ok(_) => panic!("the CDN answers 503"),
        }
    }
    let refused = refused.expect("the CDN breaker opens");
    assert!(
        matches!(
            refused,
            HttpError::CircuitOpen {
                class: CircuitClass::CdnHost,
                ..
            }
        ),
        "{refused:?}"
    );
    assert_eq!(
        http.circuit_state(CircuitClass::CdnHost),
        CircuitState::Open
    );
    assert_eq!(
        http.circuit_state(CircuitClass::DiscordHost),
        CircuitState::Closed
    );
    assert!(!http.rest_unavailable(), "the API is still available");
    http.request(&me(), None, Duration::from_secs(5))
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn an_api_outage_does_not_stop_downloads() {
    let http = split(500, 200);
    for _ in 0..30 {
        if let Err(HttpError::CircuitOpen { .. }) =
            http.request(&me(), None, Duration::from_secs(5)).await
        {
            break;
        }
    }
    assert_eq!(
        http.circuit_state(CircuitClass::DiscordHost),
        CircuitState::Open
    );
    assert!(http.rest_unavailable());
    assert_eq!(http.download(URL, 1024).await.unwrap(), "{}");
    assert_eq!(
        http.circuit_state(CircuitClass::CdnHost),
        CircuitState::Closed
    );
}

#[tokio::test(start_paused = true)]
async fn client_errors_and_large_files_keep_the_cdn_breaker_closed() {
    let (http, _) = client(404);
    for _ in 0..25 {
        assert_eq!(http.download(URL, 5).await.unwrap_err().status(), Some(404));
    }
    let (large, _) = client(200);
    for _ in 0..25 {
        large.download(URL, 1).await.unwrap_err();
    }
    for http in [http, large] {
        assert_eq!(
            http.circuit_state(CircuitClass::CdnHost),
            CircuitState::Closed
        );
    }
}
