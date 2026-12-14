//! Sending requests through a REST proxy (`rda-proxy rest`): [`RestProxy`]
//! configures a client for it, and the header names and refusals here are
//! the protocol between the two.
//!
//! Several bot processes that share one bot token must share its rate
//! limits too: the global limit is per bot, and the invalid request limit
//! is per IP address. A REST proxy owns those limits for all of them. A
//! client set up with [`HttpBuilder::rest_proxy`](crate::client::HttpBuilder::rest_proxy):
//!
//! - sends every request made with the bot token to the proxy, with its
//!   usual `Authorization` header, plus `Proxy-Authorization: Bearer`
//!   with the [`ProxySecret`] when one is set and [`PRIORITY_HEADER`] with
//!   the request's [`Priority`](crate::client::Priority);
//! - does not rate limit those requests itself (the proxy does, so two
//!   limiters would only add delay);
//! - sends interaction callbacks and follow-ups straight to Discord, with
//!   its own rate limiter: they are exempt from the global limit and must
//!   keep working while the proxy is down. Requests with other credentials
//!   (webhook tokens, OAuth2 bearer tokens) go straight to Discord too:
//!   the proxy forwards only for the bot tokens it is configured with;
//! - recognizes answers the proxy made itself by [`PROXY_HEADER`] and
//!   turns them into errors without treating them as Discord's (a `407`
//!   from the proxy never starts the bot token check a `401` starts).
//!
//! The proxy does not retry; the client's retry rules apply unchanged.

use std::fmt;

use rda_model::secret::Secret;

/// The header a proxy sets on every answer it makes itself instead of
/// Discord; its value is a [`ProxyRefusal`].
pub const PROXY_HEADER: &str = "x-rda-proxy";

/// The header a client sends with the request's priority (`interaction`,
/// `realtime`, `background` or `bulk`), which the proxy uses when requests
/// wait for the global limit.
pub const PRIORITY_HEADER: &str = "x-rda-priority";

/// The header a proxy sets on responses it forwarded from Discord: always
/// `0`, because a proxy never retries on its own.
pub const RETRIED_HEADER: &str = "x-rda-retried";

/// The header a proxy sets on a [`ProxyRefusal::Brake`] answer: the
/// invalid requests it counted in the last ten minutes.
pub const INVALID_REQUESTS_HEADER: &str = "x-rda-invalid-requests";

/// Why a REST proxy answered a request itself instead of forwarding
/// Discord's answer: the value of [`PROXY_HEADER`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ProxyRefusal {
    /// `auth` (status 407): the proxy secret is missing or wrong, or the
    /// bot token is not one the proxy forwards for.
    Auth,
    /// `route` (status 404): the path is not a Discord API route the proxy
    /// knows.
    Route,
    /// `unavailable` (status 503): the proxy cannot take requests now, for
    /// example while it shuts down.
    Unavailable,
    /// `ratelimited` (status 503): the request would have waited longer for
    /// the rate limit than its priority allows; `Retry-After` says when it
    /// could go.
    RateLimited,
    /// `brake` (status 503): the IP address is close to Discord's invalid
    /// request limit, so only interaction responses are forwarded.
    Brake,
    /// `upstream` (status 502 when no connection to Discord could be made,
    /// 504 when the exchange failed or timed out).
    Upstream,
}

impl ProxyRefusal {
    /// The header value, such as `"auth"`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auth => "auth",
            Self::Route => "route",
            Self::Unavailable => "unavailable",
            Self::RateLimited => "ratelimited",
            Self::Brake => "brake",
            Self::Upstream => "upstream",
        }
    }

    /// Reads a header value; `None` for an unknown one.
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim() {
            "auth" => Self::Auth,
            "route" => Self::Route,
            "unavailable" => Self::Unavailable,
            "ratelimited" => Self::RateLimited,
            "brake" => Self::Brake,
            "upstream" => Self::Upstream,
            _ => return None,
        })
    }
}

impl fmt::Display for ProxyRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The secret a client shows a REST proxy in `Proxy-Authorization`.
///
/// It is separate from the bot token, so a leaked proxy secret does not
/// give control of the bot, and the proxy can refuse anyone who reaches
/// its port without it. Like every secret in RDA it has a redacted
/// `Debug`, constant-time equality and is zeroed on drop.
///
/// ```
/// use rda_http::proxy::ProxySecret;
///
/// let secret = ProxySecret::new(" s3cret\n").unwrap();
/// assert_eq!(secret.expose_secret(), "s3cret");
/// assert_eq!(format!("{secret:?}"), "ProxySecret(***)");
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct ProxySecret(Secret<String>);

impl ProxySecret {
    /// Wraps `secret`, without leading and trailing whitespace (a secret
    /// read from a file usually ends with a newline).
    ///
    /// # Errors
    ///
    /// [`InvalidProxySecret`] when nothing is left, or the secret has
    /// characters a header cannot carry (whitespace inside, control or
    /// non-ASCII characters).
    pub fn new(secret: impl Into<String>) -> Result<Self, InvalidProxySecret> {
        // Wrapped at once so the untrimmed input is zeroed when it drops.
        let raw = Secret::new(secret.into());
        let trimmed = raw.expose_secret().trim();
        if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_graphic()) {
            Ok(Self(Secret::new(trimmed.to_owned())))
        } else {
            Err(InvalidProxySecret)
        }
    }

    /// The secret text. Use it only to build or check the header.
    pub fn expose_secret(&self) -> &str {
        self.0.expose_secret()
    }
}

impl fmt::Debug for ProxySecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProxySecret(***)")
    }
}

/// A proxy secret was empty or had characters a header cannot carry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidProxySecret;

impl fmt::Display for InvalidProxySecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "the proxy secret is empty or contains whitespace, control or non-ASCII characters; \
             use a random printable ASCII string",
        )
    }
}

impl std::error::Error for InvalidProxySecret {}

/// Where a REST proxy is and how to authenticate to it; pass it to
/// [`HttpBuilder::rest_proxy`](crate::client::HttpBuilder::rest_proxy).
///
/// See the [module documentation](self) for what changes in the client.
///
/// ```
/// use rda_http::proxy::{ProxySecret, RestProxy};
///
/// let proxy = RestProxy::new("http://127.0.0.1:8080/api/v10/")
///     .secret(ProxySecret::new("s3cret").unwrap());
/// assert_eq!(proxy.url(), "http://127.0.0.1:8080/api/v10");
/// ```
#[derive(Clone, Debug)]
pub struct RestProxy {
    url: String,
    secret: Option<ProxySecret>,
}

impl RestProxy {
    /// A proxy at `url`, which includes the API path like Discord's base
    /// URL does (`http://rest-proxy:8080/api/v10`). A trailing slash is
    /// removed.
    ///
    /// Plain `http://` is accepted because the proxy usually runs next to
    /// the bot, on loopback or a private cluster network; the bot token
    /// then crosses that network unencrypted, so use `https://` (through a
    /// TLS-terminating sidecar) when the network is not trusted. The client
    /// logs a warning when an `http://` proxy is not on loopback.
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into().trim_end_matches('/').to_owned(),
            secret: None,
        }
    }

    /// Sends `secret` in `Proxy-Authorization: Bearer <secret>`. A proxy
    /// that listens on anything but loopback requires one.
    pub fn secret(mut self, secret: ProxySecret) -> Self {
        self.secret = Some(secret);
        self
    }

    /// The proxy's base URL.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Whether the URL is plain `http://` to a host other than loopback.
    pub(crate) fn is_plaintext_remote(&self) -> bool {
        let Some(rest) = self.url.strip_prefix("http://") else {
            return false;
        };
        let authority = rest.split('/').next().unwrap_or_default();
        let host = match authority.strip_prefix('[') {
            Some(v6) => v6.split(']').next().unwrap_or_default(),
            None => authority.split(':').next().unwrap_or_default(),
        };
        !(host.eq_ignore_ascii_case("localhost") || host == "::1" || host.starts_with("127."))
    }

    /// The secret, if any.
    pub(crate) fn proxy_secret(&self) -> Option<&ProxySecret> {
        self.secret.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_round_trip_through_their_header_values() {
        for refusal in [
            ProxyRefusal::Auth,
            ProxyRefusal::Route,
            ProxyRefusal::Unavailable,
            ProxyRefusal::RateLimited,
            ProxyRefusal::Brake,
            ProxyRefusal::Upstream,
        ] {
            assert_eq!(ProxyRefusal::parse(refusal.as_str()), Some(refusal));
        }
        assert_eq!(ProxyRefusal::parse("teapot"), None);
    }

    #[test]
    fn secrets_are_trimmed_checked_and_redacted() {
        assert!(ProxySecret::new("  ").is_err());
        assert!(ProxySecret::new("two words").is_err());
        assert!(ProxySecret::new("Über").is_err());
        let secret = ProxySecret::new("abc\n").unwrap();
        assert_eq!(secret, ProxySecret::new("abc").unwrap());
        assert!(!format!("{secret:?}").contains("abc"));
    }

    #[test]
    fn plaintext_proxies_off_loopback_are_noticed() {
        let remote = |url: &str| RestProxy::new(url).is_plaintext_remote();
        assert!(!remote("http://127.0.0.1:8080/api/v10"));
        assert!(!remote("http://localhost:8080/api/v10"));
        assert!(!remote("http://[::1]:8080/api/v10"));
        assert!(!remote("https://proxy.internal/api/v10"));
        assert!(remote("http://rest-proxy:8080/api/v10"));
        assert!(remote("http://10.0.0.5/api/v10"));
    }
}
