//! A minimal HTTP client that signs requests the way Discord does, for the
//! tests of the HTTP endpoints.

#![allow(dead_code)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use rda_base::time::Clock;
use rda_rt::crypto::{PublicKey, RequestSigner};
use rda_rt::tokio::RealClock;

/// Signs request bodies with the fixed test key.
pub(crate) struct Signer(RequestSigner);

impl Signer {
    pub(crate) fn new() -> Self {
        Self(RequestSigner::new())
    }

    /// The public key requests are checked against.
    pub(crate) fn public_key(&self) -> PublicKey {
        self.0.public_key()
    }

    /// The hex signature of `body` signed at `timestamp` (Unix seconds).
    pub(crate) fn sign(&self, timestamp: &str, body: &str) -> String {
        self.0.sign(timestamp, body.as_bytes())
    }

    /// The signature and timestamp headers for `body`, signed now.
    pub(crate) fn headers(&self, body: &str) -> String {
        let headers = self.0.headers(RealClock::new().wall(), body.as_bytes());
        headers
            .map(|(name, value)| format!("{name}: {value}\r\n"))
            .concat()
    }
}

/// A response: status code, head and body.
#[derive(Debug)]
pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) head: String,
    pub(crate) body: String,
}

/// A `POST` of `body` to `path`, with `headers` (each ending in CRLF).
pub(crate) fn post_request(path: &str, headers: &str, body: &str) -> String {
    format!(
        "POST {path} HTTP/1.1\r\nHost: test\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
        body.len()
    )
}

/// Sends `request` on a new connection and reads the response until the
/// server closes it. Blocking: call it from `spawn_blocking`.
pub(crate) fn exchange(address: SocketAddr, request: &str) -> Reply {
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    let text = String::from_utf8_lossy(&response).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    Reply {
        status,
        head: head.to_owned(),
        body: body.to_owned(),
    }
}

/// [`exchange`] off the async runtime's thread.
pub(crate) async fn send(address: SocketAddr, request: String) -> Reply {
    tokio::task::spawn_blocking(move || exchange(address, &request))
        .await
        .unwrap()
}

/// A listener on a free loopback port.
pub(crate) fn listener() -> (std::net::TcpListener, SocketAddr) {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    (listener, address)
}
