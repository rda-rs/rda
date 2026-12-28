//! The minimal HTTP/1.1 server behind
//! [`ClientBuilder::health_server`](crate::client::ClientBuilder::health_server).
//!
//! It answers `GET` and `HEAD` for `/healthz` (liveness), `/readyz`
//! (readiness) and, when allowed, `/metrics` (the client's metrics in the
//! Prometheus text format), one request per connection, and closes the connection after
//! each response. Requests are read up to [`MAX_REQUEST`] bytes and must
//! arrive within [`REQUEST_TIMEOUT`]; at most [`MAX_CONNECTIONS`] are served
//! at once, and further connections are closed at once. Nothing a client
//! sends is echoed back.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rda_base::metrics::text::CONTENT_TYPE as METRICS_CONTENT_TYPE;
use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_rt::tokio::{Cancellation, TaskTracker};
use tokio::net::{TcpListener, TcpStream};

use super::{Health, HealthMonitor};
use crate::unwind::CatchUnwind;

/// The largest request head read; longer requests get `400 Bad Request`.
const MAX_REQUEST: usize = 8 * 1024;

/// How long a client has to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// How many connections are served at once.
const MAX_CONNECTIONS: usize = 64;

/// How long to wait after a failed accept (for example when the process
/// ran out of file descriptors) before accepting again.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// Renders the metrics for `/metrics`.
pub(crate) type MetricsSource = Arc<dyn Fn() -> BoxFuture<'static, String> + Send + Sync>;

/// Binds the server's socket.
pub(crate) async fn bind(address: SocketAddr) -> io::Result<TcpListener> {
    TcpListener::bind(address).await
}

/// Serves health requests on `listener` until `cancel` fires.
///
/// The detailed body (state and shards) is sent only when the listener is
/// bound to a loopback address; on any other address the body is the
/// status word alone. `/metrics` is served from `metrics` when given, and
/// answered `404` otherwise.
pub(crate) async fn run(
    listener: TcpListener,
    monitor: Arc<HealthMonitor>,
    metrics: Option<MetricsSource>,
    clock: Arc<dyn Clock>,
    tracker: TaskTracker,
    cancel: Cancellation,
) {
    let local = listener.local_addr().ok();
    monitor.set_address(local);
    let detailed = local.is_some_and(|address| address.ip().is_loopback());
    let open = Arc::new(AtomicUsize::new(0));
    loop {
        let accepted = tokio::select! {
            () = cancel.cancelled() => break,
            accepted = listener.accept() => accepted,
        };
        let Ok((stream, _)) = accepted else {
            tokio::select! {
                () = cancel.cancelled() => break,
                () = clock.sleep(ACCEPT_BACKOFF) => continue,
            }
        };
        let Some(slot) = Slot::take(&open) else {
            continue;
        };
        let (monitor, metrics, clock, cancel) = (
            Arc::clone(&monitor),
            metrics.clone(),
            Arc::clone(&clock),
            cancel.clone(),
        );
        // Tracked: shutdown waits for it, and it ends with `cancel`.
        let _ = tracker.spawn(async move {
            // Given back however the task ends.
            let _slot = slot;
            let timeout = clock.sleep(REQUEST_TIMEOUT);
            tokio::select! {
                () = cancel.cancelled() => {}
                () = timeout => {}
                _ = serve(stream, &monitor, metrics.as_ref(), detailed) => {}
            }
        });
    }
    monitor.set_address(None);
}

/// One of the [`MAX_CONNECTIONS`] connection slots, given back when
/// dropped: also when the connection's task panics or is aborted.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    /// A free slot of `open`, the count of slots taken; `None` when all
    /// are taken.
    fn take(open: &Arc<AtomicUsize>) -> Option<Self> {
        let slot = Self(Arc::clone(open));
        // Dropping the slot gives the count back when it was too high.
        (open.fetch_add(1, Ordering::AcqRel) < MAX_CONNECTIONS).then_some(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Reads one request from `stream` and writes the response.
async fn serve(
    stream: TcpStream,
    monitor: &HealthMonitor,
    metrics: Option<&MetricsSource>,
    detailed: bool,
) -> io::Result<()> {
    let mut request = vec![0; MAX_REQUEST];
    let mut length = 0;
    while !head_complete(&request[..length]) && length < request.len() {
        stream.readable().await?;
        match stream.try_read(&mut request[length..]) {
            Ok(0) => return Ok(()),
            Ok(read) => length += read,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
    let request = &request[..length];
    // Rendered only when asked for: it reads the client's state, and the
    // bot's store, whose code may be the user's own and panic.
    let rendered = match metrics {
        Some(render) if path(request) == Some("/metrics") => Some(CatchUnwind(render()).await),
        _ => None,
    };
    let response = match rendered {
        Some(Err(())) => {
            tracing::error!("reading the metrics for `/metrics` panicked");
            response(
                "500 Internal Server Error",
                "",
                b"the metrics cannot be read\n",
                true,
            )
        }
        Some(Ok(text)) => respond(request, &monitor.snapshot(), Some(&text), detailed),
        None => respond(request, &monitor.snapshot(), None, detailed),
    };
    let mut written = 0;
    while written < response.len() {
        stream.writable().await?;
        match stream.try_write(&response[written..]) {
            Ok(count) => written += count,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Whether `request` holds a whole request head (ends with an empty line).
fn head_complete(request: &[u8]) -> bool {
    request.windows(4).any(|window| window == b"\r\n\r\n")
        || request.windows(2).any(|window| window == b"\n\n")
}

/// The path of a complete request head, without its query.
fn path(request: &[u8]) -> Option<&str> {
    if !head_complete(request) {
        return None;
    }
    let line_end = request.iter().position(|&byte| byte == b'\n')?;
    let line = std::str::from_utf8(&request[..line_end]).ok()?;
    let target = line.split(' ').nth(1)?;
    target.split('?').next()
}

/// The whole HTTP response to `request`; `metrics` is the rendered body
/// of `/metrics`, `None` when it is not served.
fn respond(request: &[u8], health: &Health, metrics: Option<&str>, detailed: bool) -> Vec<u8> {
    if !head_complete(request) {
        return response("400 Bad Request", "", b"bad request\n", true);
    }
    let line_end = request
        .iter()
        .position(|&byte| byte == b'\n')
        .unwrap_or(request.len());
    let line = String::from_utf8_lossy(&request[..line_end]);
    let mut parts = line.trim_end_matches('\r').split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return response("400 Bad Request", "", b"bad request\n", true);
    };
    if !version.starts_with("HTTP/1.") {
        return response("400 Bad Request", "", b"bad request\n", true);
    }
    let with_body = match method {
        "GET" => true,
        "HEAD" => false,
        _ => {
            return response(
                "405 Method Not Allowed",
                "Allow: GET, HEAD\r\n",
                b"method not allowed\n",
                true,
            );
        }
    };
    let path = target.split('?').next().unwrap_or(target);
    if path == "/metrics"
        && let Some(metrics) = metrics
    {
        return response_with_type(
            "200 OK",
            METRICS_CONTENT_TYPE,
            metrics.as_bytes(),
            with_body,
        );
    }
    let status = match path {
        "/healthz" => health.liveness(),
        "/readyz" => health.readiness(),
        _ => return response("404 Not Found", "", b"not found\n", with_body),
    };
    let mut body = format!("{status}\n");
    if detailed {
        body.push_str(&format!("state: {}\n", health.state()));
        for (number, shard) in (health.first_shard()..).zip(health.shards()) {
            body.push_str(&format!("shard {number}: {shard}\n"));
        }
    }
    let code = if status.passes() {
        "200 OK"
    } else {
        "503 Service Unavailable"
    };
    response(code, "", body.as_bytes(), with_body)
}

/// A response with `status`, extra `headers` (each ending in CRLF) and
/// `body`, which is left out (but still counted) for `HEAD`.
fn response(status: &str, headers: &str, body: &[u8], with_body: bool) -> Vec<u8> {
    head(
        status,
        "text/plain; charset=utf-8",
        headers,
        body,
        with_body,
    )
}

/// A `200`-style response with its own `Content-Type`.
fn response_with_type(status: &str, content_type: &str, body: &[u8], with_body: bool) -> Vec<u8> {
    head(status, content_type, "", body, with_body)
}

fn head(status: &str, content_type: &str, headers: &str, body: &[u8], with_body: bool) -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n{headers}\r\n",
        body.len()
    )
    .into_bytes();
    if with_body {
        response.extend_from_slice(body);
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::{DegradedReasons, HealthState, ShardReadiness};

    fn health(state: HealthState, ready: bool) -> Health {
        Health {
            live: !matches!(state, HealthState::Fatal(_) | HealthState::Stopped),
            state,
            first_shard: 0,
            shards: vec![ShardReadiness::Ready, ShardReadiness::Resuming],
            ready,
        }
    }

    fn text(response: Vec<u8>) -> String {
        String::from_utf8(response).unwrap()
    }

    /// Sends `GET path` and returns the whole answer.
    async fn get(address: SocketAddr, path: &str) -> String {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n");
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).await.unwrap();
        text(answer)
    }

    async fn broken_metrics() -> String {
        panic!("a broken store")
    }

    #[tokio::test]
    async fn metrics_that_panic_answer_500_and_do_not_use_up_the_connections() {
        let listener = bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.unwrap();
        let address = listener.local_addr().unwrap();
        let clock: Arc<dyn Clock> = Arc::new(rda_rt::tokio::RealClock::new());
        let monitor = Arc::new(HealthMonitor::new(Arc::clone(&clock)));
        let metrics: MetricsSource = Arc::new(|| Box::pin(broken_metrics()));
        let tracker = TaskTracker::new();
        let cancel = tracker.cancellation().child();
        let server = tokio::spawn(run(
            listener,
            monitor,
            Some(metrics),
            clock,
            tracker,
            cancel.clone(),
        ));
        for round in 0..=MAX_CONNECTIONS {
            let answer = get(address, "/metrics").await;
            assert!(
                answer.starts_with("HTTP/1.1 500 "),
                "round {round}: {answer}"
            );
        }
        // The client does not run, but the server still answers.
        let answer = get(address, "/healthz").await;
        assert!(answer.starts_with("HTTP/1.1 503 "), "{answer}");
        cancel.cancel();
        server.await.unwrap();
    }

    #[test]
    fn connection_slots_are_limited_and_given_back() {
        let open = Arc::new(AtomicUsize::new(0));
        let mut slots: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|_| Slot::take(&open).unwrap())
            .collect();
        assert!(Slot::take(&open).is_none());
        assert!(Slot::take(&open).is_none(), "a refusal takes no slot");
        slots.pop();
        assert!(Slot::take(&open).is_some());
    }

    #[test]
    fn probes_answer_with_the_status_word() {
        let ready = health(HealthState::Ready, true);
        let answer = text(respond(
            b"GET /readyz HTTP/1.1\r\nHost: x\r\n\r\n",
            &ready,
            None,
            false,
        ));
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
        assert!(answer.contains("Content-Length: 3\r\n"), "{answer}");
        assert!(answer.ends_with("\r\n\r\nok\n"), "{answer}");

        let degraded = health(
            HealthState::Degraded(DegradedReasons::SHARDS_NOT_READY),
            false,
        );
        let answer = text(respond(
            b"GET /readyz?x=1 HTTP/1.0\r\n\r\n",
            &degraded,
            None,
            false,
        ));
        assert!(answer.starts_with("HTTP/1.1 503 "), "{answer}");
        assert!(answer.ends_with("\r\n\r\nunhealthy\n"), "{answer}");
        let answer = text(respond(
            b"GET /healthz HTTP/1.1\n\n",
            &degraded,
            None,
            false,
        ));
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
        assert!(answer.ends_with("\r\n\r\ndegraded\n"), "{answer}");
    }

    #[test]
    fn the_detailed_body_lists_the_state_and_shards() {
        let degraded = health(
            HealthState::Degraded(DegradedReasons::SHARDS_NOT_READY),
            true,
        );
        let answer = text(respond(
            b"GET /readyz HTTP/1.1\r\n\r\n",
            &degraded,
            None,
            true,
        ));
        assert!(
            answer.ends_with(
                "\r\n\r\ndegraded\nstate: degraded (shards_not_ready)\nshard 0: ready\nshard 1: resuming\n"
            ),
            "{answer}"
        );
    }

    #[test]
    fn head_has_no_body_and_other_requests_are_refused() {
        let ready = health(HealthState::Ready, true);
        let answer = text(respond(
            b"HEAD /healthz HTTP/1.1\r\n\r\n",
            &ready,
            None,
            false,
        ));
        assert!(answer.ends_with("Connection: close\r\n\r\n"), "{answer}");
        assert!(answer.contains("Content-Length: 3"), "{answer}");

        let answer = text(respond(
            b"POST /healthz HTTP/1.1\r\n\r\n",
            &ready,
            None,
            false,
        ));
        assert!(answer.starts_with("HTTP/1.1 405 "), "{answer}");
        assert!(answer.contains("Allow: GET, HEAD\r\n"), "{answer}");

        let answer = text(respond(
            b"GET /metrics HTTP/1.1\r\n\r\n",
            &ready,
            None,
            false,
        ));
        assert!(answer.starts_with("HTTP/1.1 404 "), "not served: {answer}");
        let answer = text(respond(
            b"GET /metrics?x HTTP/1.1\r\n\r\n",
            &ready,
            Some("rda_x 1\n"),
            false,
        ));
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
        assert!(
            answer.contains("Content-Type: text/plain; version=0.0.4; charset=utf-8\r\n"),
            "{answer}"
        );
        assert!(answer.ends_with("\r\n\r\nrda_x 1\n"), "{answer}");
        assert_eq!(path(b"GET /metrics?a=1 HTTP/1.1\r\n\r\n"), Some("/metrics"));
        assert_eq!(path(b"GET /metrics HTTP/1.1"), None, "incomplete");

        for bad in [
            &b"GET /healthz\r\n\r\n"[..],
            b"GET /healthz SPDY/3\r\n\r\n",
            b"GET /healthz HTTP/1.1",
        ] {
            let answer = text(respond(bad, &ready, None, false));
            assert!(answer.starts_with("HTTP/1.1 400 "), "{answer}");
        }
    }
}
