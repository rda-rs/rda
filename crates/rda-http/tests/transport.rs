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
