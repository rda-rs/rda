//! [`HttpError`]: why a REST request failed, and the named JSON error
//! [`codes`] Discord sends with it.

pub mod codes;

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rda_base::error::{Culprit, RetryClass};
use rda_model::application::OAuth2Scope;
use rda_model::raw::RawValue;

use crate::builders::ValidationError;
use crate::circuit::CircuitClass;
use crate::oauth::LinkedRolesError;
use crate::proxy::ProxyRefusal;
use crate::ratelimit::TooManyKind;
use crate::transport::{TransportError, TransportErrorKind};

/// The most field errors kept of one response.
const MAX_FIELD_ERRORS: usize = 100;
/// The most field errors written into the text of an [`HttpError`].
const SHOWN_FIELD_ERRORS: usize = 5;
/// The most characters of a field error's message written into a text.
const SHOWN_MESSAGE_CHARS: usize = 200;

/// The error body Discord sends with most 4xx responses.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DiscordError {
    /// Discord's JSON error code (for example 10003, "Unknown Channel"); 0
    /// when the body had none.
    pub code: u32,
    /// Discord's error message.
    pub message: String,
    /// Shared, so that the error stays cheap to clone.
    fields: Arc<Vec<FieldError>>,
}

impl DiscordError {
    /// The fields of the request that Discord refused, each with the reason:
    /// what is behind the message "Invalid Form Body" (code 50035). Empty
    /// when Discord named none; at most the first 100.
    ///
    /// The text of an [`HttpError`] holds the first few of them.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::error::DiscordError;
    ///
    /// let body = br#"{"code": 50035, "message": "Invalid Form Body", "errors": {
    ///     "embeds": {"0": {"title": {"_errors": [{
    ///         "code": "BASE_TYPE_MAX_LENGTH", "message": "Must be 256 or fewer in length."
    ///     }]}}}
    /// }}"#;
    /// let error = DiscordError::parse(body).unwrap();
    /// assert_eq!(error.fields()[0].path(), "embeds[0].title");
    /// assert_eq!(error.fields()[0].code(), "BASE_TYPE_MAX_LENGTH");
    /// ```
    pub fn fields(&self) -> &[FieldError] {
        &self.fields
    }

    /// Reads `code`, `message` and the [refused fields](Self::fields) from a
    /// JSON error body; `None` when the body is not such an object.
    // discord: discord-api-docs topics/opcodes-and-status-codes.mdx (JSON Error Codes)
    pub fn parse(body: &[u8]) -> Option<Self> {
        use rda_model::json::FromJson as _;

        let mut buffer = body.to_vec();
        let value = RawValue::from_json(&mut buffer).ok()?;
        let code = value
            .get("code")
            .and_then(RawValue::as_i64)
            .and_then(|code| u32::try_from(code).ok());
        let message = value
            .get("message")
            .and_then(RawValue::as_str)
            .map(str::to_owned);
        if code.is_none() && message.is_none() {
            return None;
        }
        let mut fields = Vec::new();
        if let Some(errors) = value.get("errors") {
            read_fields(errors, "", &mut fields);
        }
        Some(Self {
            code: code.unwrap_or(0),
            message: message.unwrap_or_default(),
            fields: Arc::new(fields),
        })
    }
}

/// Why Discord refused one field of a request, from
/// [`DiscordError::fields`].
///
/// Its text is `embeds[0].title[BASE_TYPE_MAX_LENGTH]: Must be 256 or fewer
/// in length.`
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldError {
    path: String,
    code: String,
    message: String,
    /// The command the path leads into, when a list of commands was refused.
    command: Option<String>,
}

impl FieldError {
    /// Where the field is in the JSON body, such as `embeds[0].title`. Empty
    /// when the error is about the request as a whole.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Discord's name for the error, such as `BASE_TYPE_MAX_LENGTH`; empty
    /// when it gave none. Discord has no complete list of them.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// Discord's sentence about the error, in English. It may quote the value
    /// that was sent.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.path)?;
        if !self.code.is_empty() {
            write!(f, "[{}]", self.code)?;
        }
        if !self.path.is_empty() || !self.code.is_empty() {
            f.write_str(": ")?;
        }
        // It may quote what a user typed: kept to one line and short.
        let mut chars = self.message.chars();
        for c in chars.by_ref().take(SHOWN_MESSAGE_CHARS) {
            fmt::Write::write_char(f, if c.is_control() { ' ' } else { c })?;
        }
        if chars.next().is_some() {
            f.write_str("...")?;
        }
        match &self.command {
            Some(command) => write!(f, " (command `{command}`)"),
            None => Ok(()),
        }
    }
}

/// Collects the errors below `value`, whose place in the request is `path`.
// discord: developers/reference.mdx (Error Messages): objects nested like the
// request, with array indexes as keys, and `_errors` lists where it is wrong.
fn read_fields(value: &RawValue, path: &str, fields: &mut Vec<FieldError>) {
    let RawValue::Object(entries) = value else {
        return;
    };
    for (key, value) in entries {
        if fields.len() >= MAX_FIELD_ERRORS {
            return;
        }
        if key == "_errors" {
            let RawValue::Array(errors) = value else {
                continue;
            };
            let left = MAX_FIELD_ERRORS - fields.len();
            fields.extend(errors.iter().take(left).map(|error| {
                let text = |key| error.get(key).and_then(RawValue::as_str);
                FieldError {
                    path: path.to_owned(),
                    code: text("code").unwrap_or_default().to_owned(),
                    message: text("message").unwrap_or_default().to_owned(),
                    command: None,
                }
            }));
        } else if key.parse::<usize>().is_ok() {
            read_fields(value, &format!("{path}[{key}]"), fields);
        } else if path.is_empty() {
            read_fields(value, key, fields);
        } else {
            read_fields(value, &format!("{path}.{key}"), fields);
        }
    }
}

/// Why a REST request failed.
///
/// Every variant names the route by its template only; tokens in the path
/// never reach an error. [`route`](Self::route) gives it without a `match`.
///
/// Cloning is cheap (bodies and transport errors are shared). When several
/// callers wait on one coalesced `GET`, each receives a clone of the same
/// error.
///
/// The [`Debug`] output never includes a raw response body, only its
/// length: a body can hold secrets (an OAuth2 token response, a webhook
/// object with its token), and errors end up in logs. Read the body
/// explicitly with [`HttpError::body`].
#[derive(Clone)]
#[non_exhaustive]
pub enum HttpError {
    /// The request would have waited longer than its `max_wait` for the rate
    /// limit, or kept hitting 429s.
    #[non_exhaustive]
    RateLimited {
        /// The route, as `METHOD /template`.
        route: String,
        /// When the request could go. For some limits that is much later
        /// than a request can wait, such as the next day.
        retry_after: Duration,
        /// Which kind of limit Discord's last answer was about. `None` when
        /// the request was not sent, because its wait was known already.
        kind: Option<TooManyKind>,
        /// What Discord said, when it named an
        /// [error code](crate::error::codes) for the limit, such as
        /// [`SLOWMODE_RATE_LIMIT`](codes::SLOWMODE_RATE_LIMIT) or
        /// [`MAX_DAILY_COMMAND_CREATES`](codes::MAX_DAILY_COMMAND_CREATES);
        /// [`code`](Self::code) gives it too. Most limits have none.
        error: Option<DiscordError>,
    },
    /// Cloudflare is blocking this IP after too many invalid requests; nothing
    /// but interaction responses should be sent until `retry_after` has passed.
    ///
    /// The client returns it for the refused request and then, until the
    /// block is over, for every request except interaction responses,
    /// without sending them; `retry_after` is then the time left.
    #[non_exhaustive]
    CloudflareBan {
        /// The route, as `METHOD /template`.
        route: String,
        /// How long the block lasts.
        retry_after: Duration,
    },
    /// The [circuit breaker](crate::circuit) guarding the request is open:
    /// so many requests of its group (or to its host) failed on Discord's
    /// side lately (`5xx`, timeouts) that the request was not sent, and is
    /// not retried. Try again after `retry_after`; the breaker closes once a
    /// probe request gets through.
    ///
    /// While the bot is gateway-only, a message send, edit or own reaction
    /// gets it only after waiting for the breakers up to its `max_wait`
    /// (at most 30 seconds), or at once when 1,000 such requests already
    /// wait; see the [circuit module](crate::circuit#gateway-only-mode).
    #[non_exhaustive]
    CircuitOpen {
        /// The route, as `METHOD /template`.
        route: String,
        /// The breaker that refused the request.
        class: CircuitClass,
        /// When the breaker lets a request through again (as a probe).
        retry_after: Duration,
    },
    /// The guild answered `403 Forbidden` ten times within a minute, so
    /// requests to it (except interaction responses) are paused for five
    /// minutes and this one was not sent: every 403 counts toward
    /// Discord's invalid request limit. Usually the bot lost a permission
    /// in that guild; fix it there, then retry after `retry_after`.
    #[non_exhaustive]
    GuildForbidden {
        /// The route, as `METHOD /template`.
        route: String,
        /// The paused guild.
        guild_id: rda_model::id::GuildId,
        /// When requests to the guild go out again.
        retry_after: Duration,
    },
    /// The rate limiter is not running (the client is shutting down).
    #[non_exhaustive]
    RateLimiterUnavailable {
        /// The route, as `METHOD /template`.
        route: String,
    },
    /// Discord rejected the bot token (a 401, confirmed by `GET /users/@me`).
    /// No further requests are sent; the bot must stop and get a valid token.
    #[non_exhaustive]
    Unauthorized {
        /// The route of the request that failed or was not sent, as
        /// `METHOD /template`. It says nothing about the cause: the token is
        /// wrong for every route.
        route: String,
    },
    /// So many requests failed with 401, 403 or 429 in the last ten minutes
    /// that only interaction responses are sent, to stay clear of a
    /// Cloudflare ban.
    #[non_exhaustive]
    InvalidRequestBrake {
        /// The route, as `METHOD /template`.
        route: String,
        /// Invalid requests in the last ten minutes.
        count: u32,
    },
    /// The request could not be exchanged with Discord.
    #[non_exhaustive]
    Transport {
        /// The route, as `METHOD /template`.
        route: String,
        /// The underlying failure.
        source: TransportError,
    },
    /// The request body could not be built, so nothing was sent.
    #[non_exhaustive]
    InvalidBody {
        /// The route, as `METHOD /template`.
        route: String,
        /// What was wrong with the body, and how to fix it.
        message: String,
        /// The broken limit, to read in code; `None` when the body was
        /// refused for another reason, which `message` gives.
        source: Option<InvalidBodySource>,
    },
    /// The request could not be built because of its path or headers (a
    /// [raw request](crate::client::Http::raw) on a malformed path, or a
    /// header the client sets itself), so nothing was sent.
    #[non_exhaustive]
    InvalidRequest {
        /// The route, as `METHOD /template`.
        route: String,
        /// What was wrong and how to fix it.
        message: String,
    },
    /// Discord's successful response did not match the expected model (a
    /// schema change or a bug); the raw body is kept.
    #[non_exhaustive]
    Json {
        /// The route, as `METHOD /template`.
        route: String,
        /// The parse error.
        source: rda_model::json::JsonError,
        /// The raw response body. It may hold secrets (an access token, a
        /// webhook token), so it is left out of the [`Debug`] output; see
        /// [`HttpError::body`].
        body: Bytes,
    },
    /// An OAuth2 token endpoint answered with a token type other than
    /// `Bearer` (compared ignoring case). The token was not used: only
    /// bearer tokens can be sent, and a client must not use a token type
    /// it does not know (RFC 6749, section 7.1). Discord always issues
    /// bearer tokens, so this means a proxy or a changed API.
    #[non_exhaustive]
    UnsupportedTokenType {
        /// The route, as `METHOD /template`.
        route: String,
        /// The `token_type` the response named.
        token_type: String,
    },
    /// The webhook was deleted or its token is invalid: Discord said so
    /// earlier (error 10015 or 50027), so the request was not sent. Discord
    /// restricts clients that keep using such a webhook. Create a new
    /// webhook and use its URL.
    #[non_exhaustive]
    WebhookGone {
        /// The route, as `METHOD /template`.
        route: String,
    },
    /// The request needs an OAuth2 scope the user's access token was not
    /// granted, so it was not sent (Discord would answer 401 or 403, which
    /// count as invalid requests). Ask the user to authorize the scope.
    #[non_exhaustive]
    MissingScope {
        /// The route, as `METHOD /template`.
        route: String,
        /// The missing scope, such as `role_connections.write`.
        scope: OAuth2Scope,
    },
    /// Discord rejected the user's access token (a 401): it expired or the
    /// user revoked the authorization. The
    /// [`OAuthHttp`](crate::oauth::OAuthHttp) client sends nothing more with
    /// it; refresh the token or have the user authorize again.
    #[non_exhaustive]
    Reauthorize {
        /// The route, as `METHOD /template`.
        route: String,
    },
    /// The REST proxy the client sends through refused the request itself
    /// (it never reached Discord). Says nothing about the bot token: the
    /// token check a `401` from Discord starts does not run.
    ///
    /// [`ProxyRefusal::Auth`] means the client's proxy secret or bot token
    /// is not configured on the proxy; [`ProxyRefusal::Route`] that the
    /// path is not a Discord API route the proxy knows;
    /// [`ProxyRefusal::Unavailable`] that the proxy cannot take requests
    /// now (it is shutting down, or is a standby).
    #[non_exhaustive]
    Proxy {
        /// The route, as `METHOD /template`.
        route: String,
        /// Why the proxy refused.
        refusal: ProxyRefusal,
        /// The HTTP status the proxy answered with.
        status: u16,
    },
    /// The client runs a [dry run](crate::dry_run::DryRun) and this
    /// request would change something on Discord, so it was not sent.
    #[non_exhaustive]
    DryRun {
        /// The route, as `METHOD /template`.
        route: String,
    },
    /// The condition given with
    /// [`Request::only_if`](crate::request::Request::only_if) said no when
    /// it was the request's turn, so it was not sent. This is what was
    /// asked for, not a failure: usually it is ignored.
    #[non_exhaustive]
    NotWanted {
        /// The route, as `METHOD /template`.
        route: String,
    },
    /// Discord answered with an error status.
    #[non_exhaustive]
    Status {
        /// The route, as `METHOD /template`.
        route: String,
        /// The HTTP status code.
        status: u16,
        /// Discord's error code and message, if the body had them.
        error: Option<DiscordError>,
        /// The raw response body. It may hold secrets, so it is left out of
        /// the [`Debug`] output; see [`HttpError::body`].
        body: Bytes,
    },
}

/// Which limit a request body broke, from
/// [`HttpError::InvalidBody`]: the error of the check that refused it.
///
/// [`Error::source`](std::error::Error::source) of the [`HttpError`] is the
/// error inside, so `downcast_ref::<ValidationError>()` works on it too.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum InvalidBodySource {
    /// A message or one of its components is over one of Discord's limits.
    Message(Box<ValidationError>),
    /// A role connection or its metadata is over one of Discord's limits.
    LinkedRoles(LinkedRolesError),
}

impl From<ValidationError> for InvalidBodySource {
    fn from(error: ValidationError) -> Self {
        Self::Message(Box::new(error))
    }
}

impl From<LinkedRolesError> for InvalidBodySource {
    fn from(error: LinkedRolesError) -> Self {
        Self::LinkedRoles(error)
    }
}

impl fmt::Display for InvalidBodySource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(error) => error.fmt(f),
            Self::LinkedRoles(error) => error.fmt(f),
        }
    }
}

/// Builders for errors whose variants cannot be written outside this
/// crate (they are `#[non_exhaustive]`), for tests of code that handles
/// them, in this workspace and elsewhere. Not part of the stable API.
#[doc(hidden)]
impl HttpError {
    #[doc(hidden)]
    pub fn __rate_limited(route: impl Into<String>, retry_after: Duration) -> Self {
        Self::RateLimited {
            route: route.into(),
            retry_after,
            kind: None,
            error: None,
        }
    }

    #[doc(hidden)]
    pub fn __invalid_request_brake(route: impl Into<String>, count: u32) -> Self {
        Self::InvalidRequestBrake {
            route: route.into(),
            count,
        }
    }

    #[doc(hidden)]
    pub fn __unauthorized(route: impl Into<String>) -> Self {
        Self::Unauthorized {
            route: route.into(),
        }
    }

    #[doc(hidden)]
    pub fn __status(
        route: impl Into<String>,
        status: u16,
        error: Option<DiscordError>,
        body: Bytes,
    ) -> Self {
        Self::Status {
            route: route.into(),
            status,
            error,
            body,
        }
    }
}

impl HttpError {
    /// The route of the failed request, as `METHOD /template`, such as
    /// `POST /channels/{channel_id}/messages`: for logs and metrics. IDs and
    /// tokens are not part of it.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::error::HttpError;
    ///
    /// fn is_a_message(error: &HttpError) -> bool {
    ///     error.route() == "POST /channels/{channel_id}/messages"
    /// }
    /// # let error = HttpError::__status("GET /gateway", 500, None, Default::default());
    /// # assert!(!is_a_message(&error));
    /// ```
    pub fn route(&self) -> &str {
        match self {
            Self::RateLimited { route, .. }
            | Self::CloudflareBan { route, .. }
            | Self::CircuitOpen { route, .. }
            | Self::GuildForbidden { route, .. }
            | Self::RateLimiterUnavailable { route }
            | Self::Unauthorized { route }
            | Self::InvalidRequestBrake { route, .. }
            | Self::Transport { route, .. }
            | Self::InvalidBody { route, .. }
            | Self::InvalidRequest { route, .. }
            | Self::Json { route, .. }
            | Self::UnsupportedTokenType { route, .. }
            | Self::WebhookGone { route }
            | Self::MissingScope { route, .. }
            | Self::Reauthorize { route }
            | Self::Proxy { route, .. }
            | Self::DryRun { route }
            | Self::NotWanted { route }
            | Self::Status { route, .. } => route,
        }
    }

    /// The HTTP status of a [`Status`](Self::Status) error.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// Discord's JSON error code, for an answer with a JSON error body, also
    /// one that names the [limit](Self::RateLimited) a request hit.
    ///
    /// `Some(0)` is Discord's general error, which says no more than the
    /// [status](Self::status); a body that names no code reads the same.
    pub fn code(&self) -> Option<u32> {
        match self {
            Self::Status {
                error: Some(error), ..
            }
            | Self::RateLimited {
                error: Some(error), ..
            } => Some(error.code),
            _ => None,
        }
    }

    /// The raw response body of a [`Status`](Self::Status) or
    /// [`Json`](Self::Json) error; `None` for the other variants, which
    /// carry no body.
    ///
    /// The body is exactly what Discord sent and **may contain secrets**:
    /// the response to an OAuth2 token request holds the access and
    /// refresh tokens, and webhook objects hold the webhook token. That is
    /// why the [`Debug`] output shows only its length. Do not log the body
    /// unless you know which route it came from.
    pub fn body(&self) -> Option<&Bytes> {
        match self {
            Self::Status { body, .. } | Self::Json { body, .. } => Some(body),
            _ => None,
        }
    }

    /// Discord's answer to
    /// [`Api::search_guild_messages`](crate::client::Api::search_guild_messages) when the
    /// guild's search index is not built yet: when to try again. `None`
    /// for every other error.
    ///
    /// Discord sends it with a success status (202) in place of the
    /// results, so it arrives as [`HttpError::Json`]. The `rda` crate's
    /// `GuildIdExt::search_messages` waits and tries again by itself.
    // discord: developers/resources/message.mdx, "Search Guild Messages"
    // (202 with code 110000 and `retry_after`)
    pub fn search_index_not_ready(&self) -> Option<rda_model::message::SearchIndexNotReady> {
        use rda_model::json::FromJson as _;
        let Self::Json { body, .. } = self else {
            return None;
        };
        rda_model::message::SearchIndexNotReady::from_json(&mut body.to_vec())
            .ok()
            .filter(|answer| answer.code == 110_000)
    }
}

/// Shows a response body as its length only, for [`HttpError`]'s `Debug`.
struct RedactedBody(usize);

impl fmt::Debug for RedactedBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0)
    }
}

impl fmt::Debug for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RateLimited {
                route,
                retry_after,
                kind,
                error,
            } => f
                .debug_struct("RateLimited")
                .field("route", route)
                .field("retry_after", retry_after)
                .field("kind", kind)
                .field("error", error)
                .finish(),
            Self::CloudflareBan { route, retry_after } => f
                .debug_struct("CloudflareBan")
                .field("route", route)
                .field("retry_after", retry_after)
                .finish(),
            Self::CircuitOpen {
                route,
                class,
                retry_after,
            } => f
                .debug_struct("CircuitOpen")
                .field("route", route)
                .field("class", class)
                .field("retry_after", retry_after)
                .finish(),
            Self::GuildForbidden {
                route,
                guild_id,
                retry_after,
            } => f
                .debug_struct("GuildForbidden")
                .field("route", route)
                .field("guild_id", guild_id)
                .field("retry_after", retry_after)
                .finish(),
            Self::RateLimiterUnavailable { route } => f
                .debug_struct("RateLimiterUnavailable")
                .field("route", route)
                .finish(),
            Self::Unauthorized { route } => f
                .debug_struct("Unauthorized")
                .field("route", route)
                .finish(),
            Self::InvalidRequestBrake { route, count } => f
                .debug_struct("InvalidRequestBrake")
                .field("route", route)
                .field("count", count)
                .finish(),
            Self::Transport { route, source } => f
                .debug_struct("Transport")
                .field("route", route)
                .field("source", source)
                .finish(),
            Self::InvalidBody {
                route,
                message,
                source,
            } => f
                .debug_struct("InvalidBody")
                .field("route", route)
                .field("message", message)
                .field("source", source)
                .finish(),
            Self::InvalidRequest { route, message } => f
                .debug_struct("InvalidRequest")
                .field("route", route)
                .field("message", message)
                .finish(),
            Self::Json {
                route,
                source,
                body,
            } => f
                .debug_struct("Json")
                .field("route", route)
                .field("source", source)
                .field("body", &RedactedBody(body.len()))
                .finish(),
            Self::UnsupportedTokenType { route, token_type } => f
                .debug_struct("UnsupportedTokenType")
                .field("route", route)
                .field("token_type", token_type)
                .finish(),
            Self::WebhookGone { route } => {
                f.debug_struct("WebhookGone").field("route", route).finish()
            }
            Self::MissingScope { route, scope } => f
                .debug_struct("MissingScope")
                .field("route", route)
                .field("scope", scope)
                .finish(),
            Self::Reauthorize { route } => {
                f.debug_struct("Reauthorize").field("route", route).finish()
            }
            Self::Proxy {
                route,
                refusal,
                status,
            } => f
                .debug_struct("Proxy")
                .field("route", route)
                .field("refusal", refusal)
                .field("status", status)
                .finish(),
            Self::DryRun { route } => f.debug_struct("DryRun").field("route", route).finish(),
            Self::NotWanted { route } => f.debug_struct("NotWanted").field("route", route).finish(),
            Self::Status {
                route,
                status,
                error,
                body,
            } => f
                .debug_struct("Status")
                .field("route", route)
                .field("status", status)
                .field("error", error)
                .field("body", &RedactedBody(body.len()))
                .finish(),
        }
    }
}

impl HttpError {
    /// Whether, and when, the failed request may be sent again.
    ///
    /// - [`After`](RetryClass::After): a rate limit, Cloudflare block,
    ///   open circuit or paused guild says when (`retry_after`).
    /// - [`Backoff`](RetryClass::Backoff): the request was not sent and the
    ///   cause is passing (no connection, the invalid request brake, a
    ///   proxy that cannot take requests now, a `429` status).
    /// - [`OnlyIfIdempotent`](RetryClass::OnlyIfIdempotent): Discord may
    ///   have applied the request (a timeout, a broken exchange, a `5xx`
    ///   status), so repeating a message send could duplicate it.
    /// - [`Never`](RetryClass::Never): the request itself is wrong, or the
    ///   credentials are (`4xx` statuses, an invalid body, a rejected
    ///   token, a gone webhook, a dry run), or it is no longer wanted.
    ///
    /// The client already retries what it safely can; this is for callers
    /// that retry on their own, such as a job queue.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use rda_base::error::{Culprit, RetryClass};
    /// use rda_http::error::HttpError;
    ///
    /// /// How long a job queue waits before it runs a failed job again;
    /// /// `None` when another attempt cannot help.
    /// fn retry_in(error: &HttpError) -> Option<Duration> {
    ///     match error.retry_class() {
    ///         RetryClass::After(wait) => Some(wait),
    ///         RetryClass::Never => None,
    ///         _ => Some(Duration::from_secs(30)),
    ///     }
    /// }
    ///
    /// # let forbidden = HttpError::__status("GET /users/@me", 403, None, Default::default());
    /// // For example a request that a missing permission refused:
    /// assert_eq!(retry_in(&forbidden), None);
    /// assert_eq!(forbidden.retry_class(), RetryClass::Never);
    /// assert_eq!(forbidden.culprit(), Culprit::Permissions);
    /// ```
    pub fn retry_class(&self) -> RetryClass {
        match self {
            Self::RateLimited { retry_after, .. }
            | Self::CloudflareBan { retry_after, .. }
            | Self::CircuitOpen { retry_after, .. }
            | Self::GuildForbidden { retry_after, .. } => RetryClass::After(*retry_after),
            Self::InvalidRequestBrake { .. } => RetryClass::Backoff,
            Self::Transport { source, .. } => match source.kind() {
                TransportErrorKind::Connect => RetryClass::Backoff,
                TransportErrorKind::Timeout | TransportErrorKind::Other => {
                    RetryClass::OnlyIfIdempotent
                }
                TransportErrorKind::BodyTooLarge => RetryClass::Never,
            },
            Self::Proxy {
                refusal, status, ..
            } => match refusal {
                ProxyRefusal::Unavailable | ProxyRefusal::RateLimited | ProxyRefusal::Brake => {
                    RetryClass::Backoff
                }
                // 502: no connection to Discord was made; 504: the
                // exchange failed or timed out, maybe after Discord got it.
                ProxyRefusal::Upstream if *status == 502 => RetryClass::Backoff,
                ProxyRefusal::Upstream => RetryClass::OnlyIfIdempotent,
                ProxyRefusal::Auth | ProxyRefusal::Route => RetryClass::Never,
            },
            Self::Status { status: 429, .. } => RetryClass::Backoff,
            Self::Status { status, .. } if *status >= 500 => RetryClass::OnlyIfIdempotent,
            Self::RateLimiterUnavailable { .. }
            | Self::Unauthorized { .. }
            | Self::InvalidBody { .. }
            | Self::InvalidRequest { .. }
            | Self::Json { .. }
            | Self::UnsupportedTokenType { .. }
            | Self::WebhookGone { .. }
            | Self::MissingScope { .. }
            | Self::Reauthorize { .. }
            | Self::DryRun { .. }
            | Self::NotWanted { .. }
            | Self::Status { .. } => RetryClass::Never,
        }
    }

    /// Who is responsible for the failure, which decides how it is
    /// reported.
    ///
    /// - [`Discord`](Culprit::Discord): `5xx` statuses, an open circuit, a
    ///   response that does not match the model or names a token type
    ///   other than `Bearer`.
    /// - [`Network`](Culprit::Network): the exchange with Discord (or the
    ///   REST proxy's with Discord) failed.
    /// - [`Permissions`](Culprit::Permissions): `403` statuses, a paused
    ///   guild (repeated `403`s), a missing or revoked OAuth2 scope.
    /// - [`Config`](Culprit::Config): a rejected bot token, a gone webhook,
    ///   a refusal by the REST proxy's setup, a dry run.
    /// - [`Infra`](Culprit::Infra): a REST proxy that cannot take requests.
    /// - [`Developer`](Culprit::Developer): everything else the bot's own
    ///   requests caused: other `4xx` statuses, an invalid body, rate
    ///   limits and the blocks too many invalid requests bring.
    pub fn culprit(&self) -> Culprit {
        match self {
            Self::CircuitOpen { .. } | Self::Json { .. } | Self::UnsupportedTokenType { .. } => {
                Culprit::Discord
            }
            Self::Status { status, .. } if *status >= 500 => Culprit::Discord,
            Self::Status { status: 403, .. }
            | Self::GuildForbidden { .. }
            | Self::MissingScope { .. }
            | Self::Reauthorize { .. } => Culprit::Permissions,
            Self::Status { status: 401, .. }
            | Self::Unauthorized { .. }
            | Self::WebhookGone { .. }
            | Self::DryRun { .. } => Culprit::Config,
            Self::Transport { .. } => Culprit::Network,
            Self::Proxy { refusal, .. } => match refusal {
                ProxyRefusal::Auth | ProxyRefusal::Route => Culprit::Config,
                ProxyRefusal::Unavailable => Culprit::Infra,
                ProxyRefusal::Upstream => Culprit::Network,
                ProxyRefusal::RateLimited | ProxyRefusal::Brake => Culprit::Developer,
            },
            Self::RateLimited { .. }
            | Self::CloudflareBan { .. }
            | Self::InvalidRequestBrake { .. }
            | Self::RateLimiterUnavailable { .. }
            | Self::InvalidBody { .. }
            | Self::InvalidRequest { .. }
            | Self::NotWanted { .. }
            | Self::Status { .. } => Culprit::Developer,
        }
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RateLimited {
                route,
                retry_after,
                error: Some(error),
                ..
            } => write!(
                f,
                "{route} is rate limited for another {retry_after:?}: {} (code {}); retry later",
                error.message, error.code
            ),
            Self::RateLimited {
                route, retry_after, ..
            } => write!(
                f,
                "{route} is rate limited for another {retry_after:?}; retry later"
            ),
            Self::CloudflareBan { route, retry_after } => write!(
                f,
                "{route} failed: Cloudflare blocked this IP for {retry_after:?} after too many invalid requests \
                 (401, 403 or 429); fix the failing requests before sending more"
            ),
            Self::CircuitOpen {
                route,
                class,
                retry_after,
            } => write!(
                f,
                "{route} was not sent: requests of the `{class}` circuit keep failing on \
                 Discord's side (server errors or timeouts), so they are paused; retry after \
                 {retry_after:?}"
            ),
            Self::GuildForbidden {
                route,
                guild_id,
                retry_after,
            } => write!(
                f,
                "{route} was not sent: guild {guild_id} answered 403 Forbidden ten times within a \
                 minute, so requests to it are paused for another {retry_after:?}; check the \
                 bot's permissions in that guild"
            ),
            Self::RateLimiterUnavailable { route } => {
                write!(f, "{route} was not sent: the REST client is shutting down")
            }
            Self::Unauthorized { route } => write!(
                f,
                "{route} failed: Discord rejected the bot token; reset it in the Developer \
                 Portal and restart the bot"
            ),
            Self::InvalidRequestBrake { route, count } => write!(
                f,
                "{route} was not sent: {count} requests failed with 401, 403 or 429 in the last ten minutes; \
                 only interaction responses are sent until that drops, to avoid a Cloudflare ban"
            ),
            Self::Transport { route, source } => write!(f, "{route}: {source}"),
            Self::InvalidBody { route, message, .. } => {
                write!(
                    f,
                    "{route}: the request body is invalid and was not sent: {message}"
                )
            }
            Self::InvalidRequest { route, message } => {
                write!(
                    f,
                    "{route}: the request is invalid and was not sent: {message}"
                )
            }
            Self::Json { route, source, .. } => {
                write!(f, "{route}: Discord's response could not be read: {source}")
            }
            Self::UnsupportedTokenType { route, token_type } => write!(
                f,
                "{route}: the token endpoint issued a `{token_type}` token, but only `Bearer` \
                 tokens can be used; check that requests reach Discord directly"
            ),
            Self::WebhookGone { route } => write!(
                f,
                "{route}: the webhook was deleted or its token is invalid, so the request was \
                 not sent; create a new webhook and use its URL"
            ),
            Self::MissingScope { route, scope } => write!(
                f,
                "{route} needs the OAuth2 scope `{}`, which the access token was not \
                 granted; the request was not sent. Ask the user to authorize it",
                scope.value()
            ),
            Self::Reauthorize { route } => write!(
                f,
                "{route}: Discord rejected the access token (expired or revoked); refresh it \
                 or have the user authorize again"
            ),
            Self::Proxy {
                route,
                refusal: ProxyRefusal::Auth,
                ..
            } => write!(
                f,
                "{route}: the REST proxy refused the request: the proxy secret is missing or \
                 wrong, or the proxy does not forward for this bot token; check both settings"
            ),
            Self::Proxy {
                route,
                refusal: ProxyRefusal::Route,
                ..
            } => write!(
                f,
                "{route}: the REST proxy does not know this API route; update the proxy to the \
                 bot's RDA version"
            ),
            Self::Proxy {
                route,
                refusal,
                status,
            } => write!(
                f,
                "{route}: the REST proxy could not take the request (HTTP {status}, {refusal}); \
                 check that it is running and healthy"
            ),
            Self::DryRun { route } => write!(
                f,
                "{route} was not sent: the bot runs a dry run, which only reads; run it in live \
                 mode to send changes"
            ),
            Self::NotWanted { route } => write!(
                f,
                "{route} was not sent: its `only_if` condition no longer held when it was its turn"
            ),
            Self::Status {
                route,
                status,
                error: Some(error),
                ..
            } => {
                write!(
                    f,
                    "{route} failed with HTTP {status}: {} (code {})",
                    error.message, error.code
                )?;
                for (index, field) in error.fields.iter().take(SHOWN_FIELD_ERRORS).enumerate() {
                    write!(f, "{} {field}", if index == 0 { ':' } else { ';' })?;
                }
                match error.fields.len().saturating_sub(SHOWN_FIELD_ERRORS) {
                    0 => Ok(()),
                    more => write!(f, "; and {more} more"),
                }
            }
            Self::Status { route, status, .. } => write!(f, "{route} failed with HTTP {status}"),
        }
    }
}

impl HttpError {
    /// Adds the names of the commands to the errors of a refused command
    /// list, in which Discord names a command only by its place.
    pub(crate) fn with_command_names(mut self, name: impl Fn(usize) -> Option<String>) -> Self {
        if let Self::Status {
            error: Some(error), ..
        } = &mut self
        {
            for field in Arc::make_mut(&mut error.fields) {
                let place = field.path.strip_prefix('[');
                let index = place.and_then(|rest| rest.split_once(']')?.0.parse::<usize>().ok());
                field.command = index.and_then(&name);
            }
        }
        self
    }
}

impl std::error::Error for HttpError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport { source, .. } => Some(source),
            Self::Json { source, .. } => Some(source),
            Self::InvalidBody {
                source: Some(source),
                ..
            } => Some(match source {
                InvalidBodySource::Message(error) => &**error,
                InvalidBodySource::LinkedRoles(error) => error,
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_error_bodies_are_read_best_effort() {
        let error =
            DiscordError::parse(br#"{"message": "Unknown Channel", "code": 10003}"#).unwrap();
        assert_eq!(
            (error.code, error.message.as_str()),
            (10003, "Unknown Channel")
        );
        assert_eq!(DiscordError::parse(b"<html>"), None);
        assert_eq!(DiscordError::parse(b"{}"), None);
    }

    #[test]
    fn debug_output_leaves_response_bodies_out() {
        let body = Bytes::from_static(br#"{"access_token": "secret-access", "expires_in": "x"}"#);
        let source = rda_model::json::from_slice::<u32>(&mut b"\"x\"".to_vec()).unwrap_err();
        let errors = [
            HttpError::Status {
                route: "POST /oauth2/token".to_owned(),
                status: 400,
                error: None,
                body: body.clone(),
            },
            HttpError::Json {
                route: "POST /oauth2/token".to_owned(),
                source,
                body: body.clone(),
            },
        ];
        for error in errors {
            let debug = format!("{error:?}");
            assert!(!debug.contains("secret-access"), "{debug}");
            assert!(
                debug.contains(&format!("<{} bytes>", body.len())),
                "{debug}"
            );
            assert_eq!(error.body(), Some(&body));
        }
        let unauthorized = HttpError::__unauthorized("GET /gateway/bot");
        assert_eq!(unauthorized.body(), None);
        assert_eq!(unauthorized.route(), "GET /gateway/bot");
        assert!(
            unauthorized
                .to_string()
                .starts_with("GET /gateway/bot failed: ")
        );
    }

    #[test]
    fn a_broken_limit_can_be_read_from_the_error() {
        let broken = crate::builders::Reply::new()
            .content("x".repeat(2001))
            .validate()
            .unwrap_err();
        let error = HttpError::InvalidBody {
            route: "POST /x".to_owned(),
            message: broken.to_string(),
            source: Some(broken.clone().into()),
        };
        let source = std::error::Error::source(&error).unwrap();
        assert_eq!(source.downcast_ref::<ValidationError>(), Some(&broken));
        assert_eq!(source.to_string(), broken.to_string());
    }

    fn status(status: u16) -> HttpError {
        HttpError::Status {
            route: "POST /channels/{channel_id}/messages".to_owned(),
            status,
            error: None,
            body: Bytes::new(),
        }
    }

    fn transport(kind: TransportErrorKind) -> HttpError {
        HttpError::Transport {
            route: "GET /gateway/bot".to_owned(),
            source: TransportError::new(kind, None),
        }
    }

    #[test]
    fn statuses_are_classified_by_who_can_fix_them() {
        assert_eq!(status(503).retry_class(), RetryClass::OnlyIfIdempotent);
        assert_eq!(status(503).culprit(), Culprit::Discord);
        assert_eq!(status(429).retry_class(), RetryClass::Backoff);
        assert_eq!(status(403).retry_class(), RetryClass::Never);
        assert_eq!(status(403).culprit(), Culprit::Permissions);
        assert_eq!(status(401).culprit(), Culprit::Config);
        assert_eq!(status(400).culprit(), Culprit::Developer);
    }

    #[test]
    fn transport_failures_retry_only_when_nothing_was_applied() {
        assert_eq!(
            transport(TransportErrorKind::Connect).retry_class(),
            RetryClass::Backoff
        );
        assert_eq!(
            transport(TransportErrorKind::Timeout).retry_class(),
            RetryClass::OnlyIfIdempotent
        );
        assert_eq!(
            transport(TransportErrorKind::Timeout).culprit(),
            Culprit::Network
        );
        let rate_limited = HttpError::__rate_limited("GET /users/@me", Duration::from_secs(2));
        assert_eq!(
            rate_limited.retry_class(),
            RetryClass::After(Duration::from_secs(2))
        );
    }

    fn refused(body: &str) -> String {
        HttpError::Status {
            route: "POST /x".to_owned(),
            status: 400,
            error: DiscordError::parse(body.as_bytes()),
            body: Bytes::new(),
        }
        .to_string()
    }

    // discord: developers/reference.mdx (Error Messages), its three examples.
    #[test]
    fn a_refused_form_names_its_fields() {
        let array = refused(
            r#"{"code": 50035, "errors": {"activities": {"0": {
                "platform": {"_errors": [{"code": "BASE_TYPE_CHOICES",
                    "message": "Value must be one of ('desktop', 'android', 'ios')."}]},
                "type": {"_errors": [{"code": "BASE_TYPE_CHOICES",
                    "message": "Value must be one of (0, 1, 2, 3, 4, 5)."}]}
            }}}, "message": "Invalid Form Body"}"#,
        );
        assert_eq!(
            array,
            "POST /x failed with HTTP 400: Invalid Form Body (code 50035): \
             activities[0].platform[BASE_TYPE_CHOICES]: \
             Value must be one of ('desktop', 'android', 'ios').; \
             activities[0].type[BASE_TYPE_CHOICES]: Value must be one of (0, 1, 2, 3, 4, 5)."
        );
        let object = refused(
            r#"{"code": 50035, "errors": {"access_token": {"_errors": [
                {"code": "BASE_TYPE_REQUIRED", "message": "This field is required"}
            ]}}, "message": "Invalid Form Body"}"#,
        );
        assert!(
            object.ends_with(": access_token[BASE_TYPE_REQUIRED]: This field is required"),
            "{object}"
        );
        let request = refused(
            r#"{"code": 50035, "message": "Invalid Form Body", "errors": {"_errors": [
                {"code": "APPLICATION_COMMAND_TOO_LARGE",
                 "message": "Command exceeds maximum size (8000)"}
            ]}}"#,
        );
        assert!(
            request.ends_with(
                ": [APPLICATION_COMMAND_TOO_LARGE]: Command exceeds maximum size (8000)"
            ),
            "{request}"
        );
    }

    #[test]
    fn many_and_long_field_errors_are_cut() {
        let errors: Vec<String> = (0..150)
            .map(|n| {
                let long = "x".repeat(300);
                format!(r#""{n}": {{"_errors": [{{"code": "C", "message": "a\nb{long}"}}]}}"#)
            })
            .collect();
        let body = format!(
            r#"{{"code": 50035, "message": "Invalid Form Body", "errors": {{{}}}}}"#,
            errors.join(",")
        );
        let error = DiscordError::parse(body.as_bytes()).unwrap();
        assert_eq!(error.fields().len(), MAX_FIELD_ERRORS);
        assert_eq!(error.fields()[7].path(), "[7]");
        assert!(error.fields()[7].message().starts_with("a\nb"));
        let text = refused(&body);
        assert!(text.contains(": [0][C]: a bxxx"), "{text}");
        assert!(text.ends_with("...; and 95 more"), "{text}");
        assert!(text.len() < 1300, "{}", text.len());

        // Shapes the documentation does not show are left out.
        for errors in ["null", "[]", r#"{"a": "b"}"#, r#"{"_errors": {}}"#] {
            let body = format!(r#"{{"code": 1, "message": "m", "errors": {errors}}}"#);
            let error = DiscordError::parse(body.as_bytes()).unwrap();
            assert!(error.fields().is_empty(), "{errors}");
        }
    }
}
