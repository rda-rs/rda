//! [`Route`]: what a request is, for rate limiting and for logs.
//!
//! A route has three parts:
//!
//! - its method and path template from Discord's OpenAPI document
//!   (`GET /channels/{channel_id}/messages`), which is all logs, errors and
//!   metrics ever show;
//! - its major parameter ([`Major`]), which splits Discord's rate limit buckets
//!   by channel, guild or webhook;
//! - the real path, which may contain a webhook or interaction token and is
//!   therefore kept secret and only read while the request is sent.

use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hash};
use std::sync::OnceLock;

use rda_model::secret::Secret;

/// An HTTP method used by Discord's API.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Method {
    /// `GET`
    Get,
    /// `POST`
    Post,
    /// `PUT`
    Put,
    /// `PATCH`
    Patch,
    /// `DELETE`
    Delete,
}

impl Method {
    /// The method's name as sent on the wire (`"GET"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }

    /// Whether repeating the request has no further effect, so it may be
    /// retried after a network error (`GET`, `PUT`, `DELETE`).
    pub const fn is_idempotent(self) -> bool {
        matches!(self, Self::Get | Self::Put | Self::Delete)
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The major parameter of a route: the resource Discord splits its rate limit
/// buckets by.
///
/// Two requests on the same route template but different channels, guilds or
/// webhooks are limited independently.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Major {
    /// The route has no major parameter.
    None,
    /// `channel_id`.
    Channel(u64),
    /// `guild_id`.
    Guild(u64),
    /// `webhook_id`, plus a keyed hash of the webhook or interaction token (the
    /// token itself never appears in a key). Build it with [`Major::webhook`].
    Webhook(u64, u64),
}

impl Major {
    /// The major parameter of a webhook route: the webhook (or application) ID
    /// and, if the route has one, its token.
    ///
    /// The token is reduced to a hash keyed with a random per-process key, so
    /// keys and dumps of the rate limiter's state never reveal it.
    pub fn webhook(id: u64, token: Option<&str>) -> Self {
        static KEY: OnceLock<RandomState> = OnceLock::new();
        let tag = token.map_or(0, |token| KEY.get_or_init(RandomState::new).hash_one(token));
        Self::Webhook(id, tag)
    }
}

/// The identity of a route for rate limiting: method, template and major
/// parameter.
///
/// Discord gives every route key a bucket; requests with equal keys share it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RouteKey {
    /// The HTTP method.
    pub method: Method,
    /// The path template from the OpenAPI document.
    pub template: &'static str,
    /// The major parameter's value.
    pub major: Major,
}

/// What kind of credentials a route uses, which decides how it is limited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RouteKind {
    /// An ordinary bot (or bearer) route, counted against the global limit.
    Standard,
    /// An interaction callback or a follow-up with an interaction token:
    /// exempt from the global limit and sent first.
    Interaction,
    /// A webhook route with the webhook's token: no bot authorization and not
    /// counted against the bot's global limit.
    Webhook,
}

/// One request target: method, template, major parameter and the real path.
///
/// `Display` and `Debug` show only the method and template
/// (`POST /webhooks/{webhook_id}/{webhook_token}`), never the path, which can
/// contain tokens. Generated endpoint methods build routes; the raw path is read
/// only by the transport, with [`path`](Self::path).
pub struct Route {
    key: RouteKey,
    kind: RouteKind,
    path: Secret<String>,
}

impl Route {
    /// A route of `kind` for `method` on `template`, whose real path (with
    /// parameters filled in, without query string) is `path`.
    pub fn new(
        method: Method,
        template: &'static str,
        major: Major,
        kind: RouteKind,
        path: String,
    ) -> Self {
        Self {
            key: RouteKey {
                method,
                template,
                major,
            },
            kind,
            path: Secret::new(path),
        }
    }

    /// The HTTP method.
    pub fn method(&self) -> Method {
        self.key.method
    }

    /// The path template, safe to log.
    pub fn template(&self) -> &'static str {
        self.key.template
    }

    /// The major parameter.
    pub fn major(&self) -> Major {
        self.key.major
    }

    /// The rate limit identity of this route.
    pub fn key(&self) -> RouteKey {
        self.key
    }

    /// How the route is authorized and limited.
    pub fn kind(&self) -> RouteKind {
        self.kind
    }

    /// The real path. It may contain a token: use it only to send the request,
    /// never in logs or errors.
    pub fn path(&self) -> &str {
        self.path.expose_secret()
    }
}

impl fmt::Display for Route {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.key.method, self.key.template)
    }
}

impl fmt::Debug for Route {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Route")
            .field("method", &self.key.method)
            .field("template", &self.key.template)
            .field("major", &self.key.major)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

impl Hash for Route {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key.hash(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_never_show_their_path() {
        let route = Route::new(
            Method::Post,
            "/webhooks/{webhook_id}/{webhook_token}",
            Major::webhook(1, Some("very-secret")),
            RouteKind::Webhook,
            "/webhooks/1/very-secret".to_owned(),
        );
        assert_eq!(
            route.to_string(),
            "POST /webhooks/{webhook_id}/{webhook_token}"
        );
        let debug = format!("{route:?}");
        assert!(!debug.contains("very-secret"), "{debug}");
        assert_eq!(route.path(), "/webhooks/1/very-secret");
    }

    #[test]
    fn webhook_tokens_split_keys_without_appearing_in_them() {
        let a = Major::webhook(1, Some("token-a"));
        assert_eq!(a, Major::webhook(1, Some("token-a")));
        assert_ne!(a, Major::webhook(1, Some("token-b")));
        assert_eq!(Major::webhook(1, None), Major::Webhook(1, 0));
        assert!(!format!("{a:?}").contains("token-a"));
    }

    #[test]
    fn idempotent_methods() {
        assert!(Method::Put.is_idempotent() && !Method::Post.is_idempotent());
        assert_eq!(Method::Patch.to_string(), "PATCH");
    }
}
