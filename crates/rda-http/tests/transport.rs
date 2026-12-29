//! ReqwestTransport against a minimal local HTTP/1.1 server.
#![cfg(not(target_arch = "wasm32"))]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use bytes::Bytes;
use rda_base::metrics::{self, Registry};
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::route::{Major, Method, Route, RouteKind};
use rda_http::transport::{
    ReqwestTransport, ResponseLimit, Transport, TransportConfig, TransportErrorKind,
};
use rda_model::secret::Token;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};

/// Serves one connection with `response` and returns the request head it read.
fn serve_once(response: &'static str) -> (String, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut head = String::new();
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            if line == "\r\n" {
                break;
            }
            head.push_str(&line);
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        (&stream).write_all(response.as_bytes()).unwrap();
        head
    });
    (address, handle)
}

fn request(url: &str) -> http::Request<Bytes> {
    http::Request::builder()
        .method("POST")
        .uri(url)
        .header("authorization", "Bot secret")
        .body(Bytes::from_static(b"{}"))
        .unwrap()
}

#[tokio::test]
async fn sends_the_request_and_reads_status_headers_and_body() {
    let (address, server) =
        serve_once("HTTP/1.1 200 OK\r\ncontent-length: 2\r\nx-ratelimit-bucket: abc\r\n\r\nok");
    let transport = ReqwestTransport::new(&TransportConfig::default()).unwrap();
    let response = transport
        .send(request(&format!("{address}/api/v10/channels/1/messages")))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-ratelimit-bucket"], "abc");
    assert_eq!(response.body().as_ref(), b"ok");
    let head = server.join().unwrap();
    assert!(
        head.starts_with("POST /api/v10/channels/1/messages HTTP/1.1"),
        "{head}"
    );
    assert!(head.contains("authorization: Bot secret"), "{head}");
}

#[tokio::test]
async fn redirects_are_returned_not_followed() {
    let (address, server) = serve_once(
        "HTTP/1.1 307 Temporary Redirect\r\nlocation: http://example.invalid/\r\ncontent-length: 0\r\n\r\n",
    );
    let transport = ReqwestTransport::new(&TransportConfig::default()).unwrap();
    let response = transport.send(request(&address)).await.unwrap();
    assert_eq!(response.status(), 307);
    server.join().unwrap();
}

#[tokio::test]
async fn bodies_over_the_limit_fail_without_the_url_in_the_error() {
    let (address, server) = serve_once("HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\n0123456789");
    let mut config = TransportConfig::default();
    config.body_limit = 4;
    let transport = ReqwestTransport::new(&config).unwrap();
    let error = transport
        .send(request(&format!("{address}/webhooks/1/token-secret")))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), TransportErrorKind::BodyTooLarge);
    assert!(!error.to_string().contains("token-secret"));
    server.join().unwrap();
}

#[tokio::test]
async fn a_connection_that_takes_too_long_was_never_made() {
    let mut config = TransportConfig::default();
    config.connect_timeout = Duration::from_millis(50);
    let transport = ReqwestTransport::new(&config).unwrap();
    // An address for documentation, where nobody answers.
    let error = transport
        .send(request("http://192.0.2.1:81/"))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), TransportErrorKind::Connect);
}

#[tokio::test]
async fn a_request_can_allow_a_larger_body_than_the_transport() {
    let (address, server) = serve_once("HTTP/1.1 200 OK\r\ncontent-length: 10\r\n\r\n0123456789");
    let mut config = TransportConfig::default();
    config.body_limit = 4;
    let transport = ReqwestTransport::new(&config).unwrap();
    let mut request = request(&address);
    request.extensions_mut().insert(ResponseLimit::new(10));
    let response = transport.send(request).await.unwrap();
    assert_eq!(response.body().len(), 10);
    server.join().unwrap();
}

/// Sends one `POST` to the API at `base_url`, which cannot be reached; the
/// metrics the client reported.
async fn metrics_of_a_failed_request(base_url: &str) -> Arc<Registry> {
    let registry = Arc::new(Registry::new());
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .base_url(base_url)
        .metrics(registry.clone())
        .build(&runtime, Arc::new(RealClock::new()))
        .unwrap();
    let route = Route::new(
        Method::Post,
        "/channels/{channel_id}/messages",
        Major::Channel(1),
        RouteKind::Standard,
        "/channels/1/messages".to_owned(),
    );
    let error = http
        .request(&route, None, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::Transport { .. }), "{error}");
    registry
}

#[tokio::test]
async fn a_failed_name_lookup_is_counted() {
    // A label of more than 63 characters cannot be looked up, whatever the
    // network of the machine answers.
    let host = format!("{}.invalid", "a".repeat(64));
    let registry = metrics_of_a_failed_request(&format!("http://{host}/api")).await;
    // Nothing was sent, so even a `POST` is tried three times.
    assert_eq!(registry.value(metrics::DNS_FAILURES_TOTAL, &[]), Some(3.0));
}

#[tokio::test]
async fn a_failed_tls_handshake_is_counted_by_kind() {
    // A server that answers in plain text, like some proxies do.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("https://{}/api", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        // The client's greeting is read, so closing does not reset the
        // connection before the answer arrived.
        let _ = stream.read(&mut [0; 4096]).unwrap();
        stream
            .write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n")
            .unwrap();
        stream
    });
    let registry = metrics_of_a_failed_request(&base_url).await;
    assert_eq!(
        registry.value(metrics::TLS_FAILURES_TOTAL, &["protocol"]),
        Some(1.0)
    );
    assert_eq!(registry.value(metrics::DNS_FAILURES_TOTAL, &[]), None);
    drop(server.join().unwrap());
}

#[tokio::test]
async fn connection_failures_drop_the_url() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!(
        "http://{}/webhooks/1/token-secret",
        listener.local_addr().unwrap()
    );
    drop(listener);
    let transport = ReqwestTransport::new(&TransportConfig::default()).unwrap();
    let error = transport.send(request(&address)).await.unwrap_err();
    assert_eq!(error.kind(), TransportErrorKind::Connect);
    assert!(!error.maybe_applied());
    let mut chain = format!("{error}");
    let mut source = std::error::Error::source(&error);
    while let Some(next) = source {
        chain.push_str(&next.to_string());
        source = next.source();
    }
    assert!(!chain.contains("token-secret"), "{chain}");
}

/// Accepts one connection, reads a request head and answers it with
/// `answer`, if any; then keeps the connection open and returns the head
/// and what came after the answer.
fn proxy_once(answer: &'static str) -> (String, thread::JoinHandle<(String, Vec<u8>)>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let handle = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut head = String::new();
        while !head.ends_with("\r\n\r\n") {
            assert_ne!(reader.read_line(&mut head).unwrap(), 0, "{head}");
        }
        (&stream).write_all(answer.as_bytes()).unwrap();
        let mut after = vec![0; 1];
        let read = reader.read(&mut after).unwrap_or(0);
        after.truncate(read);
        (head, after)
    });
    (address, handle)
}

fn through(proxy: &str) -> ReqwestTransport {
    let mut config = TransportConfig::default();
    config.network_proxy = rda_http::transport::NetworkProxy::new(proxy).unwrap();
    ReqwestTransport::new(&config).unwrap()
}

#[tokio::test]
async fn https_requests_are_tunnelled_and_the_proxy_never_reads_them() {
    let (address, proxy) = proxy_once("HTTP/1.1 200 Connection established\r\n\r\n");
    let transport = through(&format!("http://bot:pass@{address}"));
    // The fake proxy leads nowhere, so the request itself fails.
    transport
        .send(request(
            "https://discord.example/api/v10/webhooks/1/token-secret",
        ))
        .await
        .unwrap_err();
    let (head, after) = proxy.join().unwrap();
    assert!(
        head.starts_with("CONNECT discord.example:443 HTTP/1.1\r\n"),
        "{head}"
    );
    // "bot:pass"
    assert!(
        head.to_ascii_lowercase()
            .contains("proxy-authorization: basic ym90onbhc3m="),
        "{head}"
    );
    assert!(!head.contains("secret"), "{head}");
    assert_eq!(after, [0x16], "a TLS handshake follows");
}

#[tokio::test]
async fn https_requests_go_through_a_socks5_proxy_with_its_login() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let proxy = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut head = [0; 2];
        stream.read_exact(&mut head).unwrap();
        let mut methods = vec![0; usize::from(head[1])];
        stream.read_exact(&mut methods).unwrap();
        assert!(methods.contains(&2), "{methods:?}");
        stream.write_all(&[5, 2]).unwrap();
        let mut login = [0; "\x01\x03bot\x05p@%41".len()];
        stream.read_exact(&mut login).unwrap();
        stream.write_all(&[1, 0]).unwrap();
        let mut target = [0; 4 + 1 + "discord.example".len() + 2];
        stream.read_exact(&mut target).unwrap();
        stream.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).unwrap();
        let mut after = [0];
        stream.read_exact(&mut after).unwrap();
        (login, target, after)
    });
    let transport = through(&format!("socks5h://bot:p%40%2541@{address}"));
    assert!(!format!("{transport:?}").contains("p@"));
    // The fake proxy leads nowhere, so the request itself fails.
    let error = transport.send(request("https://discord.example/x")).await;
    assert!(!error.unwrap_err().to_string().contains("p@"));
    let (login, target, after) = proxy.join().unwrap();
    assert_eq!(&login, b"\x01\x03bot\x05p@%41");
    assert_eq!(&target, b"\x05\x01\x00\x03\x0fdiscord.example\x01\xbb");
    assert_eq!(after, [0x16], "a TLS handshake follows");
}

#[tokio::test]
async fn a_refusing_network_proxy_is_named_without_its_password() {
    let (address, proxy) =
        proxy_once("HTTP/1.1 407 Proxy Authentication Required\r\ncontent-length: 0\r\n\r\n");
    let transport = through(&format!("http://bot:pass@{address}"));
    let error = transport
        .send(request("https://discord.example/webhooks/1/token-secret"))
        .await
        .unwrap_err();
    proxy.join().unwrap();
    assert_eq!(error.kind(), TransportErrorKind::Connect);
    let message = error.to_string();
    assert!(message.contains(&address), "{message}");
    assert!(message.contains("password"), "{message}");
    for secret in ["bot:pass", "token-secret"] {
        assert!(!format!("{message} {transport:?}").contains(secret));
    }
}

#[tokio::test]
async fn plain_http_addresses_never_go_through_the_network_proxy() {
    let (address, server) = serve_once("HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok");
    // Nothing listens at the proxy's address.
    let transport = through("http://127.0.0.1:9");
    let response = transport.send(request(&address)).await.unwrap();
    assert_eq!(response.status(), 200);
    server.join().unwrap();
}

#[tokio::test]
async fn a_request_may_bring_its_own_timeout() {
    use std::time::Duration;

    use rda_http::transport::RequestTimeout;

    // Accepts, and never answers.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let transport = ReqwestTransport::new(&TransportConfig::default()).unwrap();
    let mut request = request(&address);
    request
        .extensions_mut()
        .insert(RequestTimeout::exactly(Duration::from_millis(50)));
    let sent = tokio::time::timeout(Duration::from_secs(10), transport.send(request));
    let error = sent.await.expect("its own timeout ends it").unwrap_err();
    assert_eq!(error.kind(), TransportErrorKind::Timeout);
    drop(listener);
}

#[test]
fn an_upload_gets_more_time_than_other_requests() {
    use std::time::Duration;

    use rda_http::transport::{DEFAULT_UPLOAD_TIMEOUT, RequestTimeout};

    let default = Duration::from_secs(1);
    let over = |kind: &str, length| RequestTimeout::for_body(kind, length).over(default);
    assert_eq!(over("application/json", 100), default);
    assert_eq!(over("application/json", 256 * 1024), DEFAULT_UPLOAD_TIMEOUT);
    assert_eq!(
        over("multipart/form-data; boundary=x", 1),
        DEFAULT_UPLOAD_TIMEOUT
    );

    // The time a server holds the request comes on top, each time.
    let wait = Duration::from_secs(5);
    let held = RequestTimeout::for_body("application/json", 1).plus_wait(wait);
    assert_eq!(held.over(default), default + wait);
    assert_eq!(held.plus_wait(wait).over(default), default + 2 * wait);
}
