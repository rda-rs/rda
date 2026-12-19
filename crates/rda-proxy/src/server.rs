//! The HTTP/1.1 servers of the proxy: the data port, which forwards to
//! Discord, and the management port with `/healthz`, `/readyz` and
//! `/metrics`. Nothing management-related is served on the data port.
//!
//! Both read whole request bodies up to a limit (`413` beyond it), give a
//! client [`HEADER_TIMEOUT`] to send a request head, and serve at most
//! [`MAX_CONNECTIONS`] connections at once; further ones are closed at
//! once. On shutdown they stop accepting, let requests in flight finish
//! and close idle keep-alive connections. With [`ServerTls`] a connection
//! starts with a TLS handshake, which also has [`HEADER_TIMEOUT`]; a
//! request over a connection with a verified client certificate carries
//! [`ClientCertified`] in its extensions.

use std::convert::Infallible;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_rt::tokio::{Cancellation, TaskTracker};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::forward::Proxy;
use crate::tls::{ClientCertified, ServerTls};

/// How long a client has to send a request head (also bounds idle
/// keep-alive connections).
pub(crate) const HEADER_TIMEOUT: Duration = Duration::from_secs(10);

/// How many connections a server serves at once.
pub(crate) const MAX_CONNECTIONS: usize = 1024;

/// How long to wait after a failed accept (for example when the process
/// is out of file descriptors) before accepting again.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// Answers requests whose body has been read.
pub(crate) trait Handler: Send + Sync + 'static {
    /// Answers `request`.
    fn call(&self, request: Request<Bytes>) -> BoxFuture<'_, Response<Bytes>>;
}

impl Handler for Proxy {
    fn call(&self, request: Request<Bytes>) -> BoxFuture<'_, Response<Bytes>> {
        Box::pin(self.handle(request))
    }
}

/// The management endpoints of a proxy.
pub(crate) struct Management(pub(crate) Arc<Proxy>);

impl Handler for Management {
    fn call(&self, request: Request<Bytes>) -> BoxFuture<'_, Response<Bytes>> {
        let (status, content_type, body) = match request.uri().path() {
            // Alive as long as this answers; a Discord outage is not a reason
            // to restart the proxy.
            "/healthz" => (StatusCode::OK, "text/plain", "ok\n".to_owned()),
            "/readyz" if self.0.is_accepting() => {
                (StatusCode::OK, "text/plain", "ready\n".to_owned())
            }
            "/readyz" => (
                StatusCode::SERVICE_UNAVAILABLE,
                "text/plain",
                "shutting down\n".to_owned(),
            ),
            "/metrics" => (
                StatusCode::OK,
                rda_base::metrics::text::CONTENT_TYPE,
                self.0.metrics.render(),
            ),
            _ => (
                StatusCode::NOT_FOUND,
                "text/plain",
                "not found\n".to_owned(),
            ),
        };
        let response = Response::builder()
            .status(status)
            .header(CONTENT_TYPE, content_type)
            .body(Bytes::from(body))
            .unwrap_or_else(|_| Response::new(Bytes::new()));
        Box::pin(async move { response })
    }
}

/// Serves `handler` on `listener` until `stop` is cancelled, over TLS when
/// `tls` is set. Connection tasks go into `tracker`, so the caller can
/// wait for them to finish.
pub(crate) async fn serve(
    listener: TcpListener,
    handler: Arc<dyn Handler>,
    max_body: usize,
    tracker: TaskTracker,
    stop: Cancellation,
    clock: Arc<dyn Clock>,
    tls: Option<ServerTls>,
) {
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let accepted = tokio::select! {
            () = stop.cancelled() => return,
            accepted = listener.accept() => accepted,
        };
        let stream = match accepted {
            Ok((stream, _)) => stream,
            Err(error) => {
                tracing::warn!(%error, "accepting a connection failed");
                clock.sleep(ACCEPT_BACKOFF).await;
                continue;
            }
        };
        let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else {
            tracing::warn!("too many connections; closing a new one");
            continue;
        };
        let handler = Arc::clone(&handler);
        let stop = stop.clone();
        let tls = tls.clone();
        let clock = Arc::clone(&clock);
        let _task = tracker.spawn(async move {
            let _slot = slot;
            let Some(tls) = tls else {
                connection(TokioIo::new(stream), handler, max_body, stop, false).await;
                return;
            };
            let handshake = tokio::select! {
                handshake = tls.acceptor.accept(stream) => handshake,
                () = clock.sleep(HEADER_TIMEOUT) => {
                    tracing::debug!("a client did not finish the TLS handshake in time");
                    return;
                }
                () = stop.cancelled() => return,
            };
            match handshake {
                Ok(stream) => {
                    // Set only for a certificate the client CA issued:
                    // the verifier fails the handshake for any other.
                    let certified =
                        tls.client_ca && stream.get_ref().1.peer_certificates().is_some();
                    connection(TokioIo::new(stream), handler, max_body, stop, certified).await;
                }
                // Debug only: port scans and clients without a certificate
                // would otherwise fill the log.
                Err(error) => tracing::debug!(%error, "a TLS handshake failed"),
            }
        });
    }
}

/// Serves the HTTP/1.1 requests of one connection until it ends or `stop`
/// is cancelled; `certified` marks its requests with [`ClientCertified`].
async fn connection<I>(
    io: I,
    handler: Arc<dyn Handler>,
    max_body: usize,
    stop: Cancellation,
    certified: bool,
) where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let service = service_fn(move |mut request: Request<Incoming>| {
        let handler = Arc::clone(&handler);
        if certified {
            request.extensions_mut().insert(ClientCertified);
        }
        async move { Ok::<_, Infallible>(respond(&*handler, request, max_body).await) }
    });
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT);
    let connection = builder.serve_connection(io, service);
    let mut connection = pin!(connection);
    let finished = tokio::select! {
        result = connection.as_mut() => Some(result),
        () = stop.cancelled() => None,
    };
    let result = match finished {
        Some(result) => result,
        None => {
            // Finishes the request in flight, then closes.
            connection.as_mut().graceful_shutdown();
            connection.await
        }
    };
    if let Err(error) = result {
        tracing::debug!(%error, "a connection ended with an error");
    }
}

/// Reads the body of `request` up to `max_body` bytes and lets `handler`
/// answer it.
async fn respond(
    handler: &dyn Handler,
    request: Request<Incoming>,
    max_body: usize,
) -> Response<Full<Bytes>> {
    let (parts, body) = request.into_parts();
    let response = match Limited::new(body, max_body).collect().await {
        Ok(collected) => {
            handler
                .call(Request::from_parts(parts, collected.to_bytes()))
                .await
        }
        Err(error) if error.is::<http_body_util::LengthLimitError>() => Response::builder()
            .status(StatusCode::PAYLOAD_TOO_LARGE)
            .body(Bytes::from_static(b"request body too large\n"))
            .unwrap_or_else(|_| Response::new(Bytes::new())),
        Err(_) => Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(Bytes::from_static(b"the request body could not be read\n"))
            .unwrap_or_else(|_| Response::new(Bytes::new())),
    };
    response.map(Full::new)
}

/// Resolves on ctrl-c, or on SIGTERM on Unix.
pub(crate) async fn shutdown_signal() {
    {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            match signal(SignalKind::terminate()) {
                Ok(mut terminate) => {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {}
                        _ = terminate.recv() => {}
                    }
                    return;
                }
                Err(error) => tracing::warn!(%error, "cannot listen for SIGTERM"),
            }
        }
        if let Err(error) = tokio::signal::ctrl_c().await {
            tracing::warn!(%error, "cannot listen for ctrl-c; stop the process another way");
            std::future::pending::<()>().await;
        }
    }
}
