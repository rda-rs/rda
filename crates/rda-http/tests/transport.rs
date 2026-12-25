//! ReqwestTransport against a minimal local HTTP/1.1 server.
#![cfg(not(target_arch = "wasm32"))]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread;

use bytes::Bytes;
use rda_http::transport::{ReqwestTransport, Transport, TransportConfig, TransportErrorKind};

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
