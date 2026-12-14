//! The minimal HTTP/1.1 server behind
//! [`ClientBuilder::health_server`](crate::client::ClientBuilder::health_server).
//!
//! It answers `GET` and `HEAD` for `/healthz` (liveness) and `/readyz`
//! (readiness), one request per connection, and closes the connection after
//! each response. Requests are read up to [`MAX_REQUEST`] bytes and must
//! arrive within [`REQUEST_TIMEOUT`]; at most [`MAX_CONNECTIONS`] are served
//! at once, and further connections are closed at once. Nothing a client
//! sends is echoed back.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rda_base::time::Clock;
use rda_rt::tokio::{Cancellation, TaskTracker};
use tokio::net::{TcpListener, TcpStream};

use super::{Health, HealthMonitor};

/// The largest request head read; longer requests get `400 Bad Request`.
const MAX_REQUEST: usize = 8 * 1024;

/// How long a client has to send its request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// How many connections are served at once.
const MAX_CONNECTIONS: usize = 64;

/// How long to wait after a failed accept (for example when the process
/// ran out of file descriptors) before accepting again.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// Binds the server's socket.
pub(crate) async fn bind(address: SocketAddr) -> io::Result<TcpListener> {
    TcpListener::bind(address).await
}

/// Serves health requests on `listener` until `cancel` fires.
///
/// The detailed body (state and shards) is sent only when the listener is
/// bound to a loopback address; on any other address the body is the
/// status word alone.
pub(crate) async fn run(
    listener: TcpListener,
    monitor: Arc<HealthMonitor>,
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
        if open.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
            open.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let (open, monitor, clock, cancel) = (
            Arc::clone(&open),
            Arc::clone(&monitor),
            Arc::clone(&clock),
            cancel.clone(),
        );
        // Tracked: shutdown waits for it, and it ends with `cancel`.
        let _ = tracker.spawn(async move {
            let timeout = clock.sleep(REQUEST_TIMEOUT);
            tokio::select! {
                () = cancel.cancelled() => {}
                () = timeout => {}
                _ = serve(stream, &monitor, detailed) => {}
            }
            open.fetch_sub(1, Ordering::AcqRel);
        });
    }
    monitor.set_address(None);
}

/// Reads one request from `stream` and writes the response.
async fn serve(stream: TcpStream, monitor: &HealthMonitor, detailed: bool) -> io::Result<()> {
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
    let response = respond(&request[..length], &monitor.snapshot(), detailed);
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

/// The whole HTTP response to `request`.
fn respond(request: &[u8], health: &Health, detailed: bool) -> Vec<u8> {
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
    let mut response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\n\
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

    #[test]
    fn probes_answer_with_the_status_word() {
        let ready = health(HealthState::Ready, true);
        let answer = text(respond(
            b"GET /readyz HTTP/1.1\r\nHost: x\r\n\r\n",
            &ready,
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
            false,
        ));
        assert!(answer.starts_with("HTTP/1.1 503 "), "{answer}");
        assert!(answer.ends_with("\r\n\r\nunhealthy\n"), "{answer}");
        let answer = text(respond(b"GET /healthz HTTP/1.1\n\n", &degraded, false));
        assert!(answer.starts_with("HTTP/1.1 200 OK"), "{answer}");
        assert!(answer.ends_with("\r\n\r\ndegraded\n"), "{answer}");
    }

    #[test]
    fn the_detailed_body_lists_the_state_and_shards() {
        let degraded = health(
            HealthState::Degraded(DegradedReasons::SHARDS_NOT_READY),
            true,
        );
        let answer = text(respond(b"GET /readyz HTTP/1.1\r\n\r\n", &degraded, true));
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
        let answer = text(respond(b"HEAD /healthz HTTP/1.1\r\n\r\n", &ready, false));
        assert!(answer.ends_with("Connection: close\r\n\r\n"), "{answer}");
        assert!(answer.contains("Content-Length: 3"), "{answer}");

        let answer = text(respond(b"POST /healthz HTTP/1.1\r\n\r\n", &ready, false));
        assert!(answer.starts_with("HTTP/1.1 405 "), "{answer}");
        assert!(answer.contains("Allow: GET, HEAD\r\n"), "{answer}");

        let answer = text(respond(b"GET /metrics HTTP/1.1\r\n\r\n", &ready, false));
        assert!(answer.starts_with("HTTP/1.1 404 "), "{answer}");

        for bad in [
            &b"GET /healthz\r\n\r\n"[..],
            b"GET /healthz SPDY/3\r\n\r\n",
            b"GET /healthz HTTP/1.1",
        ] {
            let answer = text(respond(bad, &ready, false));
            assert!(answer.starts_with("HTTP/1.1 400 "), "{answer}");
        }
    }
}
