//! `Http::download` against a fake CDN: only Discord CDN links, no bot
//! token, statuses and size caps reported as errors.
#![cfg(not(target_arch = "wasm32"))]

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::transport::{Transport, TransportError, TransportErrorKind};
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
