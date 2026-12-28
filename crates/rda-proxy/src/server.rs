//! The HTTP/1.1 servers of the proxy: the data port, which forwards to
//! Discord, and the management port with `/healthz`, `/readyz` and
//! `/metrics`. Nothing management-related is served on the data port.
//!
//! The data port refuses a request without the secret or a known bot token
//! before it reads the body. Both read whole request bodies up to a limit
//! (`413` beyond it), give a client [`HEADER_TIMEOUT`] to send a request
//! head, close the connection of one that takes nothing of an answer for
//! [`WRITE_TIMEOUT`], and serve at most [`MAX_CONNECTIONS`] connections at once; further
//! ones are closed at once. On shutdown they stop accepting, let requests in flight finish
//! and close idle keep-alive connections. With [`ServerTls`] a connection
//! starts with a TLS handshake, which also has [`HEADER_TIMEOUT`]; a
//! request over a connection with a verified client certificate carries
//! [`ClientCertified`] in its extensions.

use std::convert::Infallible;
use std::io;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use std::time::Duration;

use bytes::Bytes;
use http::header::{CONNECTION, CONTENT_TYPE, HeaderValue};
use http::request::Parts;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Body as _, Incoming};
use hyper::rt::ReadBufCursor;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Sleep};
use rda_rt::tokio::{Cancellation, TaskTracker};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

use crate::forward::Proxy;
use crate::tls::{ClientCertified, ServerTls};

/// How long a client has to send a request head (also bounds idle
/// keep-alive connections).
pub(crate) const HEADER_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a client has to send a request body. Bodies are read before the
/// request waits for anything, so only a client that sends slower than it
/// must for the largest upload, or not at all, holds its connection this
/// long.
pub(crate) const BODY_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a write to a client may make no progress. A client that sends
/// requests and never reads the answers would otherwise keep its connection
/// for as long as it likes: the limits on reading do not run while an answer
/// waits to be written.
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// How many connections a server serves at once.
pub(crate) const MAX_CONNECTIONS: usize = 1024;

/// How long to wait after a failed accept (for example when the process
/// is out of file descriptors) before accepting again.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// Answers requests whose body has been read.
pub(crate) trait Handler: Send + Sync + 'static {
    /// The answer to a request that its head already rules out. It is sent
    /// before the body is read, so a client that may not send anything
    /// cannot make the server wait for a large body and keep it.
    fn refuse(&self, _head: &Parts) -> Option<Response<Bytes>> {
        None
    }

    /// Answers `request`.
    fn call(self: Arc<Self>, request: Request<Bytes>) -> BoxFuture<'static, Response<Bytes>>;
}

impl Handler for Proxy {
    fn refuse(&self, head: &Parts) -> Option<Response<Bytes>> {
        Self::refuse(self, head)
    }

    fn call(self: Arc<Self>, request: Request<Bytes>) -> BoxFuture<'static, Response<Bytes>> {
        Box::pin(async move { self.handle(request).await })
    }
}

/// The management endpoints of a proxy.
pub(crate) struct Management(pub(crate) Arc<Proxy>);

impl Handler for Management {
    fn call(self: Arc<Self>, request: Request<Bytes>) -> BoxFuture<'static, Response<Bytes>> {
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
                connection(TokioIo::new(stream), handler, max_body, stop, clock, false).await;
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
                    let io = TokioIo::new(stream);
                    connection(io, handler, max_body, stop, clock, certified).await;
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
    clock: Arc<dyn Clock>,
    certified: bool,
) where
    I: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static,
{
    let write_clock = Arc::clone(&clock);
    let service = service_fn(move |mut request: Request<Incoming>| {
        let handler = Arc::clone(&handler);
        if certified {
            request.extensions_mut().insert(ClientCertified);
        }
        let clock = Arc::clone(&clock);
        async move { Ok::<_, Infallible>(respond(handler, request, max_body, &*clock).await) }
    });
    let mut builder = http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT);
    let connection = builder.serve_connection(WriteLimit::new(io, write_clock), service);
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

/// A connection whose writes fail once they made no progress for
/// [`WRITE_TIMEOUT`].
struct WriteLimit<I> {
    io: I,
    clock: Arc<dyn Clock>,
    /// Runs while a write waits for the client.
    stalled: Option<Sleep>,
}

impl<I> WriteLimit<I> {
    fn new(io: I, clock: Arc<dyn Clock>) -> Self {
        Self {
            io,
            clock,
            stalled: None,
        }
    }

    /// Passes on `written`, or an error if the client took nothing for too
    /// long.
    fn limit<T>(
        &mut self,
        cx: &mut Context<'_>,
        written: Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if written.is_ready() {
            self.stalled = None;
            return written;
        }
        let clock = &self.clock;
        let stalled = self
            .stalled
            .get_or_insert_with(|| clock.sleep(WRITE_TIMEOUT));
        ready!(Pin::new(stalled).poll(cx));
        Poll::Ready(Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the client does not read its answer",
        )))
    }
}

impl<I: hyper::rt::Read + Unpin> hyper::rt::Read for WriteLimit<I> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl<I: hyper::rt::Write + Unpin> hyper::rt::Write for WriteLimit<I> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.io).poll_write(cx, buf);
        self.limit(cx, written)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let flushed = Pin::new(&mut self.io).poll_flush(cx);
        self.limit(cx, flushed)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let closed = Pin::new(&mut self.io).poll_shutdown(cx);
        self.limit(cx, closed)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.io).poll_write_vectored(cx, bufs);
        self.limit(cx, written)
    }
}

/// Reads the body of `request` up to `max_body` bytes and lets `handler`
/// answer it, unless `handler` refuses it by its head.
async fn respond(
    handler: Arc<dyn Handler>,
    request: Request<Incoming>,
    max_body: usize,
    clock: &dyn Clock,
) -> Response<Full<Bytes>> {
    let (parts, body) = request.into_parts();
    if let Some(mut refusal) = handler.refuse(&parts) {
        if !body.is_end_stream() {
            // The body is not waited for.
            let close = HeaderValue::from_static("close");
            refusal.headers_mut().insert(CONNECTION, close);
        }
        return refusal.map(Full::new);
    }
    let read = tokio::select! {
        read = Limited::new(body, max_body).collect() => read,
        () = clock.sleep(BODY_TIMEOUT) => {
            tracing::debug!("a client did not send its request body in time");
            // The rest of the body is not waited for either.
            let timeout = Response::builder()
                .status(StatusCode::REQUEST_TIMEOUT)
                .header(CONNECTION, "close")
                .body(Full::new(Bytes::from_static(
                    b"the request body did not arrive in time\n",
                )));
            return timeout.unwrap_or_else(|_| Response::new(Full::new(Bytes::new())));
        }
    };
    let response = match read {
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

#[cfg(test)]
mod tests {
    use rda_base::time::Wall;
    use rda_rt::test::TestClock;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    /// Answers with more than the connection of the test holds.
    struct Large;

    impl Handler for Large {
        fn call(self: Arc<Self>, _: Request<Bytes>) -> BoxFuture<'static, Response<Bytes>> {
            Box::pin(async { Response::new(Bytes::from(vec![b'x'; 4096])) })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_never_reads_loses_its_connection() {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let serve = |io| {
            let clock: Arc<dyn Clock> = Arc::new(clock.clone());
            let stop = Cancellation::new();
            tokio::spawn(connection(
                TokioIo::new(io),
                Arc::new(Large),
                1024,
                stop,
                clock,
                false,
            ))
        };
        let request = b"GET / HTTP/1.1\r\nhost: proxy\r\n\r\n";

        let (mut client, server) = tokio::io::duplex(256);
        let served = serve(server);
        client.write_all(request).await.unwrap();
        for _ in 0..WRITE_TIMEOUT.as_secs() - 1 {
            clock.advance(Duration::from_secs(1)).await;
        }
        assert!(!served.is_finished(), "it still has time");
        for _ in 0..2 {
            clock.advance(Duration::from_secs(1)).await;
        }
        served.await.unwrap();

        // One that reads slowly keeps it.
        let (mut client, server) = tokio::io::duplex(256);
        let served = serve(server);
        client.write_all(request).await.unwrap();
        let mut read = 0;
        while read < 4096 {
            clock.advance(WRITE_TIMEOUT / 2).await;
            let mut part = [0; 256];
            read += client.read(&mut part).await.unwrap();
        }
        assert!(!served.is_finished());
    }
}
