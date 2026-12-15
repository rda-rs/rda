//! [`HttpError`]: why a REST request failed.

use std::fmt;
use std::time::Duration;

use bytes::Bytes;

use crate::circuit::CircuitClass;
use crate::proxy::ProxyRefusal;
use crate::transport::TransportError;

/// The error body Discord sends with most 4xx responses.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DiscordError {
    /// Discord's JSON error code (for example 10003, "Unknown Channel"); 0
    /// when the body had none.
    pub code: u32,
    /// Discord's error message.
    pub message: String,
}

impl DiscordError {
    /// Reads `code` and `message` from a JSON error body; `None` when the body
    /// is not such an object.
    // discord: discord-api-docs topics/opcodes-and-status-codes.mdx (JSON Error Codes)
    pub fn parse(body: &[u8]) -> Option<Self> {
        use rda_model::json::FromJson as _;
        use rda_model::raw::RawValue;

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
        Some(Self {
            code: code.unwrap_or(0),
            message: message.unwrap_or_default(),
        })
    }
}

/// Why a REST request failed.
///
/// Every variant names the route by its template only; tokens in the path
/// never reach an error.
///
/// Cloning is cheap (bodies and transport errors are shared). When several
/// callers wait on one coalesced `GET`, each receives a clone of the same
/// error.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum HttpError {
    /// The request would have waited longer than its `max_wait` for the rate
    /// limit, or kept hitting 429s.
    RateLimited {
        /// The route, as `METHOD /template`.
        route: String,
        /// When the request could go.
        retry_after: Duration,
    },
    /// Cloudflare is blocking this IP after too many invalid requests; nothing
    /// but interaction responses should be sent until `retry_after` has passed.
    CloudflareBan {
        /// How long the block lasts.
        retry_after: Duration,
    },
    /// The [circuit breaker](crate::circuit) guarding the request is open:
    /// so many requests of its group (or to its host) failed on Discord's
    /// side lately (`5xx`, timeouts) that the request was not sent, and is
    /// not retried. Try again after `retry_after`; the breaker closes once a
    /// probe request gets through.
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
    GuildForbidden {
        /// The route, as `METHOD /template`.
        route: String,
        /// The paused guild.
        guild_id: rda_model::id::GuildId,
        /// When requests to the guild go out again.
        retry_after: Duration,
    },
    /// The rate limiter is not running (the client is shutting down).
    RateLimiterUnavailable,
    /// Discord rejected the bot token (a 401, confirmed by `GET /users/@me`).
    /// No further requests are sent; the bot must stop and get a valid token.
    Unauthorized,
    /// So many requests failed with 401, 403 or 429 in the last ten minutes
    /// that only interaction responses are sent, to stay clear of a
    /// Cloudflare ban.
    InvalidRequestBrake {
        /// Invalid requests in the last ten minutes.
        count: u32,
    },
    /// The request could not be exchanged with Discord.
    Transport {
        /// The route, as `METHOD /template`.
        route: String,
        /// The underlying failure.
        source: TransportError,
    },
    /// The request body could not be built, so nothing was sent.
    InvalidBody {
        /// The route, as `METHOD /template`.
        route: String,
        /// What was wrong with the body.
        message: String,
    },
    /// Discord's successful response did not match the expected model (a
    /// schema change or a bug); the raw body is kept.
    Json {
        /// The route, as `METHOD /template`.
        route: String,
        /// The parse error.
        source: rda_model::json::JsonError,
        /// The raw response body.
        body: Bytes,
    },
    /// The webhook was deleted or its token is invalid: Discord said so
    /// earlier (error 10015 or 50027), so the request was not sent. Discord
    /// restricts clients that keep using such a webhook. Create a new
    /// webhook and use its URL.
    WebhookGone {
        /// The route, as `METHOD /template`.
        route: String,
    },
    /// The request needs an OAuth2 scope the user's access token was not
    /// granted, so it was not sent (Discord would answer 401 or 403, which
    /// count as invalid requests). Ask the user to authorize the scope.
    MissingScope {
        /// The route, as `METHOD /template`.
        route: String,
        /// The missing scope, such as `role_connections.write`.
        scope: String,
    },
    /// Discord rejected the user's access token (a 401): it expired or the
    /// user revoked the authorization. The
    /// [`OAuthHttp`](crate::oauth::OAuthHttp) client sends nothing more with
    /// it; refresh the token or have the user authorize again.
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
    DryRun {
        /// The route, as `METHOD /template`.
        route: String,
    },
    /// Discord answered with an error status.
    Status {
        /// The route, as `METHOD /template`.
        route: String,
        /// The HTTP status code.
        status: u16,
        /// Discord's error code and message, if the body had them.
        error: Option<DiscordError>,
        /// The raw response body.
        body: Bytes,
    },
}

impl HttpError {
    /// The HTTP status of a [`Status`](Self::Status) error.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }

    /// Discord's JSON error code, if Discord sent one.
    pub fn code(&self) -> Option<u32> {
        match self {
            Self::Status {
                error: Some(error), ..
            } => Some(error.code),
            _ => None,
        }
    }
}

impl fmt::Display for HttpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RateLimited { route, retry_after } => {
                write!(
                    f,
                    "{route} is rate limited for another {retry_after:?}; retry later"
                )
            }
            Self::CloudflareBan { retry_after } => write!(
                f,
                "Cloudflare blocked this IP for {retry_after:?} after too many invalid requests \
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
            Self::RateLimiterUnavailable => {
                f.write_str("the REST client is shutting down; the request was not sent")
            }
            Self::Unauthorized => f.write_str(
                "Discord rejected the bot token; reset it in the Developer Portal and restart the bot",
            ),
            Self::InvalidRequestBrake { count } => write!(
                f,
                "{count} requests failed with 401, 403 or 429 in the last ten minutes; \
                 only interaction responses are sent until that drops, to avoid a Cloudflare ban"
            ),
            Self::Transport { route, source } => write!(f, "{route}: {source}"),
            Self::InvalidBody { route, message } => {
                write!(f, "{route}: the request body is invalid and was not sent: {message}")
            }
            Self::Json { route, source, .. } => write!(f, "{route}: Discord's response could not be read: {source}"),
            Self::WebhookGone { route } => write!(
                f,
                "{route}: the webhook was deleted or its token is invalid, so the request was \
                 not sent; create a new webhook and use its URL"
            ),
            Self::MissingScope { route, scope } => write!(
                f,
                "{route} needs the OAuth2 scope `{scope}`, which the access token was not \
                 granted; the request was not sent. Ask the user to authorize it"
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
                )
            }
            Self::Status { route, status, .. } => write!(f, "{route} failed with HTTP {status}"),
        }
    }
}

impl std::error::Error for HttpError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport { source, .. } => Some(source),
            Self::Json { source, .. } => Some(source),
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
}
