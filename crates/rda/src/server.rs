//! A small HTTP/1.1 server for the signed `POST` requests Discord sends:
//! interactions ([`http_mode`](crate::http_mode)) and webhook events
//! ([`webhook_events`](crate::webhook_events)).
//!
//! It serves only what those endpoints need and refuses everything else
//! early, before a body is read:
//!
//! 1. The path must be a registered endpoint (`404` otherwise) and the
//!    method `POST` (`405`).
//! 2. The request head must arrive within [`HEADER_TIMEOUT`], be at most
//!    [`MAX_HEAD`] bytes and have at most [`MAX_HEADERS`] header lines
//!    (`431` otherwise).
//! 3. The body needs a `Content-Length` (`411`; chunked bodies are not
//!    accepted), of at most [`MAX_BODY`] bytes (`413`, without reading
//!    it), and must arrive within [`BODY_TIMEOUT`].
//!
//! At most [`MAX_CONNECTIONS`] connections are served at once; further
//! ones are closed at once. Connections stay open between requests
//! (HTTP/1.1 keep-alive) unless the client asks to close or a request was
//! refused before its body was read. Nothing a client sends is echoed back.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Mono};
use rda_rt::tokio::{Cancellation, TaskTracker};
use tokio::net::{TcpListener, TcpStream};

// The limits follow Discord's own: a request is signed and small, and its
// answer is due within three seconds.
/// The largest request body accepted: 1 MiB.
pub(crate) const MAX_BODY: usize = 1024 * 1024;

/// The largest request head (request line and headers) accepted.
pub(crate) const MAX_HEAD: usize = 16 * 1024;

/// The most header lines a request may have.
pub(crate) const MAX_HEADERS: usize = 64;

/// How long a client has to send a request head, counted from when the
/// server starts waiting for it (so it also bounds idle keep-alive
/// connections).
pub(crate) const HEADER_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a client has to send the body once the head is in, and to
/// take the response.
pub(crate) const BODY_TIMEOUT: Duration = Duration::from_secs(10);

/// How many connections are served at once.
pub(crate) const MAX_CONNECTIONS: usize = 256;

/// How long to wait after a failed accept before accepting again.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// One request whose head and body were read in full.
#[derive(Debug)]
pub(crate) struct Request {
    /// The headers, names lowercased, in arrival order.
    pub(crate) headers: Vec<(String, String)>,
    /// The raw body.
    pub(crate) body: Vec<u8>,
    /// When its first byte arrived.
    #[cfg_attr(not(feature = "http-mode"), allow(dead_code))]
    pub(crate) received_at: Mono,
}

impl Request {
    /// The value of the first header named `name` (lowercase), if any.
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// A response to write.
#[derive(Debug)]
pub(crate) struct Response {
    /// The status line's code and reason, such as `200 OK`.
    pub(crate) status: &'static str,
    /// The body's content type, if it has a body.
    pub(crate) content_type: Option<&'static str>,
    /// The body.
    pub(crate) body: Vec<u8>,
    /// Extra header lines, each ending in CRLF.
    pub(crate) headers: &'static str,
}

impl Response {
    /// A response with no body.
    pub(crate) fn empty(status: &'static str) -> Self {
        Self {
            status,
            content_type: None,
            body: Vec::new(),
            headers: "",
        }
    }

    /// A response with a short plain-text body.
    pub(crate) fn text(status: &'static str, text: &str) -> Self {
        Self {
            status,
            content_type: Some("text/plain; charset=utf-8"),
            body: format!("{text}\n").into_bytes(),
            headers: "",
        }
    }

    /// A response with `body` of type `content_type`.
    #[cfg_attr(not(feature = "http-mode"), allow(dead_code))]
    pub(crate) fn with_body(
        status: &'static str,
        content_type: &'static str,
        body: Vec<u8>,
    ) -> Self {
        Self {
            status,
            content_type: Some(content_type),
            body,
            headers: "",
        }
    }

    /// The bytes on the wire, with `Connection: close` unless `keep_alive`.
    fn encode(&self, keep_alive: bool) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {}\r\n", self.status);
        if let Some(content_type) = self.content_type {
            out.push_str(&format!("Content-Type: {content_type}\r\n"));
        }
        out.push_str(&format!(
            "Content-Length: {}\r\nCache-Control: no-store\r\nConnection: {}\r\n{}\r\n",
            self.body.len(),
            if keep_alive { "keep-alive" } else { "close" },
            self.headers
        ));
        let mut out = out.into_bytes();
        out.extend_from_slice(&self.body);
        out
    }
}

/// Answers the requests of one path.
pub(crate) trait Endpoint: Send + Sync + 'static {
    /// The response to `request`.
    fn handle(&self, request: Request) -> BoxFuture<'static, Response>;
}

/// The endpoints by path.
pub(crate) type Routes = Vec<(String, Arc<dyn Endpoint>)>;

/// How long running handlers get to finish after the server stops.
pub(crate) const SHUTDOWN_ALLOWANCE: Duration = Duration::from_secs(10);

/// Serves `routes` on `listener` until `shutdown` resolves, then stops
/// accepting, closes the connections and gives the tasks of `tracker`
/// (handlers still running) up to [`SHUTDOWN_ALLOWANCE`] to finish.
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
    let server = run(
        listener,
        Arc::new(routes),
        Arc::clone(&clock),
        tracker.clone(),
        stop.clone(),
    );
    tokio::select! {
        () = server => {}
        () = shutdown => stop.cancel(),
    }
    if tracker.shutdown(&*clock, SHUTDOWN_ALLOWANCE).await.is_err() {
        tracing::warn!(
            "handlers were still running {SHUTDOWN_ALLOWANCE:?} after the HTTP server stopped"
        );
    }
    Ok(())
}

/// Serves `routes` on `listener` until `cancel` fires. Connection tasks
/// run in `tracker` and end with `cancel` too.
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
        if open.fetch_add(1, Ordering::AcqRel) >= MAX_CONNECTIONS {
            open.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let (open, routes, clock, cancel) = (
            Arc::clone(&open),
            Arc::clone(&routes),
            Arc::clone(&clock),
            cancel.clone(),
        );
        // Tracked: shutdown waits for it, and it ends with `cancel`.
        let _ = tracker.spawn(async move {
            let mut connection = Connection {
                stream,
                buffer: Vec::new(),
            };
            cancel
                .run_until_cancelled(connection.serve(&routes, &*clock))
                .await;
            open.fetch_sub(1, Ordering::AcqRel);
        });
    }
}

/// Why no request could be read.
enum ReadError {
    /// The connection closed, failed or timed out: close without a word.
    Gone,
    /// The request is refused with this response; then the connection
    /// closes.
    Refused(Response),
}

/// One client connection and the bytes read from it but not used yet.
struct Connection {
    stream: TcpStream,
    buffer: Vec<u8>,
}

impl Connection {
    /// Serves requests until the client closes, a request is refused, or a
    /// timeout passes.
    async fn serve(&mut self, routes: &Routes, clock: &dyn Clock) {
        loop {
            let (request, endpoint, keep_alive) = match self.read_request(routes, clock).await {
                Ok(read) => read,
                Err(ReadError::Gone) => return,
                Err(ReadError::Refused(response)) => {
                    let _ = self.write(&response.encode(false), clock).await;
                    return;
                }
            };
            let response = endpoint.handle(request).await;
            if self
                .write(&response.encode(keep_alive), clock)
                .await
                .is_err()
                || !keep_alive
            {
                return;
            }
        }
    }

    /// Reads one request for a registered endpoint; also whether the
    /// connection may stay open after it.
    async fn read_request(
        &mut self,
        routes: &Routes,
        clock: &dyn Clock,
    ) -> Result<(Request, Arc<dyn Endpoint>, bool), ReadError> {
        let head_deadline = clock.mono().saturating_add(HEADER_TIMEOUT);
        let mut received_at = (!self.buffer.is_empty()).then(|| clock.mono());
        let head_end = loop {
            if let Some(end) = complete_head(&self.buffer).map_err(ReadError::Refused)? {
                break end;
            }
            self.fill(head_deadline, clock).await?;
            received_at.get_or_insert_with(|| clock.mono());
        };
        let received_at = received_at.unwrap_or_else(|| clock.mono());
        let head = parse_head(&self.buffer[..head_end]).map_err(ReadError::Refused)?;
        let Some(endpoint) = routes
            .iter()
            .find(|(path, _)| *path == head.path)
            .map(|(_, endpoint)| Arc::clone(endpoint))
        else {
            return Err(ReadError::Refused(Response::text(
                "404 Not Found",
                "not found",
            )));
        };
        if head.method != "POST" {
            let mut response = Response::text("405 Method Not Allowed", "method not allowed");
            response.headers = "Allow: POST\r\n";
            return Err(ReadError::Refused(response));
        }
        let length = content_length(&head.headers).map_err(ReadError::Refused)?;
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
            "HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nCache-Control: no-store\r\n\
             Connection: keep-alive\r\n\r\n"
        );
        let body = Response::with_body("200 OK", "application/json", b"{}".to_vec()).encode(false);
        let text = String::from_utf8(body).unwrap();
        assert!(text.starts_with("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"));
        assert!(text.ends_with("Connection: close\r\n\r\n{}"), "{text}");
    }
}
