//! [`WebhookHttp`]: sending messages through a webhook, without a bot token.
//!
//! A webhook's URL holds its ID and its token, and the token alone is enough
//! to send, edit, read and delete the webhook's messages, and to read,
//! rename and delete the webhook itself. That makes
//! webhooks the simplest way to post from a script, a CI job or a server
//! that has no bot: create the webhook in the channel's settings in
//! Discord, copy its URL, and give it to [`WebhookHttp::new`].
//!
//! The token is a permanent secret: anyone who has it can post in the
//! channel. It is never sent as an `Authorization` header, never shown by
//! `Debug`, and never appears in logs or errors, which name routes by their
//! template only.

use std::fmt;
use std::future::IntoFuture;
use std::marker::PhantomData;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, Runtime, TaskHandle};
use rda_base::time::Clock;
use rda_model::id::{ChannelId, MessageId, TagId, WebhookId};
use rda_model::limits;
use rda_model::message::{Message, MessageFlags};
use rda_model::secret::Secret;
use rda_model::str::Str;
use rda_model::webhook::{GuildIncomingWebhook, Webhook};

use crate::api::{
    CreateWebhookMessageRequest, UpdateWebhookByTokenRequest, UpdateWebhookMessageRequest,
};
use crate::builders::{Reply, ValidationError};
use crate::client::{Http, HttpBuilder, Priority};
use crate::error::HttpError;
use crate::request::{FromResponse, Request, join, segment};
use crate::route::{Major, Method, Route, RouteKind};
use crate::transport::TransportError;

/// The ID and token of a webhook: everything needed to use it.
///
/// Parse one from a webhook URL with [`from_url`](Self::from_url) (or
/// `str::parse`), or build one from parts with [`new`](Self::new). `Debug`
/// shows the ID only; the token is redacted and wiped from memory on drop.
///
/// # Examples
///
/// ```
/// use rda_http::webhook::WebhookCredentials;
///
/// let credentials: WebhookCredentials =
///     "https://discord.com/api/webhooks/223704706495545344/3d89bb7572e0fb30d8128367b3b1b44fecd1726de135cbe28a41f8b2f777c372ba2939e72279b94526ff5d1bd4358d65cf11"
///         .parse()?;
/// assert_eq!(credentials.id().get(), 223704706495545344);
/// assert!(!format!("{credentials:?}").contains("3d89bb"));
/// # Ok::<(), rda_http::webhook::InvalidWebhookUrl>(())
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct WebhookCredentials {
    id: WebhookId,
    token: Secret<String>,
}

impl WebhookCredentials {
    /// Credentials from a webhook's `id` and `token`, as found in the
    /// [`Webhook`] object Discord returns when
    /// the webhook is created.
    pub fn new(id: WebhookId, token: impl Into<String>) -> Self {
        Self {
            id,
            token: Secret::new(token.into()),
        }
    }

    // discord: developers/resources/webhook.mdx, "Execute Webhook": the
    // route is /webhooks/{webhook.id}/{webhook.token} under the API base URL
    // (developers/reference.mdx, "Base URL", with an optional version).
    /// Reads the ID and token from a webhook URL, as Discord shows it in the
    /// webhook's settings: `https://discord.com/api/webhooks/{id}/{token}`.
    ///
    /// Also accepted: the `discordapp.com` host, the `canary.` and `ptb.`
    /// subdomains, a version segment (`/api/v10/webhooks/...`), a trailing
    /// slash, an upper-case scheme or host, and surrounding whitespace.
    /// Requests always go to the client's own base URL, never to the host in
    /// the URL.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidWebhookUrl`] when the text is not such a URL: another
    /// host or scheme, a missing or non-numeric ID, a missing token, or
    /// anything after the token, including a query string (set options such
    /// as the thread on the request instead). The error never contains the
    /// URL, so it is safe to log.
    pub fn from_url(url: &str) -> Result<Self, InvalidWebhookUrl> {
        let invalid = |reason| Err(InvalidWebhookUrl { reason });
        let url = url.trim();
        let Some(rest) = ["https://", "http://"].iter().find_map(|scheme| {
            url.get(..scheme.len())
                .filter(|start| start.eq_ignore_ascii_case(scheme))
                .map(|_| &url[scheme.len()..])
        }) else {
            return invalid("it does not start with `https://`");
        };
        if rest.contains(['?', '#']) {
            return invalid("it has a query string or fragment; remove it");
        }
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = host.to_ascii_lowercase();
        let domain = ["canary.", "ptb."]
            .iter()
            .find_map(|sub| host.strip_prefix(sub))
            .unwrap_or(&host);
        if domain != "discord.com" && domain != "discordapp.com" {
            return invalid("its host is not `discord.com`");
        }
        let path = path.strip_suffix('/').unwrap_or(path);
        let mut segments = path.split('/').peekable();
        if !segments
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("api"))
        {
            return invalid("its path does not start with `/api/webhooks/`");
        }
        let is_version = |s: &&str| {
            s.strip_prefix(['v', 'V'])
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        };
        segments.next_if(is_version);
        if segments.next() != Some("webhooks") {
            return invalid("its path does not start with `/api/webhooks/`");
        }
        let id = segments
            .next()
            .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse().ok())
            .and_then(WebhookId::new);
        let Some(id) = id else {
            return invalid("the webhook ID after `/webhooks/` is missing or not a number");
        };
        let Some(token) = segments.next().filter(|s| !s.is_empty()) else {
            return invalid("the token after the webhook ID is missing");
        };
        let token_char = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.');
        if !token.bytes().all(token_char) {
            return invalid("the token has characters a webhook token never has");
        }
        if segments.next().is_some() {
            return invalid("it has more path after the token; remove it");
        }
        Ok(Self::new(id, token))
    }

    /// The webhook's ID.
    pub fn id(&self) -> WebhookId {
        self.id
    }

    /// The token, in clear. It is a permanent secret that lets anyone post
    /// as the webhook: use it only to store the credentials somewhere safe,
    /// never in logs.
    pub fn expose_token(&self) -> &str {
        self.token.expose_secret()
    }
}

impl FromStr for WebhookCredentials {
    type Err = InvalidWebhookUrl;

    /// Same as [`WebhookCredentials::from_url`].
    fn from_str(url: &str) -> Result<Self, Self::Err> {
        Self::from_url(url)
    }
}

/// The credentials of a webhook the bot has just made, or fetched.
///
/// # Errors
///
/// [`WebhookWithoutToken`] when Discord left the token out.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, created: rda_model::webhook::GuildIncomingWebhook)
/// # -> Result<(), Box<dyn std::error::Error>> {
/// use rda_http::webhook::{WebhookCredentials, WebhookHttp};
///
/// let credentials = WebhookCredentials::try_from(&created)?;
/// let webhook = WebhookHttp::with_http(&http, credentials);
/// webhook.send("Hello!").await?;
/// # Ok(()) }
/// ```
// discord: developers/resources/webhook.mdx, "Webhook Structure": `token` is
// "returned for Incoming Webhooks".
impl TryFrom<&GuildIncomingWebhook> for WebhookCredentials {
    type Error = WebhookWithoutToken;

    fn try_from(webhook: &GuildIncomingWebhook) -> Result<Self, Self::Error> {
        match webhook.token.as_deref() {
            Some(token) if !token.is_empty() => Ok(Self::new(webhook.id, token)),
            _ => Err(WebhookWithoutToken(())),
        }
    }
}

/// The credentials of a fetched webhook of any kind. Only an incoming webhook
/// has a token.
///
/// # Errors
///
/// [`WebhookWithoutToken`] for a webhook of another kind, or when Discord left
/// the token out.
impl TryFrom<&Webhook> for WebhookCredentials {
    type Error = WebhookWithoutToken;

    fn try_from(webhook: &Webhook) -> Result<Self, Self::Error> {
        match webhook {
            Webhook::GuildIncoming(webhook) => Self::try_from(webhook),
            _ => Err(WebhookWithoutToken(())),
        }
    }
}

impl fmt::Debug for WebhookCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookCredentials")
            .field("id", &self.id)
            .field("token", &self.token)
            .finish()
    }
}

/// A text was not a webhook URL; returned by
/// [`WebhookCredentials::from_url`] and [`WebhookHttp::from_url`].
///
/// It says what is wrong but never repeats the URL, which holds the token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidWebhookUrl {
    reason: &'static str,
}

impl InvalidWebhookUrl {
    /// What is wrong with the URL, such as "the token after the webhook ID
    /// is missing".
    pub fn reason(&self) -> &'static str {
        self.reason
    }
}

impl fmt::Display for InvalidWebhookUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid webhook URL: {}; copy the URL from the webhook's settings in Discord \
             (https://discord.com/api/webhooks/<id>/<token>)",
            self.reason
        )
    }
}

impl std::error::Error for InvalidWebhookUrl {}

/// A webhook came from Discord without its token, so nothing can be sent
/// through it; returned when a webhook is turned into [`WebhookCredentials`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WebhookWithoutToken(());

impl fmt::Display for WebhookWithoutToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "Discord sent no token with this webhook, so the bot cannot post through it; \
             create a webhook of the bot's own in the channel (`create_webhook`) and use that",
        )
    }
}

impl std::error::Error for WebhookWithoutToken {}

/// Builds a [`WebhookHttp`] with its own connection pool and rate limiter;
/// from [`WebhookHttp::builder`] or [`WebhookHttp::from_url`].
#[must_use = "call `build` to create the client"]
pub struct WebhookHttpBuilder {
    http: HttpBuilder,
    credentials: WebhookCredentials,
}

impl WebhookHttpBuilder {
    crate::client::http_settings!();

    /// Creates the client and starts its rate limiter on `runtime`.
    ///
    /// Returns the client and the rate limiter task's handle.
    ///
    /// # Errors
    ///
    /// Fails when the default transport cannot be created (TLS
    /// initialization) or the user agent suffix is not a valid header value.
    pub fn build(
        self,
        runtime: &dyn Runtime,
        clock: Arc<dyn Clock>,
    ) -> Result<(WebhookHttp, TaskHandle), TransportError> {
        let (http, task) = self.http.build(runtime, clock)?;
        Ok((WebhookHttp::with_http(&http, self.credentials), task))
    }

    /// Creates the client on the default runtime and clock, as
    /// [`HttpBuilder::build_default`] does for [`Http`]: the rate limiter
    /// runs as a background task on the current tokio runtime (on
    /// `wasm32`, the JavaScript event loop) until the client and all of
    /// its clones are dropped.
    ///
    /// # Errors
    ///
    /// As for [`build`](Self::build): the default transport cannot be
    /// created (TLS initialization) or the user agent suffix is not a
    /// valid header value.
    ///
    /// # Panics
    ///
    /// On native targets, when called outside a tokio runtime: the rate
    /// limiter task is spawned on the current one.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_http::webhook::WebhookHttp;
    ///
    /// let webhook = WebhookHttp::from_url(&std::env::var("WEBHOOK_URL")?)?
    ///     .user_agent_suffix("deploy-script/1.0")
    ///     .build_default()?;
    /// webhook.send("Deploy finished").await?;
    /// # Ok(()) }
    /// ```
    #[cfg(any(not(target_arch = "wasm32"), feature = "fetch"))]
    #[cfg_attr(docsrs, doc(cfg(any(not(target_arch = "wasm32"), feature = "fetch"))))]
    pub fn build_default(self) -> Result<WebhookHttp, TransportError> {
        let http = self.http.build_default()?;
        Ok(WebhookHttp::with_http(&http, self.credentials))
    }
}

/// A client for one webhook: sends, edits, reads and deletes its messages
/// with the webhook's token, without a bot token.
///
/// Create one from the webhook's URL with [`new`](Self::new) (default
/// settings, on the current tokio runtime) or [`from_url`](Self::from_url)
/// (to change a setting first), or from its ID and token with
/// [`builder`](Self::builder). A bot that already
/// has an [`Http`] client can share its connection pool and rate limiter
/// with [`with_http`](Self::with_http) instead; the bot token is still not
/// sent with webhook requests.
///
/// Cloning is cheap and shares everything.
///
/// - No `Authorization` header is sent: the token in the request path is
///   the credential. Requests do not count against a bot's global rate
///   limit; the webhook's own rate limits are tracked per webhook and token.
/// - Rate limits, retries and the invalid-request brakes work as for
///   [`Http`].
/// - Discord asks clients to stop using a webhook once it answers that the
///   webhook is unknown (deleted) or the token invalid, since repeated tries
///   get the IP restricted. After such an answer every further request fails
///   with [`HttpError::WebhookGone`] without being sent; see
///   [`is_gone`](Self::is_gone).
///
/// # Examples
///
/// ```no_run
/// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
/// use rda_http::builders::Reply;
/// use rda_http::webhook::WebhookHttp;
///
/// let webhook = WebhookHttp::new(&std::env::var("WEBHOOK_URL")?)?;
///
/// // Fire and forget: Discord answers without the message.
/// webhook.send("Build #42 passed").username("CI").await?;
///
/// // Wait for the message to keep its ID, then edit it.
/// let message = webhook.send("Deploying...").wait().await?;
/// webhook.edit(message.id, Reply::new().content("Deployed.")).await?;
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct WebhookHttp {
    http: Http,
    credentials: Arc<WebhookCredentials>,
    /// Set once Discord said the webhook or its token is gone.
    gone: Arc<AtomicBool>,
}

impl WebhookHttp {
    /// A client for the webhook whose URL is `url`, with the default
    /// settings, on the default runtime and clock: the one-line way to post
    /// through a webhook from a script, a CI job or a server, as
    /// [`Http::new`] is for a bot token. See
    /// [`WebhookCredentials::from_url`] for the accepted URL forms.
    ///
    /// The client's rate limiter runs as a background task on the current
    /// tokio runtime (on `wasm32`, the JavaScript event loop) until the
    /// client and all of its clones are dropped. Use
    /// [`from_url`](Self::from_url) to change a setting (base URL,
    /// transport, user agent) or to run the rate limiter on a runtime of
    /// your own; [`WebhookHttpBuilder::build_default`] returns the
    /// transport error instead of panicking.
    ///
    /// # Errors
    ///
    /// [`InvalidWebhookUrl`] when `url` is not a webhook URL. The error
    /// never contains the URL, so it is safe to log.
    ///
    /// # Panics
    ///
    /// On native targets, when called outside a tokio runtime. Also when
    /// the HTTP transport cannot be created, which only happens when the
    /// TLS backend fails to initialize (for example no usable root
    /// certificates).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// use rda_http::webhook::WebhookHttp;
    ///
    /// let webhook = WebhookHttp::new(&std::env::var("WEBHOOK_URL")?)?;
    /// webhook.send("Build #42 passed").username("CI").await?;
    /// # Ok(()) }
    /// ```
    #[cfg(any(not(target_arch = "wasm32"), feature = "fetch"))]
    #[cfg_attr(docsrs, doc(cfg(any(not(target_arch = "wasm32"), feature = "fetch"))))]
    pub fn new(url: &str) -> Result<Self, InvalidWebhookUrl> {
        match Self::from_url(url)?.build_default() {
            Ok(webhook) => Ok(webhook),
            Err(error) => panic!(
                "the webhook client could not be created ({error}); use \
                 `WebhookHttp::from_url(url)?.build_default()` to handle the error"
            ),
        }
    }

    /// Starts building a client with its own connection pool and rate
    /// limiter for the webhook `credentials`.
    pub fn builder(credentials: WebhookCredentials) -> WebhookHttpBuilder {
        WebhookHttpBuilder {
            http: Http::builder_with(None),
            credentials,
        }
    }

    /// Starts building a client for the webhook whose URL is `url`; see
    /// [`WebhookCredentials::from_url`] for the accepted forms.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidWebhookUrl`] when `url` is not a webhook URL.
    pub fn from_url(url: &str) -> Result<WebhookHttpBuilder, InvalidWebhookUrl> {
        WebhookCredentials::from_url(url).map(Self::builder)
    }

    /// A client for the webhook `credentials` that sends through `http`,
    /// sharing its connection pool, rate limiter and invalid-request
    /// counter. The bot token of `http` is not sent with webhook requests.
    pub fn with_http(http: &Http, credentials: WebhookCredentials) -> Self {
        Self {
            http: http.clone(),
            credentials: Arc::new(credentials),
            gone: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The webhook's ID.
    pub fn id(&self) -> WebhookId {
        self.credentials.id
    }

    /// Whether Discord answered that the webhook was deleted (error 10015)
    /// or its token is invalid (error 50027). Once it did, every request
    /// fails with [`HttpError::WebhookGone`] without being sent; create a
    /// new webhook and a new client for it.
    pub fn is_gone(&self) -> bool {
        self.gone.load(Ordering::Relaxed)
    }

    /// `POST /webhooks/{webhook_id}/{webhook_token}`: sends `message` as the
    /// webhook. Set the name and avatar it posts with, the thread and other
    /// options on the returned request, then await it.
    ///
    /// Without [`wait`](SendWebhookMessage::wait), Discord answers before
    /// the message is saved and the request returns nothing, unless the
    /// message has files: Discord saves those first. The message
    /// can carry content, embeds, components, files and allowed mentions; as
    /// with any [`Reply`], it pings nobody unless allowed. A message with
    /// components asks Discord to keep them (`with_components`); a webhook
    /// not owned by an application can only send non-interactive ones.
    /// Webhook messages cannot be ephemeral, so that flag is dropped.
    ///
    /// # Errors
    ///
    /// Awaiting it fails before anything is sent for a message Discord would
    /// refuse, such as one that is empty or too long, a voice message, or
    /// one of stickers alone, which webhooks cannot send
    /// ([`HttpError::InvalidBody`]), and with [`HttpError::WebhookGone`] when
    /// the webhook was deleted.
    pub fn send(&self, message: impl Into<Reply>) -> SendWebhookMessage<'_, ()> {
        SendWebhookMessage {
            webhook: self,
            reply: message.into(),
            username: None,
            avatar_url: None,
            thread: None,
            thread_name: None,
            applied_tags: Vec::new(),
            wait: false,
            max_wait: None,
            priority: None,
            output: PhantomData,
        }
    }

    /// `GET /webhooks/{webhook_id}/{webhook_token}/messages/{message_id}`:
    /// a message this webhook sent. For a message in a thread, also call
    /// [`thread`](WebhookMessageRequest::thread).
    ///
    /// # Errors
    ///
    /// Awaiting it fails when the message does not exist or another webhook
    /// sent it, and with [`HttpError::WebhookGone`] when the webhook was
    /// deleted.
    pub fn get_message(&self, message: MessageId) -> WebhookMessageRequest<'_, Message> {
        let route = self.message_route(Method::Get, message);
        WebhookMessageRequest::new(self, Ok(Request::new(&self.http, route)))
    }

    /// `PATCH /webhooks/{webhook_id}/{webhook_token}/messages/{message_id}`:
    /// edits a message this webhook sent and returns it.
    ///
    /// Only what `message` sets changes; files in it replace the
    /// message's attachments. Use [`Reply::clear_embeds`] and
    /// [`Reply::clear_components`] to remove those. A poll cannot be added
    /// to a sent message, so a reply with one fails before sending. For a
    /// message in a thread, also call
    /// [`thread`](WebhookMessageRequest::thread).
    ///
    /// # Errors
    ///
    /// Awaiting it fails before anything is sent for an edit Discord would
    /// refuse ([`HttpError::InvalidBody`]); otherwise as
    /// [`get_message`](Self::get_message).
    pub fn edit(
        &self,
        message: MessageId,
        edit: impl Into<Reply>,
    ) -> WebhookMessageRequest<'_, Message> {
        let route = self.message_route(Method::Patch, message);
        let mut reply = edit.into();
        let request = reply
            .validate_edit_for(&self.http)
            .map_err(|error| invalid_message(&route, error))
            .map(|()| {
                let files = reply.take_files();
                let components = reply.has_components();
                let body = UpdateWebhookMessageRequest::from(reply);
                let request = Request::new(&self.http, route).json(&body).files(&files);
                if components {
                    request.query("with_components", true)
                } else {
                    request
                }
            });
        WebhookMessageRequest::new(self, request)
    }

    /// `DELETE /webhooks/{webhook_id}/{webhook_token}/messages/{message_id}`:
    /// deletes a message this webhook sent. For a message in a thread, also
    /// call [`thread`](WebhookMessageRequest::thread).
    ///
    /// # Errors
    ///
    /// As [`get_message`](Self::get_message).
    pub fn delete(&self, message: MessageId) -> WebhookMessageRequest<'_, ()> {
        let route = self.message_route(Method::Delete, message);
        WebhookMessageRequest::new(self, Ok(Request::new(&self.http, route)))
    }

    /// `GET /webhooks/{webhook_id}/{webhook_token}`: the webhook itself, with
    /// its name, avatar, channel and server.
    ///
    /// The token is enough for it, so a script can check at the start that
    /// its webhook still exists and where it posts. Discord leaves out who
    /// made the webhook.
    ///
    /// # Errors
    ///
    /// Awaiting it fails when the webhook was deleted or the token is
    /// wrong; the client then counts as [gone](Self::is_gone).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(webhook: rda_http::webhook::WebhookHttp) -> Result<(), rda_http::error::HttpError> {
    /// use rda_model::webhook::Webhook;
    ///
    /// if let Webhook::GuildIncoming(info) = webhook.fetch_webhook().await? {
    ///     println!("posts in channel {:?} as {:?}", info.channel_id, info.name);
    /// }
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/webhook.mdx, "Get Webhook with Token"
    pub fn fetch_webhook(&self) -> WebhookRequest<'_, Webhook> {
        WebhookRequest::new(self, self.own_request(Method::Get))
    }

    /// `PATCH /webhooks/{webhook_id}/{webhook_token}`: changes the name or
    /// the avatar the webhook posts with by default, and returns the
    /// webhook. Messages it already sent keep theirs. For one message only,
    /// use [`username`](SendWebhookMessage::username) and
    /// [`avatar_url`](SendWebhookMessage::avatar_url) instead.
    ///
    /// The channel cannot be changed with the token; a bot with the Manage
    /// Webhooks permission can do that.
    ///
    /// # Errors
    ///
    /// Awaiting it fails when Discord refuses the name (1 to 80 characters,
    /// without `clyde` or `discord`) or the avatar, and when the webhook is
    /// [gone](Self::is_gone).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(webhook: rda_http::webhook::WebhookHttp) -> Result<(), rda_http::error::HttpError> {
    /// use rda_http::api::UpdateWebhookByTokenRequest;
    ///
    /// let change = UpdateWebhookByTokenRequest::new().name("Build status");
    /// webhook.edit_webhook(change).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/webhook.mdx, "Modify Webhook with Token"
    pub fn edit_webhook(&self, change: UpdateWebhookByTokenRequest) -> WebhookRequest<'_, Webhook> {
        WebhookRequest::new(self, self.own_request(Method::Patch).json(&change))
    }

    /// `DELETE /webhooks/{webhook_id}/{webhook_token}`: deletes the webhook
    /// itself, for good. Its messages stay. To delete one of its messages,
    /// use [`delete`](Self::delete).
    ///
    /// Afterwards the client and its clones count as
    /// [gone](Self::is_gone): every further request fails with
    /// [`HttpError::WebhookGone`] without being sent.
    ///
    /// # Errors
    ///
    /// Awaiting it fails when Discord refuses the request, also for a
    /// webhook that was already deleted.
    // discord: developers/resources/webhook.mdx, "Delete Webhook with Token"
    pub fn delete_webhook(&self) -> WebhookRequest<'_, ()> {
        WebhookRequest {
            deletes: true,
            ..WebhookRequest::new(self, self.own_request(Method::Delete))
        }
    }

    /// A request on the webhook itself.
    fn own_request<T>(&self, method: Method) -> Request<'_, T> {
        let route = self.route(method, "/webhooks/{webhook_id}/{webhook_token}", "");
        Request::new(&self.http, route)
    }

    /// The route of `template`, whose real path is the webhook's path
    /// followed by `rest`.
    fn route(&self, method: Method, template: &'static str, rest: &str) -> Route {
        let (id, token) = (self.credentials.id.get(), self.credentials.expose_token());
        let path = join(&[&"/webhooks/", &id, &"/", &segment(token), &rest]);
        Route::new(
            method,
            template,
            Major::webhook(id, Some(token)),
            RouteKind::Webhook,
            path,
        )
    }

    fn message_route(&self, method: Method, message: MessageId) -> Route {
        let rest = join(&[&"/messages/", &message.get()]);
        self.route(
            method,
            "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}",
            &rest,
        )
    }

    /// Sends `request` unless the webhook is known to be gone, and notes
    /// when Discord says it is.
    fn run<'a, T: FromResponse + MaybeSend + 'a>(
        &'a self,
        request: Result<Request<'a, T>, HttpError>,
    ) -> BoxFuture<'a, Result<T, HttpError>> {
        Box::pin(async move {
            let request = request?;
            if self.is_gone() {
                return Err(HttpError::WebhookGone {
                    route: request.route().to_string(),
                });
            }
            let result = request.await;
            // discord: topics/opcodes-and-status-codes.mdx (10015 Unknown
            // webhook, 50027 Invalid webhook token); topics/rate-limits.mdx:
            // do not use a webhook again after a 404.
            if let Err(error) = &result
                && matches!(
                    error.code(),
                    Some(
                        crate::error::codes::UNKNOWN_WEBHOOK
                            | crate::error::codes::INVALID_WEBHOOK_TOKEN
                    )
                )
                && !self.gone.swap(true, Ordering::Relaxed)
            {
                tracing::warn!(
                    webhook = self.id().get(),
                    "the webhook was deleted or its token is invalid; it is no longer used"
                );
            }
            result
        })
    }
}

impl fmt::Debug for WebhookHttp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookHttp")
            .field("id", &self.credentials.id)
            .field("gone", &self.is_gone())
            .finish_non_exhaustive()
    }
}

fn invalid_body(route: &Route, message: String) -> HttpError {
    HttpError::InvalidBody {
        route: route.to_string(),
        message,
        source: None,
    }
}

fn invalid_message(route: &Route, error: ValidationError) -> HttpError {
    HttpError::InvalidBody {
        route: route.to_string(),
        message: error.to_string(),
        source: Some(error.into()),
    }
}

/// A message to send through a webhook, sent when awaited; from
/// [`WebhookHttp::send`].
///
/// Awaiting it returns `()`, or the sent [`Message`] after
/// [`wait`](Self::wait).
#[must_use = "a request does nothing until it is awaited"]
pub struct SendWebhookMessage<'a, T> {
    webhook: &'a WebhookHttp,
    reply: Reply,
    username: Option<Str>,
    avatar_url: Option<Str>,
    thread: Option<ChannelId>,
    thread_name: Option<Str>,
    applied_tags: Vec<TagId>,
    wait: bool,
    max_wait: Option<Duration>,
    priority: Option<Priority>,
    output: PhantomData<fn() -> T>,
}

impl<'a> SendWebhookMessage<'a, ()> {
    /// Waits until Discord has saved the message and returns it (the `wait`
    /// query parameter). Without it a message that fails to save after
    /// Discord answered returns no error; only for a message with files
    /// Discord always waits.
    pub fn wait(self) -> SendWebhookMessage<'a, Message> {
        SendWebhookMessage {
            webhook: self.webhook,
            reply: self.reply,
            username: self.username,
            avatar_url: self.avatar_url,
            thread: self.thread,
            thread_name: self.thread_name,
            applied_tags: self.applied_tags,
            wait: true,
            max_wait: self.max_wait,
            priority: self.priority,
            output: PhantomData,
        }
    }
}

impl<'a, T> SendWebhookMessage<'a, T> {
    /// Posts under `username` instead of the webhook's name, for this
    /// message only. 1 to 80 characters.
    pub fn username(mut self, username: impl Into<Str>) -> Self {
        self.username = Some(username.into());
        self
    }

    /// Posts with the image at `url` as the avatar instead of the webhook's,
    /// for this message only.
    pub fn avatar_url(mut self, url: impl Into<Str>) -> Self {
        self.avatar_url = Some(url.into());
        self
    }

    /// Sends the message in `thread`, a thread in the webhook's channel; an
    /// archived thread is unarchived. In a forum or media channel, give
    /// either this or [`thread_name`](Self::thread_name), not both:
    /// awaiting a message with both fails with
    /// [`HttpError::InvalidBody`] without sending it.
    pub fn thread(mut self, thread: ChannelId) -> Self {
        self.thread = Some(thread);
        self
    }

    /// Creates a thread named `name` (at most 100 characters) with the
    /// message as its first post. Only for a webhook in a forum or media
    /// channel, and not together with [`thread`](Self::thread) (awaiting
    /// fails with [`HttpError::InvalidBody`] without sending).
    pub fn thread_name(mut self, name: impl Into<Str>) -> Self {
        self.thread_name = Some(name.into());
        self
    }

    /// The forum tags to apply to the thread created with
    /// [`thread_name`](Self::thread_name), at most five.
    pub fn applied_tags(mut self, tags: impl IntoIterator<Item = TagId>) -> Self {
        self.applied_tags = tags.into_iter().collect();
        self
    }

    /// How long to wait for the rate limit before failing with
    /// [`HttpError::RateLimited`]; see
    /// [`Request::max_wait`](crate::request::Request::max_wait).
    pub fn max_wait(mut self, max_wait: Duration) -> Self {
        self.max_wait = Some(max_wait);
        self
    }

    /// Sets the request's [`Priority`] ([`Priority::Realtime`] by default).
    pub fn priority(mut self, priority: Priority) -> Self {
        self.priority = Some(priority);
        self
    }

    /// What is wrong with the name, the thread's name or its tags.
    // discord: discord-api-spec openapi.json, `IncomingWebhookRequestPartial`:
    // `username` has 1 to 80 characters, `thread_name` at most 100 and
    // `applied_tags` at most 5 items.
    fn option_problem(&self) -> Option<String> {
        let limit = limits::WEBHOOK_USERNAME;
        if let Some(name) = &self.username {
            let chars = name.chars().count();
            if chars == 0 {
                let message = "the username is empty; leave `username` out to post under the \
                               webhook's own name";
                return Some(message.to_owned());
            }
            if chars > limit {
                return Some(format!(
                    "the username is longer than {limit} characters; shorten it"
                ));
            }
        }
        let limit = limits::CHANNEL_NAME;
        if let Some(name) = &self.thread_name
            && name.chars().count() > limit
        {
            return Some(format!(
                "the thread name is longer than {limit} characters; shorten it"
            ));
        }
        let (limit, tags) = (limits::POST_TAGS, self.applied_tags.len());
        (tags > limit).then(|| format!("the thread has {tags} tags; it can have at most {limit}"))
    }

    /// The request to send, or why the message cannot be sent.
    fn request(self) -> Result<Request<'a, T>, HttpError> {
        // `self.webhook` outlives `self`; copy it out before moving fields.
        let webhook = self.webhook;
        let route = webhook.route(Method::Post, "/webhooks/{webhook_id}/{webhook_token}", "");
        // discord: developers/resources/webhook.mdx, "Execute Webhook": a
        // message goes to the thread `thread_id` names, or creates the
        // thread `thread_name` names; the two ask for different things.
        if self.thread.is_some() && self.thread_name.is_some() {
            let message = "the message names both an existing thread (`thread`) and a thread \
                           to create (`thread_name`); give only one";
            return Err(invalid_body(&route, message.to_owned()));
        }
        if let Some(message) = self.option_problem() {
            return Err(invalid_body(&route, message));
        }
        let mut reply = self.reply;
        reply
            .validate_response_for(&webhook.http)
            .map_err(|error| invalid_message(&route, error))?;
        // discord: developers/resources/webhook.mdx, "Execute Webhook": of
        // the flags only `SUPPRESS_EMBEDS`, `SUPPRESS_NOTIFICATIONS` and
        // `IS_COMPONENTS_V2` can be set.
        if reply.is_voice_message() {
            let message = "a webhook cannot send a voice message; send it to the channel with a \
                           bot, or attach the recording as a file";
            return Err(invalid_body(&route, message.to_owned()));
        }
        let files = reply.take_files();
        let (flags, components) = (reply.effective_flags(), reply.has_components());
        let mut body = CreateWebhookMessageRequest::from(reply);
        if flags.contains(MessageFlags::EPHEMERAL) {
            body = body.flags(flags.difference(MessageFlags::EPHEMERAL));
        }
        if let Some(username) = self.username {
            body = body.username(username);
        }
        if let Some(url) = self.avatar_url {
            body = body.avatar_url(url);
        }
        if let Some(name) = self.thread_name {
            body = body.thread_name(name);
        }
        if !self.applied_tags.is_empty() {
            body = body.applied_tags(self.applied_tags);
        }
        let mut request = Request::new(&webhook.http, route).json(&body).files(&files);
        if self.wait {
            request = request.query("wait", true);
        }
        if let Some(thread) = self.thread {
            request = request.query("thread_id", thread.get());
        }
        if components {
            request = request.query("with_components", true);
        }
        if let Some(max_wait) = self.max_wait {
            request = request.max_wait(max_wait);
        }
        if let Some(priority) = self.priority {
            request = request.priority(priority);
        }
        Ok(request)
    }
}

impl<'a, T: FromResponse + MaybeSend + 'a> IntoFuture for SendWebhookMessage<'a, T> {
    type Output = Result<T, HttpError>;
    type IntoFuture = BoxFuture<'a, Result<T, HttpError>>;

    fn into_future(self) -> Self::IntoFuture {
        let webhook = self.webhook;
        webhook.run(self.request())
    }
}

impl<T> fmt::Debug for SendWebhookMessage<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendWebhookMessage")
            .field("webhook", &self.webhook.id())
            .field("wait", &self.wait)
            .field("thread", &self.thread)
            .finish_non_exhaustive()
    }
}

/// A request on one of a webhook's messages, sent when awaited; from
/// [`WebhookHttp::get_message`], [`edit`](WebhookHttp::edit) and
/// [`delete`](WebhookHttp::delete).
#[must_use = "a request does nothing until it is awaited"]
pub struct WebhookMessageRequest<'a, T> {
    webhook: &'a WebhookHttp,
    request: Result<Request<'a, T>, HttpError>,
}

impl<'a, T> WebhookMessageRequest<'a, T> {
    fn new(webhook: &'a WebhookHttp, request: Result<Request<'a, T>, HttpError>) -> Self {
        Self { webhook, request }
    }

    /// The message is in `thread`, a thread in the webhook's channel (the
    /// `thread_id` query parameter). Without it Discord looks in the
    /// channel itself.
    pub fn thread(mut self, thread: ChannelId) -> Self {
        self.request = self
            .request
            .map(|request| request.query("thread_id", thread.get()));
        self
    }

    /// How long to wait for the rate limit before failing with
    /// [`HttpError::RateLimited`]; see
    /// [`Request::max_wait`](crate::request::Request::max_wait).
    pub fn max_wait(mut self, max_wait: Duration) -> Self {
        self.request = self.request.map(|request| request.max_wait(max_wait));
        self
    }

    /// Sets the request's [`Priority`] ([`Priority::Realtime`] by default).
    pub fn priority(mut self, priority: Priority) -> Self {
        self.request = self.request.map(|request| request.priority(priority));
        self
    }
}

impl<'a, T: FromResponse + MaybeSend + 'a> IntoFuture for WebhookMessageRequest<'a, T> {
    type Output = Result<T, HttpError>;
    type IntoFuture = BoxFuture<'a, Result<T, HttpError>>;

    fn into_future(self) -> Self::IntoFuture {
        self.webhook.run(self.request)
    }
}

impl<T> fmt::Debug for WebhookMessageRequest<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let route = self.request.as_ref().ok().map(Request::route);
        f.debug_struct("WebhookMessageRequest")
            .field("webhook", &self.webhook.id())
            .field("route", &route)
            .finish_non_exhaustive()
    }
}

/// A request on the webhook itself rather than on a message, sent when
/// awaited; from [`WebhookHttp::fetch_webhook`],
/// [`edit_webhook`](WebhookHttp::edit_webhook) and
/// [`delete_webhook`](WebhookHttp::delete_webhook).
#[must_use = "a request does nothing until it is awaited"]
pub struct WebhookRequest<'a, T> {
    webhook: &'a WebhookHttp,
    request: Request<'a, T>,
    /// Whether the webhook is gone once this succeeds.
    deletes: bool,
}

impl<'a, T> WebhookRequest<'a, T> {
    fn new(webhook: &'a WebhookHttp, request: Request<'a, T>) -> Self {
        Self {
            webhook,
            request,
            deletes: false,
        }
    }

    /// How long to wait for the rate limit before failing with
    /// [`HttpError::RateLimited`]; see
    /// [`Request::max_wait`](crate::request::Request::max_wait).
    pub fn max_wait(mut self, max_wait: Duration) -> Self {
        self.request = self.request.max_wait(max_wait);
        self
    }

    /// Sets the request's [`Priority`] ([`Priority::Realtime`] by default).
    pub fn priority(mut self, priority: Priority) -> Self {
        self.request = self.request.priority(priority);
        self
    }
}

impl<'a, T: FromResponse + MaybeSend + 'a> IntoFuture for WebhookRequest<'a, T> {
    type Output = Result<T, HttpError>;
    type IntoFuture = BoxFuture<'a, Result<T, HttpError>>;

    fn into_future(self) -> Self::IntoFuture {
        let webhook = self.webhook;
        let deletes = self.deletes;
        let answer = webhook.run(Ok(self.request));
        Box::pin(async move {
            let answer = answer.await?;
            if deletes {
                webhook.gone.store(true, Ordering::Relaxed);
            }
            Ok(answer)
        })
    }
}

impl<T> fmt::Debug for WebhookRequest<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebhookRequest")
            .field("webhook", &self.webhook.id())
            .field("route", self.request.route())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "3d89bb7572e0fb30d8128367b3b1b44fecd1726de135cbe28a41f8b2f777c372ba2939e72279b94526ff5d1bd4358d65cf11";

    fn parse(url: &str) -> Result<(u64, String), &'static str> {
        WebhookCredentials::from_url(url)
            .map(|c| (c.id().get(), c.expose_token().to_owned()))
            .map_err(|error| error.reason())
    }

    #[test]
    fn accepted_url_forms() {
        let expected = Ok((223704706495545344, TOKEN.to_owned()));
        for url in [
            format!("https://discord.com/api/webhooks/223704706495545344/{TOKEN}"),
            format!("https://discordapp.com/api/webhooks/223704706495545344/{TOKEN}"),
            format!("https://canary.discord.com/api/webhooks/223704706495545344/{TOKEN}"),
            format!("https://ptb.discordapp.com/api/v10/webhooks/223704706495545344/{TOKEN}/"),
            format!("  HTTPS://Discord.COM/api/v9/webhooks/223704706495545344/{TOKEN}\n"),
            format!("http://discord.com/api/webhooks/223704706495545344/{TOKEN}"),
        ] {
            assert_eq!(parse(&url), expected, "{url}");
        }
    }

    #[test]
    fn rejected_urls_say_why_without_the_token() {
        for url in [
            "discord.com/api/webhooks/1/abc",
            "ftp://discord.com/api/webhooks/1/abc",
            "https://discord.com.evil.example/api/webhooks/1/abc",
            "https://evil.example/api/webhooks/1/abc",
            "https://discord.com/webhooks/1/abc",
            "https://discord.com/api/channels/1/abc",
            "https://discord.com/api/webhooks/",
            "https://discord.com/api/webhooks/0/abc",
            "https://discord.com/api/webhooks/+1/abc",
            "https://discord.com/api/webhooks/abc/abc",
            "https://discord.com/api/webhooks/1",
            "https://discord.com/api/webhooks/1/",
            "https://discord.com/api/webhooks/1/a%2Fb",
            "https://discord.com/api/webhooks/1/abc/github",
            "https://discord.com/api/webhooks/1/abc?wait=true",
            "https://discord.com/api/webhooks/1/abc#top",
            "",
        ] {
            let error = WebhookCredentials::from_url(url).unwrap_err();
            let text = error.to_string();
            assert!(text.starts_with("invalid webhook URL: "), "{url}: {text}");
            assert!(!text.contains("abc"), "{url}: {text}");
        }
    }

    #[tokio::test]
    async fn a_message_for_an_existing_and_a_new_thread_is_refused() {
        let http = Http::new(rda_model::secret::Token::new("abc.def").unwrap());
        let webhook = WebhookHttp::with_http(
            &http,
            WebhookCredentials::new(WebhookId::new(5).unwrap(), "t"),
        );
        let thread = ChannelId::new(7).unwrap();
        let both = webhook
            .send("hello")
            .thread(thread)
            .thread_name("Release notes");
        let Err(error) = both.request() else {
            panic!("both thread options were accepted");
        };
        assert!(matches!(error, HttpError::InvalidBody { .. }), "{error}");
        assert!(error.to_string().contains("thread_name"), "{error}");
        assert!(webhook.send("hello").thread(thread).request().is_ok());
        assert!(webhook.send("hello").thread_name("Notes").request().is_ok());
    }

    #[tokio::test]
    async fn messages_a_webhook_cannot_send_are_refused_with_a_reason() {
        use crate::builders::Embed;
        use crate::builders::embed::EmbedImage;
        use crate::builders::voice::VoiceMessage;
        use std::error::Error as _;

        let token = rda_model::secret::Token::new("abc.def").unwrap();
        let http = Http::builder(token)
            .strict_accessibility()
            .build_default()
            .unwrap();
        let credentials = WebhookCredentials::new(WebhookId::new(5).unwrap(), "t");
        let webhook = WebhookHttp::with_http(&http, credentials);
        let refused = |message: SendWebhookMessage<'_, ()>| match message.request() {
            Err(error @ HttpError::InvalidBody { .. }) => error,
            Err(error) => panic!("another error: {error}"),
            Ok(_) => panic!("the message was accepted"),
        };

        let error = refused(webhook.send("hi").username(""));
        assert!(error.to_string().contains("username is empty"), "{error}");
        let error = refused(webhook.send("hi").username("x".repeat(81)));
        assert!(error.to_string().contains("longer than 80"), "{error}");
        assert!(
            webhook
                .send("hi")
                .username("x".repeat(80))
                .request()
                .is_ok()
        );
        let error = refused(webhook.send("hi").thread_name("x".repeat(101)));
        assert!(error.to_string().contains("longer than 100"), "{error}");
        let tags = (1..=6).filter_map(TagId::new);
        let error = refused(webhook.send("hi").thread_name("Notes").applied_tags(tags));
        assert!(error.to_string().contains("6 tags"), "{error}");
        let recording = VoiceMessage::new(vec![0u8; 4], Duration::from_secs(1), vec![0u8; 10]);
        let error = refused(webhook.send(Reply::new().voice_message(recording)));
        assert!(error.to_string().contains("voice message"), "{error}");

        let sticker = rda_model::id::StickerId::new(5).unwrap();
        let error = refused(webhook.send(Reply::new().sticker(sticker)));
        assert!(error.to_string().contains("sticker_ids"), "{error}");
        let with_text = Reply::new().content("hi").sticker(sticker);
        assert!(webhook.send(with_text).request().is_ok());
        let theme = crate::api::CustomClientThemeShareRequest::new(
            58,
            [rda_model::color::Color::new(1)],
            0,
        );
        let error = refused(webhook.send(Reply::new().shared_client_theme(theme)));
        assert!(error.to_string().contains("shared_client_theme"), "{error}");

        // The strict accessibility check counts for webhooks too.
        let image = |image: EmbedImage| webhook.send(Reply::new().embed(Embed::new().image(image)));
        let map = EmbedImage::new("https://example.com/map.png");
        let error = refused(image(map.clone()));
        let source = error
            .source()
            .and_then(|e| e.downcast_ref::<ValidationError>());
        assert!(source.is_some_and(|e| e.accessibility.is_some()), "{error}");
        assert!(image(map.description("A map")).request().is_ok());
    }

    #[tokio::test]
    async fn strict_accessibility_counts_for_what_an_edit_sets() {
        use crate::builders::component::{Button, Component};

        let token = rda_model::secret::Token::new("abc.def").unwrap();
        let http = Http::builder(token)
            .strict_accessibility()
            .build_default()
            .unwrap();
        let credentials = WebhookCredentials::new(WebhookId::new(5).unwrap(), "t");
        let webhook = WebhookHttp::with_http(&http, credentials);
        let edit = |reply: Reply| webhook.edit(MessageId::new(9).unwrap(), reply).request;
        let buttons = |label: &str| Component::row([Button::primary(label.to_owned(), "like")]);

        assert!(edit(Reply::new().content("New text")).is_ok());
        assert!(edit(Reply::new().clear_components()).is_ok());
        assert!(edit(Reply::new().component(buttons("Like"))).is_ok());
        let Err(error) = edit(Reply::new().component(buttons("\u{1F44D}"))) else {
            panic!("a button with an emoji alone was accepted");
        };
        assert!(
            error.to_string().contains("components[0].components[0]"),
            "{error}"
        );
    }

    #[test]
    fn credentials_hide_the_token() {
        let credentials = WebhookCredentials::new(WebhookId::new(5).unwrap(), "very-secret");
        let debug = format!("{credentials:?}");
        assert!(
            debug.contains('5') && !debug.contains("very-secret"),
            "{debug}"
        );
        assert_eq!(credentials.expose_token(), "very-secret");
    }
}
