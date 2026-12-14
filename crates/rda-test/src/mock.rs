//! [`MockDiscord`]: a fake Discord REST API behind the HTTP client's
//! transport.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_http::route::{Method, Route};
use rda_http::transport::{Transport, TransportError, TransportErrorKind};

/// A fake Discord REST API for tests.
///
/// Give [`transport`](Self::transport) to the client builder; every request
/// the client sends is then matched to its Discord operation with
/// [`Route::recognize`], answered with the response queued for that
/// operation, and recorded. Nothing goes over the network.
///
/// - Responses queued with [`respond`](Self::respond) are used once each, in
///   order; one set with [`respond_always`](Self::respond_always) answers
///   every request after the queue is empty.
/// - A request with no response answers `404` with Discord's error shape
///   (code `0`), and a path no operation matches as well, so a missing setup
///   shows up as an error in the test instead of a hang.
/// - [`calls`](Self::calls) lists what was sent, for assertions.
///
/// The client's base URL may be anything: a leading `/api` and `/v<N>` are
/// stripped before matching.
///
/// # Examples
///
/// ```
/// use rda_http::route::Method;
/// use rda_test::mock::{MockDiscord, MockResponse};
///
/// let discord = MockDiscord::new();
/// discord.respond(
///     Method::Get,
///     "/channels/{channel_id}",
///     MockResponse::json(200, r#"{"id": "1", "type": 0}"#),
/// );
/// // Http::builder(token).transport(discord.transport()) ...
/// assert!(discord.calls().is_empty());
/// ```
#[derive(Clone, Default)]
pub struct MockDiscord {
    state: Arc<Mutex<State>>,
    /// Woken after every recorded request.
    called: Arc<tokio::sync::Notify>,
}

#[derive(Default)]
struct State {
    queued: BTreeMap<(Method, &'static str), VecDeque<MockResponse>>,
    always: BTreeMap<(Method, &'static str), MockResponse>,
    calls: Vec<MockCall>,
}

impl MockDiscord {
    /// A mock with no responses set up.
    pub fn new() -> Self {
        Self::default()
    }

    /// The transport to give to `Http::builder(..).transport(..)`.
    pub fn transport(&self) -> Arc<dyn Transport> {
        Arc::new(self.clone())
    }

    /// Queues `response` for the next request to the operation `method
    /// template` (the template as in Discord's OpenAPI description, such as
    /// `/channels/{channel_id}/messages`). Queued responses are used once
    /// each, in the order they were queued.
    pub fn respond(&self, method: Method, template: &'static str, response: MockResponse) {
        self.lock()
            .queued
            .entry((method, template))
            .or_default()
            .push_back(response);
    }

    /// Answers every request to `method template` with `response` once its
    /// queue is empty. Replaces an earlier `respond_always` for the operation.
    pub fn respond_always(&self, method: Method, template: &'static str, response: MockResponse) {
        self.lock().always.insert((method, template), response);
    }

    /// Every request received so far, in order.
    pub fn calls(&self) -> Vec<MockCall> {
        self.lock().calls.clone()
    }

    /// Waits until at least `count` requests have been received in total
    /// (see [`calls`](Self::calls)). Wrap it in a timeout in tests, since
    /// it waits forever if the requests never come.
    pub async fn wait_for_calls(&self, count: usize) {
        loop {
            // Registered before the check, so a request in between wakes it.
            let called = self.called.notified();
            if self.lock().calls.len() >= count {
                return;
            }
            called.await;
        }
    }

    /// The requests received so far for `method template`.
    pub fn calls_to(&self, method: Method, template: &str) -> Vec<MockCall> {
        self.lock()
            .calls
            .iter()
            .filter(|call| call.method == method && call.template == Some(template))
            .cloned()
            .collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // A panicking test thread must not hide the calls from the others.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn answer(
        &self,
        request: &http::Request<Bytes>,
    ) -> Result<http::Response<Bytes>, TransportError> {
        let method = match *request.method() {
            http::Method::GET => Some(Method::Get),
            http::Method::POST => Some(Method::Post),
            http::Method::PUT => Some(Method::Put),
            http::Method::PATCH => Some(Method::Patch),
            http::Method::DELETE => Some(Method::Delete),
            _ => None,
        };
        let path = api_path(request.uri().path());
        let route = method.and_then(|method| Route::recognize(method, &path));
        let template = route.as_ref().map(Route::template);
        let mut state = self.lock();
        state.calls.push(MockCall {
            method: method.unwrap_or(Method::Get),
            template,
            path_and_query: request
                .uri()
                .path_and_query()
                .map_or_else(String::new, ToString::to_string),
            headers: request.headers().clone(),
            body: request.body().clone(),
        });
        let response = match (method, template) {
            (Some(method), Some(template)) => {
                let key = (method, template);
                match state.queued.get_mut(&key).and_then(VecDeque::pop_front) {
                    Some(response) => Some(response),
                    None => state.always.get(&key).cloned(),
                }
            }
            _ => None,
        };
        drop(state);
        self.called.notify_waiters();
        let response = response.unwrap_or_else(|| {
            MockResponse::error(404, 0, "404: Not Found (no MockDiscord response)")
        });
        response.build()
    }
}

impl Transport for MockDiscord {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        let response = self.answer(&request);
        Box::pin(async move { response })
    }
}

impl fmt::Debug for MockDiscord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MockDiscord")
            .field("calls", &self.lock().calls.len())
            .finish_non_exhaustive()
    }
}

/// The path below the API root: a leading `/api` and `/v<N>` are removed.
fn api_path(path: &str) -> String {
    let mut rest = path;
    if let Some(stripped) = rest.strip_prefix("/api") {
        rest = stripped;
    }
    if let Some(stripped) = rest.strip_prefix("/v")
        && let Some((version, tail)) = stripped.split_once('/')
        && !version.is_empty()
        && version.bytes().all(|b| b.is_ascii_digit())
    {
        return format!("/{tail}");
    }
    rest.to_owned()
}

/// A request [`MockDiscord`] received.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct MockCall {
    /// The HTTP method.
    pub method: Method,
    /// The template of the operation it matched, or `None` if it matched none.
    pub template: Option<&'static str>,
    /// The path and query string as sent, including the API prefix.
    pub path_and_query: String,
    /// The request headers (including `Authorization`: don't print them).
    pub headers: http::HeaderMap,
    /// The request body.
    pub body: Bytes,
}

/// A response for [`MockDiscord`] to send.
#[derive(Clone, Debug)]
pub struct MockResponse {
    kind: Kind,
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Bytes,
}

#[derive(Clone, Debug)]
enum Kind {
    Http,
    Fail(TransportErrorKind),
}

impl MockResponse {
    /// A response with `status` and a JSON `body`.
    pub fn json(status: u16, body: impl Into<Bytes>) -> Self {
        Self {
            kind: Kind::Http,
            status,
            headers: vec![("content-type", "application/json".to_owned())],
            body: body.into(),
        }
    }

    /// `204 No Content`.
    pub fn no_content() -> Self {
        Self {
            kind: Kind::Http,
            status: 204,
            headers: Vec::new(),
            body: Bytes::new(),
        }
    }

    /// An error in Discord's shape: `{"message": .., "code": ..}`.
    pub fn error(status: u16, code: u32, message: &str) -> Self {
        let message = message.replace('\\', "\\\\").replace('"', "\\\"");
        Self::json(
            status,
            format!(r#"{{"message": "{message}", "code": {code}}}"#),
        )
    }

    /// A `429` for a per-route bucket (`global = false`) or the global
    /// limit, telling the client to wait `retry_after`.
    // discord: discord-api-docs developers/topics/rate-limits.mdx (429 body
    // fields `message`, `retry_after`, `global`; `X-RateLimit-Scope`).
    pub fn rate_limited(retry_after: Duration, global: bool) -> Self {
        let seconds = retry_after.as_secs_f64();
        let mut response = Self::json(
            429,
            format!(r#"{{"message": "You are being rate limited.", "retry_after": {seconds}, "global": {global}}}"#),
        )
        .header("retry-after", retry_after.as_secs().max(1).to_string())
        .header("x-ratelimit-scope", if global { "global" } else { "user" });
        if global {
            response = response.header("x-ratelimit-global", "true");
        }
        response
    }

    /// No response at all: the transport fails with `kind`, as if the
    /// connection failed or timed out.
    pub fn transport_error(kind: TransportErrorKind) -> Self {
        Self {
            kind: Kind::Fail(kind),
            status: 0,
            headers: Vec::new(),
            body: Bytes::new(),
        }
    }

    /// Adds a response header, such as `x-ratelimit-remaining`.
    #[must_use]
    pub fn header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }

    pub(crate) fn build(self) -> Result<http::Response<Bytes>, TransportError> {
        if let Kind::Fail(kind) = self.kind {
            return Err(TransportError::new(kind, None));
        }
        let mut builder = http::Response::builder().status(self.status);
        for (name, value) in self.headers {
            builder = builder.header(name, value);
        }
        builder
            .body(self.body)
            .map_err(|error| TransportError::new(TransportErrorKind::Other, Some(Box::new(error))))
    }
}
