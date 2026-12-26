//! A small HTTP/1.1 server for the signed `POST` requests Discord sends:
//! interactions ([`http_mode`](crate::http_mode)) and webhook events
//! ([`webhook_events`](crate::webhook_events)).
//!
//! It serves only what those endpoints need and refuses everything else
//! early, before a body is read:
//!
//! 1. The path must be a registered endpoint (`404` otherwise) and the
//!    method `POST` (`405`). A path set for health checks answers `GET` and
//!    `HEAD` with `200`, and the connection closes.
//! 2. The request head must arrive within [`HEADER_TIMEOUT`], be at most
//!    [`MAX_HEAD`] bytes and have at most [`MAX_HEADERS`] header lines
//!    (`431` otherwise).
//! 3. The body needs a `Content-Length` (`411`; chunked bodies are not
//!    accepted), of at most [`MAX_BODY`] bytes (`413`, without reading
//!    it), and must arrive within [`BODY_TIMEOUT`].
//!
//! At most [`MAX_CONNECTIONS`] connections are served at once; further
//! ones are closed at once. Once three quarters of them are taken, each
//! connection closes after its response, so idle keep-alive connections
//! cannot crowd out new ones. When the server shuts down, idle connections
//! close at once and the requests in flight are answered first. Connections
//! stay open between requests (HTTP/1.1 keep-alive), for up to
//! [`IDLE_TIMEOUT`] once one was accepted, unless the client asks to close
//! or a request was refused before its body was read. Nothing a client sends
//! is echoed back.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rda_base::time::{Clock, Mono};

pub(crate) use crate::endpoint::{
    Endpoint, MAX_BODY, Request, Response, Routes, SHUTDOWN_ALLOWANCE,
};
use crate::unwind::CatchUnwind;
use rda_rt::tokio::{Cancellation, TaskTracker};
use tokio::net::{TcpListener, TcpStream};

// The limits follow Discord's own: a request is signed and small, and its
// answer is due within three seconds.
/// The largest request head (request line and headers) accepted.
pub(crate) const MAX_HEAD: usize = 16 * 1024;

/// The most header lines a request may have.
pub(crate) const MAX_HEADERS: usize = 64;

/// How long a client has to send a request head: counted from when the
/// server starts waiting for it, or, on a connection that served a request
/// before, from its first byte.
pub(crate) const HEADER_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a connection that served a request may wait idle for the next
/// one: longer than common reverse proxies keep a connection they reuse
/// (60 to 120 seconds). Closing it before the proxy does would cut off a
/// request the proxy sends at that moment, and Discord does not repeat an
/// interaction. Only a request with a valid signature earns this, so
/// connections that send nothing, or nothing valid, still close early.
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(130);

/// How long a client has to send the body once the head is in, and to
/// take the response.
pub(crate) const BODY_TIMEOUT: Duration = Duration::from_secs(10);

/// How many connections are served at once.
pub(crate) const MAX_CONNECTIONS: usize = 256;

/// How long a connection in the middle of a request may take to finish it
/// once the server shuts down: enough to answer an interaction within
/// Discord's three seconds and to write the answer.
pub(crate) const DRAIN_ALLOWANCE: Duration = Duration::from_secs(5);

/// How long to wait after a failed accept before accepting again.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

impl Response {
    /// The bytes on the wire, with `Connection: close` unless `keep_alive`.
    ///
    /// A status that cannot have a body (`1xx`, `204`, `304`) is written
    /// without `Content-Length` and without a body: RFC 9110 (sections
    /// 8.6 and 15) forbids the header on `1xx` and `204`, and a client may
    /// take it on `304` for the length of a body that is not there.
    fn encode(&self, keep_alive: bool) -> Vec<u8> {
        let bodiless = self.status.starts_with('1')
            || self.status.starts_with("204")
            || self.status.starts_with("304");
        let mut out = format!("HTTP/1.1 {}\r\n", self.status);
        if let Some(content_type) = self.content_type.filter(|_| !bodiless) {
            out.push_str(&format!("Content-Type: {content_type}\r\n"));
        }
        if !bodiless {
            out.push_str(&format!("Content-Length: {}\r\n", self.body.len()));
        }
        out.push_str(&format!(
            "Cache-Control: no-store\r\nConnection: {}\r\n{}\r\n",
            if keep_alive { "keep-alive" } else { "close" },
            self.headers
        ));
        if bodiless {
            return out.into_bytes();
        }
        let mut out = out.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
}

/// Serves `routes` on `listener` until `shutdown` resolves, or `rda dev`
/// closes the standard input to restart the bot, then shuts down in order:
///
/// 1. It stops accepting connections and closes the idle ones.
/// 2. Connections that are receiving or answering a request finish it
///    (Discord fails an interaction whose answer does not arrive within
///    three seconds), for up to [`DRAIN_ALLOWANCE`], and then close.
/// 3. The `tracker` is cancelled, which tells the tasks that watch it, and
///    its tasks (handlers still running) get up to
///    [`SHUTDOWN_ALLOWANCE`] to finish. Only now, so the
///    automatic defers of the requests answered in step 2 still run.
///
/// # Errors
///
/// The listener cannot be switched to non-blocking mode or registered with
/// the runtime.
pub(crate) async fn serve_until(
    listener: std::net::TcpListener,
    routes: Routes,
    clock: Arc<dyn Clock>,
    tracker: TaskTracker,
    shutdown: impl Future<Output = ()>,
) -> io::Result<()> {
    listener.set_nonblocking(true)?;
    let listener = TcpListener::from_std(listener)?;
    let stop = tracker.cancellation().child();
    // Apart from `tracker`: the connections drain before the handlers'
    // tasks are cancelled.
    let connections = TaskTracker::new();
    let server = run(
        listener,
        Arc::new(routes),
        Arc::clone(&clock),
        connections.clone(),
        stop.clone(),
    );
    tokio::select! {
        () = server => {}
        () = shutdown => {}
        () = crate::signals::stdin_closed() => {}
    }
    // The listener is gone with `server`; this closes idle connections
    // and lets the others finish their request.
    stop.cancel();
    // Each connection stops by itself within `DRAIN_ALLOWANCE`; the
    // longer wait here only guards against a stuck task.
    if connections
        .shutdown(&*clock, SHUTDOWN_ALLOWANCE)
        .await
        .is_err()
    {
        tracing::warn!(
            "connections were still open {SHUTDOWN_ALLOWANCE:?} after the HTTP server stopped"
        );
    }
    if tracker.shutdown(&*clock, SHUTDOWN_ALLOWANCE).await.is_err() {
        tracing::warn!(
            "handlers were still running {SHUTDOWN_ALLOWANCE:?} after the HTTP server stopped"
        );
    }
    Ok(())
}

/// Serves `routes` on `listener` until `cancel` fires. Connection tasks
/// run in `tracker`; once `cancel` fires, an idle connection closes at
/// once and one in the middle of a request finishes it first, for at
/// most [`DRAIN_ALLOWANCE`].
pub(crate) async fn run(
    listener: TcpListener,
    routes: Arc<Routes>,
    clock: Arc<dyn Clock>,
    tracker: TaskTracker,
    cancel: Cancellation,
) {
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
        let (routes, clock, cancel) = (Arc::clone(&routes), Arc::clone(&clock), cancel.clone());
        // Tracked: shutdown waits for it, and it ends with `cancel`.
        let _ = tracker.spawn(async move {
            let mut connection = Connection {
                stream,
                buffer: Vec::new(),
                accepted: false,
                // Given back however the task ends, a panic included.
                slot,
            };
            let serving = connection.serve(&routes, &*clock, &cancel);
            let cut_off = async {
                cancel.cancelled().await;
                clock.sleep(DRAIN_ALLOWANCE).await;
            };
            tokio::select! {
                () = serving => {}
                () = cut_off => {}
            }
        });
    }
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

    /// Whether three quarters of the slots are taken: then connections
    /// close after their response instead of waiting idle for the next.
    fn crowded(&self) -> bool {
        self.0.load(Ordering::Acquire) >= MAX_CONNECTIONS / 4 * 3
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Answers `request` with `endpoint`; a panic while answering (in
/// `handle` itself or in the future it returns) becomes a `500`, so the
/// client gets an answer and the connection carries on.
async fn answer(endpoint: Arc<dyn Endpoint>, request: Request) -> Response {
    let answering = Box::pin(async move { endpoint.handle(request).await });
    match CatchUnwind(answering).await {
        Ok(response) => response,
        Err(()) => {
            tracing::error!("an HTTP endpoint panicked while answering a request");
            Response::text("500 Internal Server Error", "internal error")
        }
    }
}

/// Why no request could be read.
enum ReadError {
    /// The connection closed, failed or timed out: close without a word.
    Gone,
    /// The request gets this response without reaching an endpoint: a
    /// refusal, or the answer to a health check. Then the connection
    /// closes.
    Last(Response),
}

/// One client connection and the bytes read from it but not used yet.
struct Connection {
    stream: TcpStream,
    buffer: Vec<u8>,
    /// Whether an endpoint accepted a request on this connection (answered
    /// it with a `2xx`), which it does only for signed ones.
    accepted: bool,
    slot: Slot,
}

impl Connection {
    /// Serves requests until the client closes, a request is refused, a
    /// timeout passes, or `cancel` fires: then the request being received
    /// or answered is finished first, with `Connection: close`.
    async fn serve(&mut self, routes: &Routes, clock: &dyn Clock, cancel: &Cancellation) {
        loop {
            let read = self.read_request(routes, clock, cancel).await;
            let (request, endpoint, keep_alive) = match read {
                Ok(read) => read,
                Err(ReadError::Gone) => return,
                Err(ReadError::Last(response)) => {
                    let _ = self.write(&response.encode(false), clock).await;
                    return;
                }
            };
            let mut response = answer(endpoint, request).await;
            self.accepted |= response.status.starts_with('2');
            let keep_alive = keep_alive && !cancel.is_cancelled() && !self.slot.crowded();
            if self
                .write(&response.encode(keep_alive), clock)
                .await
                .is_err()
            {
                // The response is dropped undelivered, and with it what
                // was to run once it was written.
                return;
            }
            response.delivered();
            if !keep_alive {
                return;
            }
        }
    }

    /// Reads one request for a registered endpoint; also whether the
    /// connection may stay open after it. While no byte of the request
    /// has arrived the connection is idle, and `cancel` closes it.
    async fn read_request(
        &mut self,
        routes: &Routes,
        clock: &dyn Clock,
        cancel: &Cancellation,
    ) -> Result<(Request, Arc<dyn Endpoint>, bool), ReadError> {
        let start = clock.mono();
        let mut head_deadline = start.saturating_add(HEADER_TIMEOUT);
        let mut received_at = (!self.buffer.is_empty()).then_some(start);
        let head_end = loop {
            if let Some(end) = complete_head(&self.buffer).map_err(ReadError::Last)? {
                break end;
            }
            if self.buffer.is_empty() {
                let accepted = self.accepted;
                let deadline = if accepted {
                    start.saturating_add(IDLE_TIMEOUT)
                } else {
                    head_deadline
                };
                tokio::select! {
                    () = cancel.cancelled() => return Err(ReadError::Gone),
                    filled = self.fill(deadline, clock) => filled?,
                }
                if accepted {
                    head_deadline = clock.mono().saturating_add(HEADER_TIMEOUT);
                }
            } else {
                self.fill(head_deadline, clock).await?;
            }
            received_at.get_or_insert_with(|| clock.mono());
        };
        let received_at = received_at.unwrap_or_else(|| clock.mono());
        let head = parse_head(&self.buffer[..head_end]).map_err(ReadError::Last)?;
        let health = routes.health.contains(&head.path);
        if health && matches!(head.method.as_str(), "GET" | "HEAD") {
            return Err(ReadError::Last(if head.method == "GET" {
                Response::text("200 OK", "ok")
            } else {
                Response::empty("200 OK")
            }));
        }
        let endpoint = routes
            .endpoints
            .iter()
            .find(|(path, _)| *path == head.path)
            .map(|(_, endpoint)| Arc::clone(endpoint));
        let endpoint = match endpoint {
            Some(endpoint) if head.method == "POST" => endpoint,
            None if !health => {
                return Err(ReadError::Last(Response::text(
                    "404 Not Found",
                    "not found",
                )));
            }
            endpoint => {
                let mut response = Response::text("405 Method Not Allowed", "method not allowed");
                response.headers = match (endpoint, health) {
                    (Some(_), true) => "Allow: GET, HEAD, POST\r\n",
                    (Some(_), false) => "Allow: POST\r\n",
                    (None, _) => "Allow: GET, HEAD\r\n",
                };
                return Err(ReadError::Last(response));
            }
        };
        let length = content_length(&head.headers).map_err(ReadError::Last)?;
        if expects_continue(&head.headers) && self.buffer.len() == head_end {
            self.write(b"HTTP/1.1 100 Continue\r\n\r\n", clock)
                .await
                .map_err(|_| ReadError::Gone)?;
        }
        let body_deadline = clock.mono().saturating_add(BODY_TIMEOUT);
        while self.buffer.len() < head_end + length {
            self.fill(body_deadline, clock).await?;
        }
        let body = self.buffer[head_end..head_end + length].to_vec();
        self.buffer.drain(..head_end + length);
        let request = Request {
            headers: head.headers,
            body,
            received_at,
        };
        Ok((request, endpoint, head.keep_alive))
    }

    /// Reads more bytes into the buffer, before `deadline`.
    async fn fill(&mut self, deadline: Mono, clock: &dyn Clock) -> Result<(), ReadError> {
        let mut chunk = [0; 8 * 1024];
        let read = async {
            loop {
                self.stream.readable().await?;
                match self.stream.try_read(&mut chunk) {
                    Ok(read) => return Ok::<_, io::Error>(read),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error),
                }
            }
        };
        let read = tokio::select! {
            read = read => read,
            () = clock.sleep_until(deadline) => return Err(ReadError::Gone),
        };
        match read {
            Ok(0) | Err(_) => Err(ReadError::Gone),
            Ok(count) => {
                self.buffer.extend_from_slice(&chunk[..count]);
                Ok(())
            }
        }
    }

    /// Writes `bytes` in full within [`BODY_TIMEOUT`].
    async fn write(&self, bytes: &[u8], clock: &dyn Clock) -> io::Result<()> {
        let write = async {
            let mut written = 0;
            while written < bytes.len() {
                self.stream.writable().await?;
                match self.stream.try_write(&bytes[written..]) {
                    Ok(count) => written += count,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(())
        };
        tokio::select! {
            result = write => result,
            () = clock.sleep(BODY_TIMEOUT) => Err(io::ErrorKind::TimedOut.into()),
        }
    }
}

/// The parsed request line and headers.
#[derive(Debug)]
struct Head {
    method: String,
    /// The target without its query string.
    path: String,
    headers: Vec<(String, String)>,
    keep_alive: bool,
}

/// Where the head in `buffer` ends (after its empty line), if it is
/// complete.
fn head_end(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| at + 4)
}

/// Where the head in `buffer` ends, once it is complete; `None` while more
/// bytes are needed, and `431` once it cannot fit in [`MAX_HEAD`].
///
/// The size is checked on the head found, not only on the buffer before a
/// read: one read can add several kilobytes, and the buffer may also hold
/// a body after the head.
fn complete_head(buffer: &[u8]) -> Result<Option<usize>, Response> {
    let too_large = || {
        Response::text(
            "431 Request Header Fields Too Large",
            "request head too large",
        )
    };
    match head_end(buffer) {
        Some(end) if end > MAX_HEAD => Err(too_large()),
        Some(end) => Ok(Some(end)),
        None if buffer.len() >= MAX_HEAD => Err(too_large()),
        None => Ok(None),
    }
}

fn bad_request() -> Response {
    Response::text("400 Bad Request", "bad request")
}

/// Parses a complete request head.
fn parse_head(head: &[u8]) -> Result<Head, Response> {
    if !clean_line_breaks(head) {
        return Err(bad_request());
    }
    let head = std::str::from_utf8(head).map_err(|_| bad_request())?;
    let mut lines = head.split("\r\n");
    let line = lines.next().unwrap_or_default();
    let mut parts = line.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad_request());
    };
    let http11 = match version {
        "HTTP/1.1" => true,
        "HTTP/1.0" => false,
        _ => return Err(bad_request()),
    };
    if method.is_empty() || !target.starts_with('/') {
        return Err(bad_request());
    }
    let mut headers = Vec::new();
    for line in lines.take_while(|line| !line.is_empty()) {
        if headers.len() == MAX_HEADERS {
            return Err(Response::text(
                "431 Request Header Fields Too Large",
                "too many headers",
            ));
        }
        // Folded lines (obsolete) and names with spaces are refused, as
        // RFC 9112 requires of a server.
        let Some((name, value)) = line.split_once(':') else {
            return Err(bad_request());
        };
        if name.is_empty() || !name.bytes().all(is_token_byte) {
            return Err(bad_request());
        }
        headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
    let connection = |token: &str| {
        headers.iter().any(|(name, value)| {
            name == "connection"
                && value
                    .split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case(token))
        })
    };
    let keep_alive = if http11 {
        !connection("close")
    } else {
        connection("keep-alive")
    };
    Ok(Head {
        method: method.to_owned(),
        path: target.split('?').next().unwrap_or(target).to_owned(),
        headers,
        keep_alive,
    })
}

/// Whether every line of `head` ends in CRLF and no other control byte
/// appears in it but horizontal tab (allowed in header values).
///
/// Lines are split on CRLF only, so a bare CR or LF would stay inside a
/// header value, where a proxy in front that splits on LF alone sees
/// another header: the same request would mean two things (request
/// smuggling). RFC 9112 lets a server refuse such a request, and RFC 9110
/// forbids CR, LF and NUL in field values.
fn clean_line_breaks(head: &[u8]) -> bool {
    head.iter().enumerate().all(|(at, &byte)| match byte {
        b'\r' => head.get(at + 1) == Some(&b'\n'),
        b'\n' => at > 0 && head[at - 1] == b'\r',
        b'\t' => true,
        byte => !byte.is_ascii_control(),
    })
}

/// Whether `byte` may appear in a header name (an RFC 9110 token).
fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

/// The body length: `Content-Length` is required and must be one number
/// within [`MAX_BODY`]; `Transfer-Encoding` is not accepted.
fn content_length(headers: &[(String, String)]) -> Result<usize, Response> {
    let mut lengths = headers
        .iter()
        .filter(|(name, _)| name == "content-length")
        .map(|(_, value)| value.as_str());
    let chunked = headers.iter().any(|(name, _)| name == "transfer-encoding");
    let Some(first) = lengths.next() else {
        if chunked {
            return Err(Response::text(
                "411 Length Required",
                "send the body with a Content-Length",
            ));
        }
        return Err(Response::text("411 Length Required", "length required"));
    };
    // Both headers, or two different lengths, make the body's end
    // ambiguous (request smuggling): refuse.
    if chunked || lengths.any(|other| other != first) {
        return Err(bad_request());
    }
    if first.is_empty() || !first.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(bad_request());
    }
    match first.parse::<usize>() {
        Ok(length) if length <= MAX_BODY => Ok(length),
        _ => Err(Response::text("413 Content Too Large", "body too large")),
    }
}

/// Whether the client waits for `100 Continue` before sending the body.
fn expects_continue(headers: &[(String, String)]) -> bool {
    headers
        .iter()
        .any(|(name, value)| name == "expect" && value.eq_ignore_ascii_case("100-continue"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(text: &str) -> Result<Head, Response> {
        parse_head(text.as_bytes())
    }

    #[test]
    fn a_post_head_is_parsed_with_lowercase_names() {
        let parsed = head(
            "POST /interactions?x=1 HTTP/1.1\r\nHost: example\r\nX-Signature-Ed25519: ab\r\n\r\n",
        )
        .unwrap();
        assert_eq!(parsed.method, "POST");
        assert_eq!(parsed.path, "/interactions");
        assert!(parsed.keep_alive);
        assert_eq!(
            parsed.headers[1],
            ("x-signature-ed25519".to_owned(), "ab".to_owned())
        );
    }

    /// With any one byte of a request changed, what is accepted has clean
    /// names and values and a body length the head really states.
    #[test]
    fn a_changed_byte_never_smuggles_anything_in() {
        let request = b"POST /interactions?x=1 HTTP/1.1\r\nHost: example\r\n\
            Content-Length: 12\r\nConnection: keep-alive, x\r\n\r\n";
        for at in 0..request.len() {
            for byte in 0..=u8::MAX {
                let mut changed = request.to_vec();
                changed[at] = byte;
                let Ok(Some(end)) = complete_head(&changed) else {
                    continue;
                };
                let Ok(parsed) = parse_head(&changed[..end]) else {
                    continue;
                };
                assert!(parsed.path.starts_with('/') && !parsed.path.contains('?'));
                for (name, value) in &parsed.headers {
                    assert!(!name.is_empty() && name.bytes().all(is_token_byte));
                    assert!(!value.contains(['\r', '\n', '\0']));
                }
                if let Ok(length) = content_length(&parsed.headers) {
                    let text = String::from_utf8(changed).unwrap().to_ascii_lowercase();
                    let stated = text
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse().ok());
                    assert_eq!(stated, Some(length), "{text}");
                    assert!(length <= MAX_BODY);
                }
            }
        }
    }

    #[test]
    fn keep_alive_follows_the_version_and_connection_header() {
        let close = head("POST / HTTP/1.1\r\nConnection: Close\r\n\r\n").unwrap();
        assert!(!close.keep_alive);
        let old = head("POST / HTTP/1.0\r\n\r\n").unwrap();
        assert!(!old.keep_alive);
        let old_kept = head("POST / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n").unwrap();
        assert!(old_kept.keep_alive);
    }

    #[test]
    fn malformed_heads_are_refused() {
        for bad in [
            "POST /\r\n\r\n",
            "POST / HTTP/2\r\n\r\n",
            "POST x HTTP/1.1\r\n\r\n",
            "POST / HTTP/1.1\r\nno colon\r\n\r\n",
            "POST / HTTP/1.1\r\n folded: x\r\n\r\n",
            "POST / HTTP/1.1\r\nBad Name: x\r\n\r\n",
            // Bare line breaks and control bytes, which a proxy may read
            // differently.
            "POST / HTTP/1.1\r\nX-A: a\nTransfer-Encoding: chunked\r\n\r\n",
            "POST / HTTP/1.1\r\nX-A: a\rContent-Length: 5\r\n\r\n",
            "POST / HTTP/1.1\nHost: x\r\n\r\n",
            "POST / HTTP/1.1\r\nHost: x\n\r\n",
            "POST / HTTP/1.1\r\nX-A: a\0b\r\n\r\n",
            "POST / HTTP/1.1\r\nX-A: a\x7fb\r\n\r\n",
            "POST /\x01 HTTP/1.1\r\n\r\n",
        ] {
            let response = head(bad).unwrap_err();
            assert_eq!(response.status, "400 Bad Request", "{bad:?}");
        }
        assert_eq!(
            head("POST / HTTP/1.1\r\nX-A: a\tb\r\n\r\n")
                .unwrap()
                .headers[0]
                .1,
            "a\tb"
        );
        let many: String = (0..=MAX_HEADERS).map(|i| format!("h{i}: v\r\n")).collect();
        let response = head(&format!("POST / HTTP/1.1\r\n{many}\r\n")).unwrap_err();
        assert!(response.status.starts_with("431"));
    }

    #[test]
    fn the_head_size_is_checked_on_the_complete_head() {
        let request = |size: usize| {
            let start = "POST / HTTP/1.1\r\nX-Pad: ";
            let padding = "a".repeat(size - start.len() - 4);
            format!("{start}{padding}\r\n\r\n").into_bytes()
        };
        assert_eq!(complete_head(&request(MAX_HEAD)).unwrap(), Some(MAX_HEAD));
        // A head that arrived complete in one read, past the limit.
        let status = complete_head(&request(MAX_HEAD + 1)).unwrap_err().status;
        assert!(status.starts_with("431"), "{status}");
        let status = complete_head(&request(24 * 1024)).unwrap_err().status;
        assert!(status.starts_with("431"), "{status}");
        // An incomplete head waits for more bytes until it reaches the limit.
        let partial = &request(MAX_HEAD + 100)[..MAX_HEAD - 1];
        assert_eq!(complete_head(partial).unwrap(), None);
        let partial = &request(MAX_HEAD + 100)[..MAX_HEAD];
        assert!(complete_head(partial).is_err());
        // A small head followed by a large body is fine.
        let mut pipelined = request(100);
        pipelined.extend(std::iter::repeat_n(b'x', 2 * MAX_HEAD));
        assert_eq!(complete_head(&pipelined).unwrap(), Some(100));
    }

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn the_body_length_must_be_one_bounded_content_length() {
        assert_eq!(
            content_length(&headers(&[("content-length", "12")])).unwrap(),
            12
        );
        let status = |pairs: &[(&str, &str)]| content_length(&headers(pairs)).unwrap_err().status;
        assert!(status(&[]).starts_with("411"));
        assert!(status(&[("transfer-encoding", "chunked")]).starts_with("411"));
        assert!(
            status(&[("transfer-encoding", "chunked"), ("content-length", "3")]).starts_with("400")
        );
        assert!(status(&[("content-length", "3"), ("content-length", "4")]).starts_with("400"));
        assert!(status(&[("content-length", "+3")]).starts_with("400"));
        assert!(status(&[("content-length", "1048577")]).starts_with("413"));
        assert!(status(&[("content-length", "99999999999999999999999")]).starts_with("413"));
    }

    #[test]
    fn responses_carry_length_and_connection() {
        let text = String::from_utf8(Response::empty("204 No Content").encode(true)).unwrap();
        assert_eq!(
            text,
            "HTTP/1.1 204 No Content\r\nCache-Control: no-store\r\nConnection: keep-alive\r\n\r\n",
            "a 204 carries no Content-Length"
        );
        let empty = String::from_utf8(Response::empty("200 OK").encode(false)).unwrap();
        assert!(empty.contains("Content-Length: 0\r\n"), "{empty}");
        let body = Response::with_body("200 OK", "application/json", b"{}".to_vec()).encode(false);
        let text = String::from_utf8(body).unwrap();
        assert!(text.starts_with("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"));
        assert!(text.ends_with("Connection: close\r\n\r\n{}"), "{text}");
    }

    /// Panics while answering, before and after its first poll.
    struct Panicking;

    impl Endpoint for Panicking {
        fn handle(&self, request: Request) -> rda_base::rt::BoxFuture<'static, Response> {
            if request.body == b"now" {
                panic!("the endpoint failed at once");
            }
            Box::pin(async { panic!("the endpoint failed later") })
        }
    }

    /// Answers `200 OK`.
    struct Fine;

    impl Endpoint for Fine {
        fn handle(&self, _: Request) -> rda_base::rt::BoxFuture<'static, Response> {
            Box::pin(async { Response::text("200 OK", "fine") })
        }
    }

    /// Posts `body` to `path` on a new connection and reads the response
    /// until the server closes it.
    async fn post(address: std::net::SocketAddr, path: &str, body: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = format!(
            "POST {path} HTTP/1.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        let _ = stream.read_to_end(&mut response).await;
        String::from_utf8_lossy(&response).into_owned()
    }

    fn routes() -> Arc<Routes> {
        let panicking: Arc<dyn Endpoint> = Arc::new(Panicking);
        let fine: Arc<dyn Endpoint> = Arc::new(Fine);
        Arc::new(Routes {
            endpoints: vec![("/panic".to_owned(), panicking), ("/fine".to_owned(), fine)],
            health: vec!["/healthz".to_owned(), "/fine".to_owned()],
        })
    }

    #[tokio::test]
    async fn a_panicking_endpoint_answers_500_and_frees_its_connection_slot() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let tracker = TaskTracker::new();
        let clock: Arc<dyn Clock> = Arc::new(rda_rt::tokio::RealClock::new());
        let cancel = tracker.cancellation().child();
        let server = tokio::spawn(run(
            listener,
            routes(),
            clock,
            tracker.clone(),
            cancel.clone(),
        ));
        // More panics than there are connection slots: a leaked slot per
        // panic would refuse the connections after them.
        for round in 0..=MAX_CONNECTIONS {
            let body = if round % 2 == 0 { "now" } else { "later" };
            let response = post(address, "/panic", body).await;
            assert!(
                response.starts_with("HTTP/1.1 500 "),
                "round {round}: {response:?}"
            );
        }
        let response = post(address, "/fine", "").await;
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:?}");
        cancel.cancel();
        server.await.unwrap();
    }

    /// Sends `request` on `stream` and reads what comes back at once;
    /// empty when the server closed the connection.
    async fn ask(stream: &mut TcpStream, request: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _ = stream.write_all(request.as_bytes()).await;
        let mut response = vec![0; 4096];
        let read = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut response));
        let read = read.await.expect("neither an answer nor the end");
        String::from_utf8_lossy(&response[..read.unwrap_or(0)]).into_owned()
    }

    #[tokio::test]
    async fn a_health_path_answers_get_and_head() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let tracker = TaskTracker::new();
        let clock: Arc<dyn Clock> = Arc::new(rda_rt::tokio::RealClock::new());
        let cancel = tracker.cancellation().child();
        let server = tokio::spawn(run(
            listener,
            routes(),
            clock,
            tracker.clone(),
            cancel.clone(),
        ));
        for (request, status, contains) in [
            ("GET /healthz", "200", "Connection: close\r\n\r\nok\n"),
            ("GET /healthz?probe=1", "200", "ok\n"),
            ("HEAD /healthz", "200", "Content-Length: 0\r\n"),
            ("POST /healthz", "405", "Allow: GET, HEAD\r\n"),
            ("GET /fine", "200", "ok\n"),
            ("PUT /fine", "405", "Allow: GET, HEAD, POST\r\n"),
            ("GET /panic", "405", "Allow: POST\r\n"),
            ("GET /", "404", "not found"),
        ] {
            let mut stream = TcpStream::connect(address).await.unwrap();
            let answer = ask(&mut stream, &format!("{request} HTTP/1.1\r\n\r\n")).await;
            let start = format!("HTTP/1.1 {status} ");
            assert!(answer.starts_with(&start), "{request}: {answer}");
            assert!(answer.contains(contains), "{request}: {answer}");
        }
        cancel.cancel();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_connection_that_served_a_request_waits_longer_for_the_next() {
        const REQUEST: &str = "POST /fine HTTP/1.1\r\nContent-Length: 0\r\n\r\n";
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let tracker = TaskTracker::new();
        let clock: Arc<dyn Clock> = Arc::new(rda_rt::tokio::RealClock::new());
        let cancel = tracker.cancellation().child();
        let server = tokio::spawn(run(
            listener,
            routes(),
            Arc::clone(&clock),
            tracker.clone(),
            cancel.clone(),
        ));
        let mut proxy = TcpStream::connect(address).await.unwrap();
        assert!(ask(&mut proxy, REQUEST).await.starts_with("HTTP/1.1 200"));
        let mut slow = TcpStream::connect(address).await.unwrap();
        assert!(ask(&mut slow, REQUEST).await.starts_with("HTTP/1.1 200"));
        slow.try_write(b"POST").unwrap();
        let mut silent = TcpStream::connect(address).await.unwrap();
        clock
            .sleep(HEADER_TIMEOUT + Duration::from_millis(1500))
            .await;
        assert_eq!(ask(&mut silent, "").await, "", "a silent connection stays");
        assert_eq!(ask(&mut slow, "").await, "", "a slow head is waited for");
        assert!(ask(&mut proxy, REQUEST).await.starts_with("HTTP/1.1 200"));
        cancel.cancel();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_crowded_server_closes_connections_after_their_response() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let tracker = TaskTracker::new();
        let clock: Arc<dyn Clock> = Arc::new(rda_rt::tokio::RealClock::new());
        let cancel = tracker.cancellation().child();
        let server = tokio::spawn(run(
            listener,
            routes(),
            Arc::clone(&clock),
            tracker.clone(),
            cancel.clone(),
        ));
        let keep_alive = async || {
            let mut stream = TcpStream::connect(address).await.unwrap();
            let request = "POST /fine HTTP/1.1\r\nContent-Length: 0\r\n\r\n";
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut response = vec![0; 4096];
            let read = stream.read(&mut response).await.unwrap();
            (
                stream,
                String::from_utf8_lossy(&response[..read]).into_owned(),
            )
        };
        let (_open, response) = keep_alive().await;
        assert!(!response.contains("Connection: close"), "{response}");
        // Idle connections that hold three quarters of the slots.
        let mut idle = Vec::new();
        for _ in 0..MAX_CONNECTIONS / 4 * 3 {
            idle.push(TcpStream::connect(address).await.unwrap());
        }
        // Let the server accept them all.
        let (_, response) = keep_alive().await;
        let mut crowded = response.contains("Connection: close");
        for _ in 0..50 {
            if crowded {
                break;
            }
            clock.sleep(Duration::from_millis(20)).await;
            crowded = keep_alive().await.1.contains("Connection: close");
        }
        assert!(crowded, "a crowded server keeps connections alive");
        drop(idle);
        cancel.cancel();
        server.await.unwrap();
    }

    /// Answers with a large body once `gate` opens, reporting on
    /// `received` that the request arrived and on `written` whether the
    /// server delivered the response.
    struct Watched {
        received: Arc<tokio::sync::Notify>,
        gate: Arc<tokio::sync::Notify>,
        written: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
    }

    impl Endpoint for Watched {
        fn handle(&self, _: Request) -> rda_base::rt::BoxFuture<'static, Response> {
            let gate = Arc::clone(&self.gate);
            let written = self.written.lock().unwrap().take().unwrap();
            self.received.notify_one();
            Box::pin(async move {
                gate.notified().await;
                // Larger than the socket buffers, so writing it to a closed
                // connection fails rather than vanishing into a buffer.
                let body = vec![b'x'; 8 * 1024 * 1024];
                Response::with_body("200 OK", "text/plain", body).on_written(move || {
                    let _ = written.send(());
                })
            })
        }
    }

    /// A server with one [`Watched`] endpoint at `/watched`: its address,
    /// arrival signal, gate and delivery report, and what stops it.
    async fn watched_server() -> (
        std::net::SocketAddr,
        Arc<tokio::sync::Notify>,
        Arc<tokio::sync::Notify>,
        tokio::sync::oneshot::Receiver<()>,
        Cancellation,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let received = Arc::new(tokio::sync::Notify::new());
        let gate = Arc::new(tokio::sync::Notify::new());
        let (sender, written) = tokio::sync::oneshot::channel();
        let watched: Arc<dyn Endpoint> = Arc::new(Watched {
            received: Arc::clone(&received),
            gate: Arc::clone(&gate),
            written: std::sync::Mutex::new(Some(sender)),
        });
        let tracker = TaskTracker::new();
        let clock: Arc<dyn Clock> = Arc::new(rda_rt::tokio::RealClock::new());
        let cancel = tracker.cancellation().child();
        let routes = Arc::new(Routes {
            endpoints: vec![("/watched".to_owned(), watched)],
            health: Vec::new(),
        });
        let server = tokio::spawn(run(listener, routes, clock, tracker, cancel.clone()));
        (address, received, gate, written, cancel, server)
    }

    #[tokio::test]
    async fn a_response_counts_as_delivered_once_it_was_written() {
        let (address, _received, gate, written, cancel, server) = watched_server().await;
        gate.notify_one();
        let response = post(address, "/watched", "").await;
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:.40}");
        assert_eq!(written.await, Ok(()), "the response was delivered");
        cancel.cancel();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_response_that_cannot_be_written_is_not_delivered() {
        use tokio::io::AsyncWriteExt;
        let (address, received, gate, written, cancel, server) = watched_server().await;
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream
            .write_all(b"POST /watched HTTP/1.1\r\nContent-Length: 0\r\n\r\n")
            .await
            .unwrap();
        received.notified().await;
        // The client goes away before the answer is ready, resetting the
        // connection (a zero linger), so the server's writes fail at once
        // instead of filling the socket buffers of the closed connection.
        #[allow(deprecated, reason = "a zero linger does not block on drop")]
        stream.set_linger(Some(Duration::ZERO)).unwrap();
        drop(stream);
        gate.notify_one();
        let written = tokio::time::timeout(Duration::from_secs(30), written)
            .await
            .expect("the server gave up the write");
        assert!(written.is_err(), "a failed write is not a delivery");
        cancel.cancel();
        server.await.unwrap();
    }
}
