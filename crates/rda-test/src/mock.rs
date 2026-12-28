//! [`MockDiscord`]: a fake Discord REST API behind the HTTP client's
//! transport.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::Clock as _;
use rda_http::route::{Method, Route};
use rda_http::transport::{Transport, TransportError, TransportErrorKind};
use rda_model::id::{ChannelId, MessageId};
use rda_rt::tokio::RealClock;
use serde_json::Value;

use crate::sent::{SentMessage, read_body};

/// The route of a message sent to a channel.
const CREATE_MESSAGE: &str = "/channels/{channel_id}/messages";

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
///   [`unanswered`](Self::unanswered) lists these requests.
/// - [`calls`](Self::calls) lists what was sent, for assertions;
///   [`routes`](Self::routes) lists it as `"POST /channels/{channel_id}/messages"`
///   lines, and [`sent_messages`](Self::sent_messages) reads the messages
///   sent to channels as typed [`SentMessage`]s.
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

/// Computes the response to a request from the request; used by the
/// test bot to answer from its own state.
pub(crate) type Responder = Arc<dyn Fn(&MockCall) -> MockResponse + Send + Sync>;

#[derive(Default)]
struct State {
    queued: BTreeMap<(Method, &'static str), VecDeque<MockResponse>>,
    computed: BTreeMap<(Method, &'static str), Responder>,
    always: BTreeMap<(Method, &'static str), MockResponse>,
    /// The contents of files, by host and path.
    files: BTreeMap<String, Bytes>,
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
    ///
    /// # Panics
    ///
    /// When Discord has no operation `method template`; the message names the
    /// one that is most like it.
    #[track_caller]
    pub fn respond(&self, method: Method, template: &'static str, response: MockResponse) {
        check(method, template);
        self.lock()
            .queued
            .entry((method, template))
            .or_default()
            .push_back(response);
    }

    /// Answers every request to `method template` with `response` once its
    /// queue is empty. Replaces an earlier `respond_always` for the operation.
    ///
    /// # Panics
    ///
    /// When Discord has no operation `method template`; the message names the
    /// one that is most like it.
    #[track_caller]
    pub fn respond_always(&self, method: Method, template: &'static str, response: MockResponse) {
        check(method, template);
        self.lock().always.insert((method, template), response);
    }

    /// Lets the bot download `content` from `url`, a link outside Discord's
    /// API such as that of an attachment: what
    /// `AttachmentExt::bytes` or
    /// [`Http::download`](rda_http::client::Http::download) then returns.
    /// Every download is answered, whatever the query of the link says; the
    /// content given last counts. A link that was not given here answers
    /// `404`, as an expired one does.
    ///
    /// For an upload in a command or form, `attachment_file` and
    /// `upload_file` of an invocation do this too.
    ///
    /// # Panics
    ///
    /// When `url` is no link with a host.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_test::mock::MockDiscord;
    ///
    /// let discord = MockDiscord::new();
    /// let url = "https://cdn.discordapp.com/attachments/1/2/names.txt";
    /// discord.respond_file(url, "Ada\nGrace");
    /// ```
    #[track_caller]
    pub fn respond_file(&self, url: &str, content: impl Into<Bytes>) {
        let key = url.parse().ok().as_ref().and_then(file_key);
        let key = key.unwrap_or_else(|| panic!("`{url}` is no link to a file"));
        self.lock().files.insert(key, content.into());
    }

    /// Answers every request to `method template` that finds neither a
    /// queued response nor a [`respond_always`](Self::respond_always) one
    /// with what `responder` computes from it.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn respond_with(
        &self,
        method: Method,
        template: &'static str,
        responder: Responder,
    ) {
        self.lock().computed.insert((method, template), responder);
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

    /// Every request received so far as `"METHOD template"` lines, in
    /// order, such as `"POST /channels/{channel_id}/messages"` (see
    /// [`MockCall::route`]): a quick way to assert which requests a bot
    /// made, and in which order.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_test::mock::MockDiscord;
    ///
    /// let discord = MockDiscord::new();
    /// // ... run the code under test with `discord.transport()` ...
    /// assert_eq!(discord.routes(), Vec::<String>::new());
    /// // For a bot that posted a message and then reacted to it:
    /// // assert_eq!(discord.routes(), [
    /// //     "POST /channels/{channel_id}/messages",
    /// //     "PUT /channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}/@me",
    /// // ]);
    /// ```
    pub fn routes(&self) -> Vec<String> {
        self.lock().calls.iter().map(MockCall::route).collect()
    }

    /// The requests the mock had no response for, which got a `404`: the
    /// same lines as [`routes`](Self::routes), each of them once. Say what
    /// Discord answers with [`respond`](Self::respond) or
    /// [`respond_always`](Self::respond_always), or
    /// [`respond_file`](Self::respond_file) for a download.
    ///
    /// Look here first when a handler fails in a test only. A `404` that you
    /// have set up, or that the test bots give for something they know not to
    /// exist, is not in it.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_test::mock::MockDiscord;
    ///
    /// let discord = MockDiscord::new();
    /// // ... run the code under test with `discord.transport()` ...
    /// assert_eq!(discord.unanswered(), Vec::<String>::new());
    /// ```
    pub fn unanswered(&self) -> Vec<String> {
        unanswered(&self.lock().calls)
    }

    /// The messages sent to channels so far
    /// (`POST /channels/{channel_id}/messages`, such as `ChannelId::send`
    /// or `Api::create_message`), in order, with their channel and their
    /// text, embeds and components read into a [`SentMessage`].
    /// Interaction answers are not channel messages; the test bot's
    /// outcome lists those.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_test::mock::MockDiscord;
    ///
    /// let discord = MockDiscord::new();
    /// // ... run the code under test with `discord.transport()` ...
    /// if let Some(message) = discord.sent_messages().last() {
    ///     assert_eq!(message.content.as_deref(), Some("Welcome!"));
    /// }
    /// ```
    pub fn sent_messages(&self) -> Vec<SentMessage> {
        self.calls_to(Method::Post, CREATE_MESSAGE)
            .iter()
            .map(MockCall::message)
            .collect()
    }

    /// The requests received so far for `method template`.
    ///
    /// # Panics
    ///
    /// When Discord has no operation `method template`; the message names the
    /// one that is most like it.
    #[track_caller]
    pub fn calls_to(&self, method: Method, template: &str) -> Vec<MockCall> {
        check(method, template);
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
    ) -> (Duration, Result<http::Response<Bytes>, TransportError>) {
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
        let call = MockCall {
            method: method.unwrap_or(Method::Get),
            template,
            path_and_query: request
                .uri()
                .path_and_query()
                .map_or_else(String::new, ToString::to_string),
            headers: request.headers().clone(),
            body: request.body().clone(),
            answer: Bytes::new(),
            answered: false,
        };
        let mut state = self.lock();
        let index = state.calls.len();
        state.calls.push(call.clone());
        let file = file_key(request.uri()).and_then(|key| state.files.get(&key).cloned());
        let (response, responder) = match (method, template) {
            _ if file.is_some() => (file.map(MockResponse::file), None),
            (Some(method), Some(template)) => {
                let key = (method, template);
                match state.queued.get_mut(&key).and_then(VecDeque::pop_front) {
                    Some(response) => (Some(response), None),
                    None => match state.always.get(&key) {
                        Some(response) => (Some(response.clone()), None),
                        None => (None, state.computed.get(&key).map(Arc::clone)),
                    },
                }
            }
            _ => (None, None),
        };
        drop(state);
        // Outside the lock: a responder may look at the mock.
        let response = response.or_else(|| responder.map(|responder| responder(&call)));
        let answered = response.is_some();
        let response = response.unwrap_or_else(|| {
            MockResponse::error(404, 0, "404: Not Found (no MockDiscord response)")
        });
        {
            let mut state = self.lock();
            let call = &mut state.calls[index];
            call.answer = response.body.clone();
            call.answered = answered;
        }
        self.called.notify_waiters();
        (response.delay, response.build())
    }
}

/// The routes of the requests among `calls` that had no response, each once.
pub(crate) fn unanswered(calls: &[MockCall]) -> Vec<String> {
    let mut routes = Vec::new();
    for call in calls.iter().filter(|call| !call.answered) {
        let route = call.route();
        if !routes.contains(&route) {
            routes.push(route);
        }
    }
    routes
}

/// What a file is kept under: the host and path of its link.
fn file_key(url: &http::Uri) -> Option<String> {
    Some(format!("{}{}", url.host()?, url.path()))
}

/// Panics when Discord has no operation `method template`: nothing would ever
/// match it, and a test would look as if the bot had not sent anything.
#[track_caller]
fn check(method: Method, template: &str) {
    if Route::templates().any(|known| known == (method, template)) {
        return;
    }
    let wanted: Vec<&str> = template.split('/').collect();
    let like = |&(known_method, known): &(Method, &str)| {
        let known: Vec<&str> = known.split('/').collect();
        let equal = known
            .iter()
            .zip(&wanted)
            .filter(|(a, b)| a == b || (a.starts_with('{') && b.starts_with('{')))
            .count();
        // As many equal parts as possible, then the length and the method.
        let unlike = known.len().abs_diff(wanted.len());
        (equal, usize::MAX - unlike, known_method == method)
    };
    let nearest = Route::templates().max_by_key(like);
    let nearest = nearest.map_or_else(String::new, |(method, template)| {
        format!("; did you mean `{} {template}`?", method.as_str())
    });
    panic!(
        "Discord has no operation `{} {template}`{nearest}",
        method.as_str()
    );
}

impl Transport for MockDiscord {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        let (delay, response) = self.answer(&request);
        Box::pin(async move {
            if !delay.is_zero() {
                RealClock::new().sleep(delay).await;
            }
            response
        })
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
pub(crate) fn api_path(path: &str) -> String {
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
    /// The body of the answer.
    answer: Bytes,
    /// Whether the mock knew what to answer.
    answered: bool,
}

impl MockCall {
    /// The request as `"METHOD template"`, such as
    /// `"POST /channels/{channel_id}/messages"`; a path that matched no
    /// operation shows as sent, without the query (`"GET /unknown/path"`).
    pub fn route(&self) -> String {
        let method = self.method.as_str();
        let path = match self.template {
            Some(template) => template.to_owned(),
            None => api_path(self.path_and_query.split('?').next().unwrap_or_default()),
        };
        format!("{method} {path}")
    }

    /// The JSON body: the body itself, or the `payload_json` part of a
    /// request with files. `null` for an empty or non-JSON body.
    pub fn json(&self) -> Value {
        read_body(&self.headers, &self.body).0
    }

    /// The ID of the message in the answer.
    pub(crate) fn answered_id(&self) -> Option<MessageId> {
        let answer: Value = serde_json::from_slice(&self.answer).ok()?;
        // Everything else Discord answers has no author.
        answer.get("author")?;
        answer["id"].as_str()?.parse().ok()
    }

    /// The body read as a message (text, embeds, components, files), with
    /// the ID it got, and the channel filled in for `POST /channels/{channel_id}/messages`.
    /// Meaningful for requests that send or edit a message.
    pub fn message(&self) -> SentMessage {
        let (body, files) = read_body(&self.headers, &self.body);
        let mut message = SentMessage::from_json(body);
        message.files = files;
        message.id = self.answered_id();
        if self.template == Some(CREATE_MESSAGE) {
            message.channel_id = api_path(&self.path_and_query)
                .strip_prefix("/channels/")
                .and_then(|rest| rest.split('/').next())
                .and_then(|id| id.parse::<ChannelId>().ok());
        }
        message
    }
}

impl fmt::Display for MockCall {
    /// The [`route`](Self::route).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.route())
    }
}

/// A response for [`MockDiscord`] to send.
#[derive(Clone, Debug)]
pub struct MockResponse {
    kind: Kind,
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Bytes,
    delay: Duration,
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
            delay: Duration::ZERO,
        }
    }

    /// The contents of a file.
    fn file(content: Bytes) -> Self {
        Self {
            headers: Vec::new(),
            ..Self::json(200, content)
        }
    }

    /// `204 No Content`.
    pub fn no_content() -> Self {
        Self {
            kind: Kind::Http,
            status: 204,
            headers: Vec::new(),
            body: Bytes::new(),
            delay: Duration::ZERO,
        }
    }

    /// An error in Discord's shape: `{"message": .., "code": ..}`.
    pub fn error(status: u16, code: u32, message: &str) -> Self {
        let body = serde_json::json!({"message": message, "code": code});
        Self::json(status, body.to_string())
    }

    /// A `429` for the bucket of one route, telling the client to wait
    /// `retry_after`. Requests to other routes go on.
    pub fn rate_limited(retry_after: Duration) -> Self {
        Self::too_many_requests(retry_after, false)
    }

    /// A `429` for the bot's global limit, telling the client to wait
    /// `retry_after` with every request.
    pub fn globally_rate_limited(retry_after: Duration) -> Self {
        Self::too_many_requests(retry_after, true)
    }

    // discord: discord-api-docs developers/topics/rate-limits.mdx (429 body
    // fields `message`, `retry_after`, `global`; `X-RateLimit-Scope`;
    // `Retry-After` is the body's `retry_after` rounded up to whole seconds).
    fn too_many_requests(retry_after: Duration, global: bool) -> Self {
        let seconds = retry_after.as_secs_f64();
        let rounded = retry_after.as_millis().div_ceil(1000);
        let mut response = Self::json(
            429,
            format!(r#"{{"message": "You are being rate limited.", "retry_after": {seconds}, "global": {global}}}"#),
        )
        .header("retry-after", rounded.max(1).to_string())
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
            delay: Duration::ZERO,
        }
    }

    /// Lets the response take this long to arrive, to test what happens
    /// meanwhile. The request is recorded at once. On a paused clock
    /// (`#[rda::test]`) the test does not wait for real.
    #[must_use]
    pub fn delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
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

#[cfg(test)]
mod tests {
    use super::*;

    fn message(run: impl FnOnce() + std::panic::UnwindSafe) -> String {
        let panic = std::panic::catch_unwind(run).unwrap_err();
        *panic.downcast::<String>().expect("a message")
    }

    #[test]
    fn a_template_that_does_not_exist_panics_with_the_nearest() {
        let text = message(|| {
            let reaction = "/channels/{channel_id}/messages/{message_id}/reactions/{emoji}/@me";
            let _ = MockDiscord::new().calls_to(Method::Put, reaction);
        });
        assert!(
            text.contains("/reactions/{emoji}/@me`; did you mean"),
            "{text}"
        );
        assert!(
            text.contains(
                "`PUT /channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}/@me`"
            ),
            "{text}"
        );
        let text = message(|| {
            let response = MockResponse::no_content();
            MockDiscord::new().respond(Method::Post, "/guilds/{guild_id}", response);
        });
        assert!(text.contains("did you mean `"), "{text}");
        let known = "/channels/{channel_id}/messages";
        assert!(MockDiscord::new().calls_to(Method::Post, known).is_empty());
    }

    #[test]
    fn an_error_may_have_any_text() {
        let text = "Line \"1\"\nC:\\2";
        let answer = MockResponse::error(400, 50035, text).build().unwrap();
        let body: Value = serde_json::from_slice(answer.body()).unwrap();
        assert_eq!(body["message"], text);
        assert_eq!(body["code"], 50035);
    }

    #[test]
    fn a_limit_is_never_shorter_in_the_header() {
        for (millis, header) in [(0, "1"), (300, "1"), (2000, "2"), (64_570, "65")] {
            let answer = MockResponse::rate_limited(Duration::from_millis(millis));
            let answer = answer.build().unwrap();
            assert_eq!(answer.headers()["retry-after"], header, "{millis} ms");
        }
    }

    /// A website that signs people in asks for these; they are not in the
    /// OpenAPI description.
    #[test]
    fn signing_in_can_be_answered() {
        let discord = MockDiscord::new();
        for path in ["/oauth2/token", "/oauth2/token/revoke"] {
            discord.respond_always(Method::Post, path, MockResponse::json(200, "{}"));
            assert!(discord.calls_to(Method::Post, path).is_empty());
        }
    }
}
