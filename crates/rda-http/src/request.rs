//! [`Request`]: the awaitable builder every endpoint method returns.

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::future::IntoFuture;
use std::marker::PhantomData;
use std::time::Duration;

use http::HeaderValue;
use rda_base::rt::{BoxFuture, MaybeSend};
use rda_model::format::truncate;
use rda_model::id::Id;
use rda_model::limits;

use crate::client::{Body, Condition, ExtraHeaders, Http, Priority, RawResponse, Response};
use crate::error::{HttpError, InvalidBodySource};
use crate::ratelimit::RateLimitStats;
use crate::route::{Major, Route, RouteKind};

/// A response type an endpoint can return.
///
/// Implemented for every model type a Discord endpoint returns, for `()`
/// (the body is ignored, as for `204 No Content`), for [`RawResponse`], and
/// for [`Response`] around any of these (the body plus the status and
/// headers).
pub trait FromResponse: Sized {
    /// Converts a successful response.
    ///
    /// # Errors
    ///
    /// Returns [`HttpError::Json`] when the body does not match the type.
    fn from_response(route: &Route, response: RawResponse) -> Result<Self, HttpError>;
}

impl FromResponse for () {
    fn from_response(_: &Route, _: RawResponse) -> Result<Self, HttpError> {
        Ok(())
    }
}

impl FromResponse for RawResponse {
    fn from_response(_: &Route, response: RawResponse) -> Result<Self, HttpError> {
        Ok(response)
    }
}

/// `None` for a successful response without a body (204).
impl<T: FromResponse> FromResponse for Option<T> {
    fn from_response(route: &Route, response: RawResponse) -> Result<Self, HttpError> {
        if response.status() == 204 {
            return Ok(None);
        }
        T::from_response(route, response).map(Some)
    }
}

/// A count for each ID, as JSON object.
impl<Marker> FromResponse for BTreeMap<Id<Marker>, u64> {
    fn from_response(route: &Route, response: RawResponse) -> Result<Self, HttpError> {
        let mut body = response.bytes().to_vec();
        rda_model::json::from_slice(&mut body).map_err(|source| HttpError::Json {
            route: route.to_string(),
            source,
            body: response.bytes().clone(),
        })
    }
}

impl<T: FromResponse> FromResponse for Response<T> {
    fn from_response(route: &Route, response: RawResponse) -> Result<Self, HttpError> {
        let status = response.status();
        let headers = response.headers().clone();
        let stats = response.rate_limit();
        let body = T::from_response(route, response)?;
        Ok(Self::new(status, headers, body).with_rate_limit(stats))
    }
}

/// Parses a successful response body as JSON; the [`FromResponse`] impl of
/// every model type, used by generated code.
///
/// # Errors
///
/// Returns [`HttpError::Json`] with the raw body when it does not match `T`.
pub(crate) fn parse_json<T: rda_model::json::FromJson>(
    route: &Route,
    response: RawResponse,
) -> Result<T, HttpError> {
    // discord: developers/resources/channel.mdx, "Trigger Typing
    // Indicator": Discord answers 204 without a body, while its schema also
    // lists a 200 with an empty object. An empty 204 reads as `{}`, so a
    // type whose fields are all optional parses; any other type still
    // fails, naming its first missing field.
    if response.status() == 204 && response.bytes().is_empty() {
        return T::from_json(&mut b"{}".to_vec()).map_err(|source| HttpError::Json {
            route: route.to_string(),
            source,
            body: response.bytes().clone(),
        });
    }
    response.model().map_err(|source| HttpError::Json {
        route: route.to_string(),
        source,
        body: response.bytes().clone(),
    })
}

/// Joins path pieces into a request path, used by generated endpoint methods
/// (generated code avoids macros so it stays stable under rustfmt).
pub(crate) fn join(pieces: &[&dyn fmt::Display]) -> String {
    // Room for an ID or a short literal each, so that usual paths allocate
    // once.
    let mut path = String::with_capacity(pieces.len() * 24);
    for piece in pieces {
        let _ = write!(path, "{piece}");
    }
    path
}

/// A request to Discord, sent when awaited.
///
/// Endpoint methods on [`Api`](crate::client::Api) return one; set options
/// with its methods, then `.await` it:
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http) -> Result<(), rda_http::error::HttpError> {
/// use rda_model::id::ChannelId;
///
/// let channel = http.api().get_channel(ChannelId::new(80351110224678912).unwrap()).await?;
/// # Ok(()) }
/// ```
#[must_use = "a request does nothing until it is awaited"]
pub struct Request<'a, T> {
    http: &'a Http,
    route: Route,
    query: String,
    body: Option<Body>,
    headers: ExtraHeaders,
    invalid: Option<(String, Option<InvalidBodySource>)>,
    /// A problem with the path or headers: fails with
    /// [`HttpError::InvalidRequest`] when awaited.
    refused: Option<String>,
    priority: Option<Priority>,
    max_wait: Option<Duration>,
    output: PhantomData<fn() -> T>,
}

impl<'a, T> Request<'a, T> {
    /// A request on `route` with no query, body or options, answered as
    /// `T`.
    ///
    /// Every endpoint method of [`Api`](crate::client::Api) builds its
    /// request this way. For an endpoint RDA has no method for yet,
    /// [`Http::raw`](crate::client::Http::raw) is simpler: it takes the
    /// path and finds the route itself. Use this function when you want to
    /// name the route yourself: build it with [`Route::new`] (the template is the path with
    /// `{parameters}`, which keeps the rate-limit bucket right), add the
    /// query and body with
    /// [`query`](Self::query), [`json`](Self::json) or [`body`](Self::body),
    /// and await it. The request goes through the same rate limiter,
    /// retries and middleware as the built-in ones.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(http: rda_http::client::Http) -> Result<(), rda_http::error::HttpError> {
    /// use rda_http::request::Request;
    /// use rda_http::route::{Major, Method, Route, RouteKind};
    /// use rda_http::client::RawResponse;
    ///
    /// let route = Route::new(
    ///     Method::Get,
    ///     "/channels/{channel_id}/pins",
    ///     Major::Channel(80351110224678912),
    ///     RouteKind::Standard,
    ///     "/channels/80351110224678912/pins".to_owned(),
    /// );
    /// let pins: RawResponse = Request::new(&http, route).query("limit", 10).await?;
    /// # let _ = pins;
    /// # Ok(()) }
    /// ```
    pub fn new(http: &'a Http, route: Route) -> Self {
        let refused = empty_segment(route.path()).then(|| {
            format!(
                "a path parameter of `{}` is empty; pass the ID, name or token it stands for",
                route.key().template
            )
        });
        Self {
            http,
            route,
            query: String::new(),
            body: None,
            headers: ExtraHeaders::default(),
            invalid: None,
            refused,
            priority: None,
            max_wait: None,
            output: PhantomData,
        }
    }

    /// Records why the action is taken in the guild's audit log (the
    /// `X-Audit-Log-Reason` header), for endpoints that create audit log
    /// entries such as bans, kicks, role and channel changes. Other
    /// endpoints ignore it. Server members can read the reason.
    ///
    /// The text is sent URL-encoded, so any characters are fine. Leading
    /// and trailing whitespace is trimmed; an empty reason sends no header.
    ///
    /// A reason longer than the 512 characters Discord takes is cut to fit
    /// and then ends in `…`: a long note must not keep a ban from happening.
    pub fn reason(mut self, reason: &str) -> Self {
        // discord: developers/resources/audit-log.mdx, "Audit Log Entry
        // Object": 1-512 URL-encoded UTF-8 characters.
        let reason = truncate(reason.trim(), AUDIT_LOG_REASON_MAX);
        if reason.is_empty() {
            self.headers.reason = None;
            return self;
        }
        let mut encoded = String::with_capacity(reason.len());
        encode(&mut encoded, &reason);
        // Percent-encoding leaves only visible ASCII, which is always a
        // valid header value.
        self.headers.reason = HeaderValue::from_str(&encoded).ok();
        self
    }

    /// Appends the query parameter `name=value`, percent-encoding both.
    /// Call it again for more parameters; a repeated name is sent as many
    /// times as it is added.
    pub fn query(mut self, name: &str, value: impl fmt::Display) -> Self {
        self.query
            .push(if self.query.is_empty() { '?' } else { '&' });
        encode(&mut self.query, name);
        self.query.push('=');
        encode(&mut self.query, &value.to_string());
        self
    }

    /// Sets the query parameter `name` to `value`, in place of a value it
    /// already has.
    pub(crate) fn replace_query(mut self, name: &str, value: impl fmt::Display) -> Self {
        let mut key = String::new();
        encode(&mut key, name);
        key.push('=');
        let mut query = String::new();
        for pair in self
            .query
            .trim_start_matches('?')
            .split('&')
            .filter(|pair| !pair.is_empty() && !pair.starts_with(&key))
        {
            query.push(if query.is_empty() { '?' } else { '&' });
            query.push_str(pair);
        }
        self.query = query;
        self.query(name, value)
    }

    /// Sends the header `name: value` with the request, after the headers
    /// the client sets itself: for a header Discord added that RDA has no
    /// setting for yet. Call it again for more headers; a repeated name is
    /// sent as many times as it is added. The value is marked sensitive, so
    /// it never appears in debug output.
    ///
    /// The headers the client manages cannot be set this way:
    /// `Authorization` and `Proxy-Authorization` (credentials),
    /// `User-Agent`, `Content-Type` and `Content-Length` (from the
    /// [body](Self::body)), `Host`, `X-Audit-Log-Reason` (use
    /// [`reason`](Self::reason)) and the REST proxy's `X-Rda-*` headers.
    ///
    /// A `GET` with extra headers is never coalesced with an identical
    /// one in flight (see
    /// [`HttpBuilder::without_shared_gets`](crate::client::HttpBuilder::without_shared_gets)).
    ///
    /// # Errors
    ///
    /// Awaiting the request fails with [`HttpError::InvalidRequest`]
    /// without sending it when `name` is one of the managed headers.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(http: rda_http::client::Http) -> Result<(), rda_http::error::HttpError> {
    /// use http::{HeaderName, HeaderValue};
    /// use rda_http::route::Method;
    ///
    /// let response = http
    ///     .raw(Method::Get, "/applications/@me")
    ///     .header(HeaderName::from_static("x-new-option"), HeaderValue::from_static("1"))
    ///     .await?;
    /// # let _ = response;
    /// # Ok(()) }
    /// ```
    pub fn header(mut self, name: http::HeaderName, mut value: HeaderValue) -> Self {
        const MANAGED: [&str; 7] = [
            "authorization",
            "proxy-authorization",
            "user-agent",
            "content-type",
            "content-length",
            "host",
            "x-audit-log-reason",
        ];
        // `HeaderName` is always lowercase.
        if MANAGED.contains(&name.as_str()) || name.as_str().starts_with("x-rda-") {
            self.refused.get_or_insert_with(|| {
                format!(
                    "the `{name}` header is set by the client; use the matching setting instead"
                )
            });
            return self;
        }
        value.set_sensitive(true);
        self.headers.other.push((name, value));
        self
    }

    /// The same request sent through `http` with a user's OAuth2 access
    /// token instead of the bot token; `major` is the token's major
    /// parameter. The caller sets the token itself with
    /// [`authorization`](Self::authorization).
    pub(crate) fn with_bearer(mut self, http: &'a Http, major: Major) -> Self {
        // discord: developers/resources/webhook.mdx and developers/
        // interactions/receiving-and-responding.mdx: these routes carry
        // their own token in the path and take no authorization.
        if self.route.kind() != RouteKind::Standard {
            let message = format!(
                "`{}` is not sent with a user's access token; await the request itself instead",
                self.route
            );
            return self.refuse(message);
        }
        self.http = http;
        self.route = self.route.with_bearer(major);
        self
    }

    /// Makes the request fail with [`HttpError::InvalidRequest`] carrying
    /// `message` when awaited, without sending it. An earlier problem is
    /// kept.
    pub(crate) fn refuse(mut self, message: impl Into<String>) -> Self {
        self.refused.get_or_insert_with(|| message.into());
        self
    }

    /// [`fail`](Self::fail) with the error of a check that refused the body,
    /// which the [`HttpError`] keeps as its source.
    pub(crate) fn fail_with(mut self, error: impl Into<InvalidBodySource>) -> Self {
        self.invalid.get_or_insert_with(|| {
            let source = error.into();
            (source.to_string(), Some(source))
        });
        self
    }

    /// Sends `authorization` as the `Authorization` header instead of the
    /// bot token, for requests made with OAuth2 credentials. The value is
    /// marked sensitive so that it never appears in debug output.
    pub(crate) fn authorization(mut self, mut authorization: HeaderValue) -> Self {
        authorization.set_sensitive(true);
        self.headers.authorization = Some(authorization);
        self
    }

    /// Makes the request fail with [`HttpError::InvalidBody`] carrying
    /// `message` when awaited, without sending it. An earlier failure is
    /// kept.
    pub(crate) fn fail(mut self, message: impl Into<String>) -> Self {
        self.invalid.get_or_insert_with(|| (message.into(), None));
        self
    }

    /// Sets the request body as it is, replacing an earlier one: use it
    /// for bodies that are not JSON. For JSON use [`json`](Self::json).
    pub fn body(mut self, body: Body) -> Self {
        self.body = Some(body);
        self
    }

    /// Serializes `body` as the JSON body (`application/json`), replacing
    /// an earlier one.
    ///
    /// # Errors
    ///
    /// A body that fails to serialize makes the request fail with
    /// [`HttpError::InvalidBody`] when awaited, without sending it.
    pub fn json(mut self, body: &impl serde_core::Serialize) -> Self {
        match serde_json::to_vec(body) {
            Ok(bytes) => self.body = Some(Body::json(bytes)),
            Err(error) => self.invalid = Some((error.to_string(), None)),
        }
        self
    }

    /// Sends `files` with the message: the JSON body becomes the
    /// `payload_json` part of a `multipart/form-data` body, with an
    /// `attachments` list naming each file, followed by the files. With no
    /// files the request is unchanged.
    ///
    /// Use it on endpoints that take a message, such as
    /// [`create_message`](crate::client::Api::create_message). A body that
    /// is not a JSON object makes the request fail with
    /// [`HttpError::InvalidBody`] without sending it.
    pub fn files(self, files: &[crate::builders::upload::Upload]) -> Self {
        self.with_files(files, None)
    }

    /// Sends `files` with an initial interaction response, such as
    /// [`create_interaction_response`](crate::client::Api::create_interaction_response):
    /// like [`files`](Self::files), except that the `attachments` list goes
    /// into the callback's `data` object (created if missing), where
    /// Discord reads the response's message. With no files the request is
    /// unchanged.
    ///
    /// A body whose `data` is not a JSON object makes the request fail with
    /// [`HttpError::InvalidBody`] without sending it.
    // discord: developers/reference.mdx, "Uploading Files": the
    // attachments of a callback go in its callback data.
    pub fn callback_files(self, files: &[crate::builders::upload::Upload]) -> Self {
        self.with_files(files, Some("data"))
    }

    /// Sends `files` with the first message of a post in a forum or media
    /// channel ([`create_thread`](crate::client::Api::create_thread) with a
    /// [`CreateForumThreadRequest`](crate::api::CreateForumThreadRequest)):
    /// like [`files`](Self::files), except that the `attachments` list goes
    /// into the body's `message` object (created if missing). With no
    /// files the request is unchanged.
    ///
    /// A body whose `message` is not a JSON object makes the request fail
    /// with [`HttpError::InvalidBody`] without sending it.
    // discord: developers/resources/channel.mdx, "Start Thread in Forum or
    // Media Channel": `attachments` is a field of the message params.
    pub fn post_files(self, files: &[crate::builders::upload::Upload]) -> Self {
        self.with_files(files, Some("message"))
    }

    /// Turns the JSON body into a multipart body carrying `files`, with the
    /// `attachments` list at the top level or inside the member `inside`.
    fn with_files(
        mut self,
        files: &[crate::builders::upload::Upload],
        inside: Option<&str>,
    ) -> Self {
        if files.is_empty() {
            return self;
        }
        let payload = self
            .body
            .as_ref()
            .map(|body| body.bytes.clone())
            .unwrap_or_default();
        match crate::builders::upload::multipart(&payload, files, inside) {
            Ok(body) => self.body = Some(body),
            Err(error) => {
                self.invalid
                    .get_or_insert_with(|| (error.message().to_owned(), None));
            }
        }
        self
    }

    /// How long to wait for the rate limit before failing with
    /// [`HttpError::RateLimited`]; zero never waits. The waits of all
    /// attempts count together. The default depends on
    /// the priority ([`Priority::default_max_wait`]); the first response to
    /// an interaction never waits.
    pub fn max_wait(mut self, max_wait: Duration) -> Self {
        self.max_wait = Some(max_wait);
        self
    }

    /// How long one attempt may take once it is sent, from connecting to
    /// the end of the response, before it fails with
    /// [`HttpError::Transport`] (kind
    /// [`Timeout`](crate::transport::TransportErrorKind::Timeout)). Waiting
    /// for the rate limit does not count; that is
    /// [`max_wait`](Self::max_wait).
    ///
    /// The default is 15 seconds, and 120 seconds for uploads (files, or a
    /// body of 256 KiB and more); change it for the whole client with
    /// [`HttpBuilder::timeout`](crate::client::HttpBuilder::timeout) and
    /// [`upload_timeout`](crate::client::HttpBuilder::upload_timeout). Set
    /// it here for a request that needs more, such as very large files over
    /// a slow connection.
    ///
    /// Behind a REST proxy the proxy's own limit for its connection to
    /// Discord (the defaults above) still applies. A custom
    /// [`Transport`](crate::transport::Transport) has to honour the value
    /// ([`RequestTimeout`](crate::transport::RequestTimeout)). A `GET` with
    /// its own timeout is not coalesced with an identical one.
    ///
    /// ```no_run
    /// # async fn run(http: rda_http::client::Http, video: rda_http::builders::upload::Upload,
    /// #     message: rda_http::api::CreateMessageRequest) -> Result<(), rda_http::error::HttpError> {
    /// use std::time::Duration;
    /// use rda_model::id::ChannelId;
    ///
    /// http.api()
    ///     .create_message(ChannelId::new(80351110224678912).unwrap(), message)
    ///     .files(&[video])
    ///     .timeout(Duration::from_secs(600))
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.headers.timeout = Some(timeout);
        self
    }

    /// Sends the request only if `wanted` still says yes when it is its
    /// turn: after every wait for the rate limit, right before it is sent,
    /// and again before each retry. When it says no, the request fails with
    /// [`HttpError::NotWanted`] and its place in the rate limit goes to the
    /// next one.
    ///
    /// For work that can become pointless while it waits: an edit that a
    /// newer edit replaces, a message about something that is over, a role
    /// for a member who left.
    ///
    /// `wanted` is called on the request's task and must be quick; a
    /// request sent without waiting is asked once. Behind a REST proxy the
    /// request waits in the proxy, which cannot ask, so only waits in the
    /// client and retries are covered. A `GET` with a condition is not
    /// coalesced with an identical one.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(http: rda_http::client::Http, edit: rda_http::api::UpdateMessageRequest)
    /// #     -> Result<(), rda_http::error::HttpError> {
    /// use std::sync::Arc;
    /// use std::sync::atomic::{AtomicU64, Ordering};
    ///
    /// use rda_http::error::HttpError;
    /// use rda_model::id::{ChannelId, MessageId};
    ///
    /// # let (channel, message) = (ChannelId::new(1).unwrap(), MessageId::new(2).unwrap());
    /// // Counts up with every change of the scoreboard.
    /// let latest = Arc::new(AtomicU64::new(7));
    ///
    /// let mine = latest.load(Ordering::Relaxed);
    /// let result = http
    ///     .api()
    ///     .update_message(channel, message, edit)
    ///     .only_if(move || latest.load(Ordering::Relaxed) == mine)
    ///     .await;
    /// match result {
    ///     // A newer edit is on its way.
    ///     Err(HttpError::NotWanted { .. }) => {}
    ///     other => { other?; }
    /// }
    /// # Ok(()) }
    /// ```
    pub fn only_if(mut self, wanted: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        self.headers.condition = Some(Condition::new(wanted));
        self
    }

    /// Fails with [`HttpError::RateLimited`] instead of waiting whenever
    /// the rate limit is not free right now: the same as
    /// `max_wait(Duration::ZERO)`. For requests that are worthless late,
    /// such as a typing indicator or a live status edit. A 429 Discord
    /// answers is not tried again either, since the limiter then knows the
    /// wait.
    ///
    /// [`HttpError::RateLimited`]: crate::error::HttpError::RateLimited
    pub fn reject_on_ratelimit(self) -> Self {
        self.max_wait(Duration::ZERO)
    }

    /// Sets the request's [`Priority`]. The default is
    /// [`Priority::Interaction`] on interaction-token routes and elsewhere
    /// the priority of the [`Priority::scope`] the request is awaited in,
    /// or [`Priority::Realtime`] outside of one ([`Priority::of`]).
    pub fn priority(mut self, priority: Priority) -> Self {
        self.priority = Some(priority);
        self
    }

    /// Says that sending this request twice does the same as sending it
    /// once, so the client may try it again after a network error or a
    /// server error (`5xx`), when nobody knows whether the first try
    /// arrived.
    ///
    /// `GET`, `PUT` and `DELETE` requests are tried again anyway. A `POST`
    /// usually creates something new each time, and a `PATCH` may undo what
    /// somebody changed in between, so the client does not repeat them on
    /// its own. Set this on one that is safe to repeat, such as an edit of
    /// one of the bot's own messages, or
    /// [`create_message`](crate::client::Api::create_message) with a
    /// [`nonce`](crate::api::CreateMessageRequest::nonce) and
    /// [`enforce_nonce`](crate::api::CreateMessageRequest::enforce_nonce)
    /// (what [`Reply::nonce`](crate::builders::Reply::nonce) sets). On any
    /// other `POST` the action may happen twice.
    ///
    /// The helpers of the `rda` crate set it for their edits and for new
    /// channel messages, which get a nonce.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(
    /// #     http: rda_http::client::Http,
    /// #     channel: rda_model::id::ChannelId,
    /// # ) -> Result<(), rda_http::error::HttpError> {
    /// use rda_http::builders::Reply;
    ///
    /// let reply = Reply::new().content("The raffle has ended.").nonce("raffle-17");
    /// http.api()
    ///     .create_message(channel, reply.into_message(None, false))
    ///     .idempotent()
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn idempotent(self) -> Self {
        self.idempotent_if(true)
    }

    /// Like [`idempotent`](Self::idempotent) if `condition` is true; if it
    /// is false, only the request's method decides whether it is tried
    /// again, as by default.
    pub fn idempotent_if(mut self, condition: bool) -> Self {
        self.headers.idempotent = condition;
        self
    }

    /// The route this request goes to.
    pub fn route(&self) -> &Route {
        &self.route
    }

    /// Makes the request return a [`Response`]: the same typed body, plus
    /// the HTTP status and the response headers. Nothing else about the
    /// request changes.
    ///
    /// ```no_run
    /// # async fn run(http: rda_http::client::Http) -> Result<(), rda_http::error::HttpError> {
    /// let response = http.api().get_my_user().with_headers().await?;
    /// let bucket = response.headers().get("x-ratelimit-bucket");
    /// let user = response.body();
    /// # let _ = (bucket, user);
    /// # Ok(()) }
    /// ```
    pub fn with_headers(self) -> Request<'a, Response<T>> {
        self.returning()
    }

    /// Makes the request return `None` when Discord answers without a body
    /// (`204 No Content`), instead of failing with [`HttpError::Json`]
    /// because the typed body is missing.
    ///
    /// The endpoints where Discord documents both return an `Option`
    /// already. This is for the others whose docs say that an empty answer
    /// is possible, and for a request where a query parameter asks for one,
    /// such as [`ExecuteWebhook::wait`](crate::api::ExecuteWebhook::wait).
    ///
    /// ```no_run
    /// # use rda_http::{api::ExecuteWebhookRequest, client::Http, error::HttpError};
    /// # use rda_model::id::WebhookId;
    /// # async fn run(http: Http, id: WebhookId, token: &str, body: ExecuteWebhookRequest)
    /// # -> Result<(), HttpError> {
    /// let sent = http
    ///     .api()
    ///     .execute_webhook(id, token, body)
    ///     .wait(false)
    ///     .optional()
    ///     .await?;
    /// assert!(sent.is_none(), "Discord did not wait for the message");
    /// # Ok(()) }
    /// ```
    pub fn optional(self) -> Request<'a, Option<T>> {
        self.returning()
    }

    /// The same request with another output type.
    fn returning<U>(self) -> Request<'a, U> {
        Request {
            http: self.http,
            route: self.route,
            query: self.query,
            body: self.body,
            headers: self.headers,
            invalid: self.invalid,
            refused: self.refused,
            priority: self.priority,
            max_wait: self.max_wait,
            output: PhantomData,
        }
    }
}

impl<'a, T: FromResponse + MaybeSend + 'a> Request<'a, T> {
    /// Sends the request like awaiting it does, and returns its outcome
    /// together with how the rate limit affected it ([`RateLimitStats`]),
    /// also when it failed.
    ///
    /// A successful [`Response`] carries the same numbers
    /// ([`Response::rate_limit`]); use this method when failures matter
    /// too, for example to slow down after a request that waited a long
    /// time for its bucket and then failed for another reason.
    ///
    /// ```no_run
    /// # async fn run(http: rda_http::client::Http) -> Result<(), rda_http::error::HttpError> {
    /// use std::time::Duration;
    /// use rda_model::id::ChannelId;
    ///
    /// let (result, stats) = http
    ///     .api()
    ///     .get_channel(ChannelId::new(80351110224678912).unwrap())
    ///     .send_with_stats()
    ///     .await;
    /// if stats.was_limited(Duration::from_secs(1)) {
    ///     // Slow down: the route's bucket is busy.
    /// }
    /// let channel = result?;
    /// # let _ = channel;
    /// # Ok(()) }
    /// ```
    pub fn send_with_stats(self) -> BoxFuture<'a, (Result<T, HttpError>, RateLimitStats)> {
        Box::pin(async move {
            let mut stats = RateLimitStats::default();
            let result = self.run(&mut stats).await;
            (result, stats)
        })
    }

    /// Sends the request, recording into `stats` how the rate limit
    /// affected it.
    async fn run(self, stats: &mut RateLimitStats) -> Result<T, HttpError> {
        if let Some(message) = self.refused {
            return Err(HttpError::InvalidRequest {
                route: self.route.to_string(),
                message,
            });
        }
        if let Some((message, source)) = self.invalid {
            return Err(HttpError::InvalidBody {
                route: self.route.to_string(),
                message,
                source,
            });
        }
        let priority = self.priority.unwrap_or_else(|| Priority::of(&self.route));
        let max_wait = self
            .max_wait
            .unwrap_or_else(|| priority.default_max_wait_on(&self.route));
        let response = self
            .http
            .execute(
                &self.route,
                &self.query,
                self.body,
                self.headers,
                priority,
                max_wait,
                stats,
            )
            .await?;
        T::from_response(&self.route, response)
    }
}

impl<'a, T: FromResponse + MaybeSend + 'a> IntoFuture for Request<'a, T> {
    type Output = Result<T, HttpError>;
    type IntoFuture = BoxFuture<'a, Result<T, HttpError>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move { self.run(&mut RateLimitStats::default()).await })
    }
}

impl<T> fmt::Debug for Request<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("route", &self.route)
            .field("max_wait", &self.max_wait)
            .finish_non_exhaustive()
    }
}

/// The longest audit log reason, in characters.
const AUDIT_LOG_REASON_MAX: usize = limits::AUDIT_LOG_REASON;

/// `ids` as the comma-separated list some query parameters take.
pub(crate) fn id_list<M>(ids: impl IntoIterator<Item = rda_model::id::Id<M>>) -> String {
    let mut list = String::new();
    for id in ids {
        if !list.is_empty() {
            list.push(',');
        }
        list.push_str(&id.get().to_string());
    }
    list
}

/// `colors` as the `RRGGBB` texts of a shared client theme.
pub(crate) fn bare_hex(colors: &[rda_model::color::Color]) -> Vec<String> {
    let text = |color: &rda_model::color::Color| format!("{:06X}", color.get());
    colors.iter().map(text).collect()
}

/// Percent-encodes `text` for a path segment or query component: everything
/// except unreserved characters (RFC 3986).
pub(crate) fn encode(out: &mut String, text: &str) {
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
}

/// Whether `path` has an empty segment (`//`, or a `/` at the end), which
/// only an empty string parameter produces: no route ends in `/`. Sent, it
/// would reach another endpoint than meant (`/reactions/` instead of
/// `/reactions/{emoji}`) or a webhook route without its token.
fn empty_segment(path: &str) -> bool {
    path.contains("//") || (path.len() > 1 && path.ends_with('/'))
}

/// A percent-encoded path segment, used by generated endpoint methods.
///
/// `.` and `..` are encoded too, so a value can never step out of its place in
/// the path.
pub(crate) fn segment(text: &str) -> String {
    if text == "." || text == ".." {
        return text.replace('.', "%2E");
    }
    let mut out = String::with_capacity(text.len());
    encode(&mut out, text);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_path_parameters_are_detected() {
        assert!(empty_segment("/channels/1/messages/2/reactions/"));
        assert!(empty_segment("/channels/1/messages/2/reactions//3"));
        assert!(empty_segment("/webhooks/1/"));
        assert!(!empty_segment(
            "/channels/1/messages/2/reactions/%F0%9F%91%8D"
        ));
        assert!(!empty_segment("/users/@me"));
        assert!(!empty_segment("/"));
    }

    #[test]
    fn segments_are_percent_encoded() {
        assert_eq!(segment("👍"), "%F0%9F%91%8D");
        assert_eq!(segment("name:123"), "name%3A123");
        assert_eq!(segment("../a b"), "..%2Fa%20b");
        assert_eq!(segment("plain-text_1.~"), "plain-text_1.~");
        assert_eq!(segment(".."), "%2E%2E");
    }
}
