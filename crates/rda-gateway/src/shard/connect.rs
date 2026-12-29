//! Opening the WebSocket of a shard: directly, or through a tunnel of the
//! machine's outbound proxy.

use std::net::SocketAddr;

use bytes::Bytes;
use rda_base::metrics::{DNS_FAILURES_TOTAL, MetricsSink, TLS_FAILURES_TOTAL};
use rda_rt::proxy::{NetworkProxy, ProxyKind, ProxyServer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_websockets::{ClientBuilder, Connector, Limits, MaybeTlsStream, WebSocketStream};

use super::governor::Failure;
use super::socks::{self, SocksError, Target};
use crate::persist::Origin;

/// The connection to Discord, or to the proxy (which may speak TLS itself).
type Stream = MaybeTlsStream<TcpStream>;

/// A shard's WebSocket: TLS to Discord over the [`Stream`].
pub(super) type Socket = WebSocketStream<MaybeTlsStream<Stream>>;

/// The longest answer to `CONNECT` that is read.
const MAX_ANSWER: usize = 8 * 1024;

/// Why no connection was made.
#[derive(Debug)]
pub(super) struct ConnectError {
    /// What to tell the governor.
    pub(super) failure: Failure,
    /// What is wrong with the network proxy, when that is the cause.
    pub(super) proxy: Option<String>,
}

impl From<Failure> for ConnectError {
    fn from(failure: Failure) -> Self {
        Self {
            failure,
            proxy: None,
        }
    }
}

impl ConnectError {
    /// The machine's network proxy `server` is in the way.
    fn proxy(server: &ProxyServer, problem: impl std::fmt::Display) -> Self {
        Self {
            failure: Failure::Connect,
            proxy: Some(format!("{server}: {problem}")),
        }
    }
}

/// The TLS connector for connections that are `secure`: RDA's own rustls
/// configuration (`rda_rt::tls`, never rustls's process-wide default), and
/// none for `ws://`.
fn tls_connector(secure: bool) -> Result<Connector, rda_rt::tls::TlsError> {
    if !secure {
        return Ok(Connector::Plain);
    }
    Ok(Connector::Rustls(rda_rt::tls::connector()?))
}

/// The network proxy that connections to `url` go through, for messages.
pub(super) fn proxy_of(url: &str, network_proxy: &NetworkProxy) -> Option<String> {
    let origin = Origin::parse(url).filter(Origin::is_secure)?;
    let server = network_proxy.server_for(&origin.host, origin.port).ok()??;
    Some(server.to_string())
}

/// Connects to `url`, classifying failures for the governor. `wss://`
/// addresses are reached through `network_proxy` where it applies; the
/// socket accepts messages of up to `max_payload` bytes. Failed DNS lookups
/// and TLS handshakes are counted in `metrics`.
pub(super) async fn connect(
    url: &str,
    max_payload: usize,
    network_proxy: &NetworkProxy,
    metrics: Option<&dyn MetricsSink>,
) -> Result<Socket, ConnectError> {
    let origin = Origin::parse(url).ok_or(Failure::Connect)?;
    let secure = origin.is_secure();
    // Without TLS the proxy could read the token.
    let proxy = if secure {
        network_proxy
            .server_for(&origin.host, origin.port)
            .map_err(|error| ConnectError {
                failure: Failure::Connect,
                proxy: Some(error.to_string()),
            })?
    } else {
        None
    };
    let connector = tls_connector(secure).map_err(|error| {
        tracing::warn!(%error, "cannot set up TLS for the gateway connection");
        if let Some(metrics) = metrics {
            metrics.increment(TLS_FAILURES_TOTAL, &["setup"]);
        }
        Failure::Tls
    })?;
    let stream = match proxy {
        Some(server) => tunnel(server, &connector, &origin.host, origin.port, metrics).await?,
        None => {
            let stream = open(&origin.host, origin.port, metrics).await;
            MaybeTlsStream::Plain(stream.map_err(|_| Failure::Connect)?)
        }
    };
    let connected = async {
        let stream = connector.wrap(&origin.host, stream).await?;
        ClientBuilder::new()
            .uri(url)
            .map_err(|_| tokio_websockets::Error::CannotResolveHost)?
            .limits(Limits::default().max_payload_len(Some(max_payload)))
            .connect_on(stream)
            .await
    };
    match connected.await {
        Ok((socket, _response)) => Ok(socket),
        Err(error) => {
            tls_failed(&error, metrics);
            Err(classify(&error).into())
        }
    }
}

/// Opens a TCP connection to `host:port`, to the first of its addresses
/// that answers.
async fn open(
    host: &str,
    port: u16,
    metrics: Option<&dyn MetricsSink>,
) -> std::io::Result<TcpStream> {
    let addresses = look_up(host, port, metrics).await?;
    TcpStream::connect(&addresses[..]).await
}

/// The addresses of `host`. A failed lookup is counted in `metrics`.
async fn look_up(
    host: &str,
    port: u16,
    metrics: Option<&dyn MetricsSink>,
) -> std::io::Result<Vec<SocketAddr>> {
    match tokio::net::lookup_host((host, port)).await {
        Ok(addresses) => Ok(addresses.collect()),
        Err(error) => {
            if let Some(metrics) = metrics {
                metrics.increment(DNS_FAILURES_TOTAL, &[]);
            }
            Err(error)
        }
    }
}

/// Counts `error` if it is a failed TLS handshake.
fn tls_failed(error: &tokio_websockets::Error, metrics: Option<&dyn MetricsSink>) {
    if let (Some(kind), Some(metrics)) = (rda_rt::tls::failure_kind(error), metrics) {
        metrics.increment(TLS_FAILURES_TOTAL, &[kind]);
    }
}

fn classify(error: &tokio_websockets::Error) -> Failure {
    use tokio_websockets::{Error, upgrade};
    match error {
        Error::Upgrade(upgrade::Error::DidNotSwitchProtocols(429)) => Failure::CloudflareBan,
        Error::Rustls(_) => Failure::Tls,
        // tokio-rustls reports handshake failures as InvalidData IO errors.
        Error::Io(error) if error.kind() == std::io::ErrorKind::InvalidData => Failure::Tls,
        _ => Failure::Connect,
    }
}

/// Asks the proxy `server` for a connection to `host:port`: with SOCKS5, or
/// with `CONNECT` (RFC 9110, section 9.3.6).
async fn tunnel(
    server: &ProxyServer,
    connector: &Connector,
    host: &str,
    port: u16,
    metrics: Option<&dyn MetricsSink>,
) -> Result<Stream, ConnectError> {
    let failed = |problem: &dyn std::fmt::Display| ConnectError::proxy(server, problem);
    let stream = open(server.host(), server.port(), metrics)
        .await
        .map_err(|error| failed(&format_args!("no connection to it could be made ({error})")))?;
    if server.kind().is_socks() {
        return socks_tunnel(server, stream, host, port, metrics).await;
    }
    let mut stream = if server.is_tls() {
        connector
            .wrap(server.host(), stream)
            .await
            .map_err(|error| {
                tls_failed(&error, metrics);
                failed(&format_args!("the TLS handshake with it failed ({error})"))
            })?
    } else {
        MaybeTlsStream::Plain(stream)
    };
    let request = connect_request(host, port, server.authorization());
    let answer = async {
        stream.write_all(&request).await?;
        stream.flush().await?;
        read_status(&mut stream).await
    };
    match answer.await {
        Ok(200..=299) => Ok(stream),
        Ok(407) => Err(failed(&if server.authorization().is_some() {
            "it refused the user name or password in its URL"
        } else {
            "it asks for a user name and password; put them in its URL \
             (http://user:password@host:port)"
        })),
        Ok(status) => Err(failed(&format_args!(
            "it refused the connection to {host}:{port} with HTTP status {status}; allow the \
             host in the proxy's rules"
        ))),
        Err(error) => Err(failed(&format_args!(
            "it did not answer as an HTTP proxy ({error})"
        ))),
    }
}

/// Asks the SOCKS5 proxy `server`, to which `stream` is connected, for a
/// connection to `host:port`.
async fn socks_tunnel(
    server: &ProxyServer,
    mut stream: TcpStream,
    host: &str,
    port: u16,
    metrics: Option<&dyn MetricsSink>,
) -> Result<Stream, ConnectError> {
    let target = match host.parse() {
        Ok(address) => Target::Address(address),
        Err(_) if server.kind() == ProxyKind::Socks5h => Target::Name(host),
        Err(_) => match look_up(host, port, metrics)
            .await
            .map_err(|_| Failure::Connect)?
            .first()
        {
            Some(address) => Target::Address(address.ip()),
            None => return Err(Failure::Connect.into()),
        },
    };
    match socks::connect(&mut stream, server.socks_login(), target, port).await {
        Ok(()) => Ok(MaybeTlsStream::Plain(stream)),
        Err(SocksError::Io(error)) => Err(ConnectError::proxy(
            server,
            format_args!("it did not answer as a SOCKS5 proxy ({error})"),
        )),
        Err(SocksError::LoginNeeded) => Err(ConnectError::proxy(
            server,
            "it asks for a user name and password; put them in its URL \
             (socks5h://user:password@host:port)",
        )),
        Err(SocksError::LoginRefused) => Err(ConnectError::proxy(
            server,
            "it refused the user name or password in its URL",
        )),
        Err(SocksError::Refused(reason)) => Err(ConnectError::proxy(
            server,
            format_args!("no connection to {host}:{port}: {reason}"),
        )),
    }
}

fn connect_request(host: &str, port: u16, authorization: Option<&str>) -> Bytes {
    let target = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if let Some(authorization) = authorization {
        request.push_str("Proxy-Authorization: ");
        request.push_str(authorization);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    Bytes::from(request)
}

/// Reads the head of the proxy's answer and returns its status. Nothing
/// follows it before the TLS handshake starts, so bytes after the head are
/// a proxy that does not do what it was asked.
async fn read_status(stream: &mut Stream) -> std::io::Result<u16> {
    let invalid = |problem| std::io::Error::new(std::io::ErrorKind::InvalidData, problem);
    let mut answer = Vec::with_capacity(512);
    let end = loop {
        if stream.read_buf(&mut answer).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        if let Some(end) = answer.windows(4).position(|four| four == b"\r\n\r\n") {
            break end + 4;
        }
        if answer.len() > MAX_ANSWER {
            return Err(invalid("its answer is too long"));
        }
    };
    let status = answer
        .strip_prefix(b"HTTP/1.")
        .and_then(|rest| rest.get(2..5))
        .and_then(|digits| std::str::from_utf8(digits).ok())
        .and_then(|digits| digits.parse().ok())
        .ok_or_else(|| invalid("not an HTTP status line"))?;
    if (200..300).contains(&status) && answer.len() > end {
        return Err(invalid("data came before the connection was used"));
    }
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// A fake proxy: answers one `CONNECT` with `answer`, and returns the
    /// request and the first byte sent after it.
    async fn proxy(
        answer: &'static str,
    ) -> (String, tokio::task::JoinHandle<(String, Option<u8>)>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let served = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            stream.write_all(answer.as_bytes()).await.unwrap();
            let next = stream.read_u8().await.ok();
            (String::from_utf8(head).unwrap(), next)
        });
        (address, served)
    }

    async fn fail(url: &str, network_proxy: &NetworkProxy) -> ConnectError {
        connect(url, 1024, network_proxy, None).await.unwrap_err()
    }

    #[tokio::test]
    async fn the_gateway_is_reached_through_a_tunnel_with_tls_inside() {
        let (address, served) = proxy("HTTP/1.1 200 Connection established\r\n\r\n").await;
        let network = NetworkProxy::new(&format!("http://bot:pass@{address}")).unwrap();
        // The tunnel leads nowhere, so the handshake with Discord fails;
        // that is no fault of the proxy.
        let error = fail("wss://gateway.example/?v=10", &network).await;
        assert_eq!(error.proxy, None);
        let (head, next) = served.await.unwrap();
        assert_eq!(
            head,
            "CONNECT gateway.example:443 HTTP/1.1\r\nHost: gateway.example:443\r\n\
             Proxy-Authorization: Basic Ym90OnBhc3M=\r\n\r\n"
        );
        assert_eq!(next, Some(0x16), "a TLS handshake follows");
    }

    #[tokio::test]
    async fn a_refusal_says_what_to_change_and_shows_no_password() {
        for (credentials, answer, expected) in [
            ("", "HTTP/1.1 407 Auth\r\n\r\n", "asks for a user name"),
            (
                "bot:hunter2@",
                "HTTP/1.0 407 Auth\r\n\r\n",
                "refused the user name",
            ),
            (
                "bot:hunter2@",
                "HTTP/1.1 403 Forbidden\r\n\r\n",
                "status 403",
            ),
            (
                "",
                "SSH-2.0-server\r\n\r\n",
                "did not answer as an HTTP proxy",
            ),
        ] {
            let (address, _served) = proxy(answer).await;
            let network = NetworkProxy::new(&format!("http://{credentials}{address}")).unwrap();
            let error = fail("wss://gateway.example", &network).await;
            assert_eq!(error.failure, Failure::Connect);
            let message = error.proxy.unwrap();
            assert!(
                message.contains(expected) && message.contains(&address),
                "{message}"
            );
            assert!(!message.contains("hunter2"), "{message}");
        }
    }

    #[tokio::test]
    async fn addresses_without_tls_never_go_through_the_proxy() {
        let (address, served) = proxy("HTTP/1.1 200 OK\r\n\r\n").await;
        let network = NetworkProxy::new(&format!("http://{address}")).unwrap();
        // Not a loopback address by name, so only the scheme decides.
        assert_eq!(proxy_of("ws://gateway.example", &network), None);
        assert_eq!(
            proxy_of("wss://gateway.example", &network),
            Some(format!("http://{address}"))
        );
        served.abort();
    }

    #[tokio::test]
    async fn a_socks5_proxy_carries_the_connection_too() {
        /// Answers the hello with `method`, then the request with `status`,
        /// and returns the request and the first byte after it.
        async fn socks(method: u8, status: u8) -> (String, tokio::task::JoinHandle<(Vec<u8>, u8)>) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap().to_string();
            let served = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut hello = [0; 3];
                stream.read_exact(&mut hello).await.unwrap();
                stream.write_all(&[5, method]).await.unwrap();
                let mut request = vec![0; 4 + 1 + "gateway.example".len() + 2];
                stream.read_exact(&mut request).await.unwrap_or_default();
                let answer = [5, status, 0, 1, 0, 0, 0, 0, 0, 0];
                stream.write_all(&answer).await.unwrap_or_default();
                (request, stream.read_u8().await.unwrap_or_default())
            });
            (address, served)
        }

        let (address, served) = socks(0, 0).await;
        let network = NetworkProxy::new(&format!("socks5h://{address}")).unwrap();
        let error = fail("wss://gateway.example/?v=10", &network).await;
        assert_eq!(error.proxy, None, "the proxy did its part");
        let (request, next) = served.await.unwrap();
        assert_eq!(request, b"\x05\x01\x00\x03\x0fgateway.example\x01\xbb");
        assert_eq!(next, 0x16, "a TLS handshake follows");

        for (method, status, expected) in [
            (0, 2, "rules do not allow"),
            (0xff, 0, "asks for a user name"),
            (b'H', 0, "asks for a user name"),
        ] {
            let (address, _served) = socks(method, status).await;
            let network = NetworkProxy::new(&format!("socks5h://{address}")).unwrap();
            let error = fail("wss://gateway.example", &network).await;
            assert_eq!(error.failure, Failure::Connect);
            let message = error.proxy.unwrap();
            assert!(
                message.contains(expected) && message.contains(&address),
                "{message}"
            );
        }
    }

    #[test]
    fn ipv6_targets_are_written_in_brackets() {
        let request = connect_request("2001:db8::1", 443, None);
        assert!(request.starts_with(b"CONNECT [2001:db8::1]:443 HTTP/1.1\r\n"));
    }
}
