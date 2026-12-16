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
    /// A keyed hash of the OAuth2 access token a request is sent with, so
    /// that the requests of different users never share a bucket. Build it
    /// with [`Major::bearer`].
    Bearer(u64),
}

impl Major {
    /// The major parameter of a webhook route: the webhook (or application) ID
    /// and, if the route has one, its token.
    ///
    /// The token is reduced to a hash keyed with a random per-process key, so
    /// keys and dumps of the rate limiter's state never reveal it.
    pub fn webhook(id: u64, token: Option<&str>) -> Self {
        Self::Webhook(id, token.map_or(0, token_tag))
    }

    /// The major parameter of a route sent with the OAuth2 access token
    /// `token`: Discord limits each user's token on its own.
    ///
    /// As with [`webhook`](Self::webhook), only a keyed hash of the token is
    /// kept.
    pub fn bearer(token: &str) -> Self {
        Self::Bearer(token_tag(token))
    }
}

/// A hash of `token` keyed with a random per-process key, for rate limit
/// keys that must tell tokens apart without holding them.
fn token_tag(token: &str) -> u64 {
    static KEY: OnceLock<RandomState> = OnceLock::new();
    KEY.get_or_init(RandomState::new).hash_one(token)
}

/// The identity of a route for rate limiting: method, template and major
/// parameter.
///
/// Discord gives every route key a bucket; requests with equal keys share it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct RouteKey {
    /// The HTTP method.
    pub method: Method,
    /// The path template from the OpenAPI document.
    pub template: &'static str,
    /// The major parameter's value.
    pub major: Major,
}

impl RouteKey {
    /// The key of `method` on the path `template` with the major
    /// parameter `major`.
    pub const fn new(method: Method, template: &'static str, major: Major) -> Self {
        Self {
            method,
            template,
            major,
        }
    }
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
    /// A route sent with OAuth2 credentials instead of the bot token: a
    /// user's bearer token, or the application's client credentials on the
    /// token endpoints. Not counted against the bot's global limit, and a
    /// `401` on it says nothing about the bot token.
    OAuth,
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

    /// Maps a raw request to the route of the Discord operation it targets,
    /// for requests that do not come from a generated method (a REST proxy, a
    /// mock server, a raw request).
    ///
    /// `path` is the part after the API base (`/channels/1/messages/2`); a
    /// query string is ignored. Literal segments must match exactly and every
    /// parameter segment must be non-empty; when several templates match, the
    /// one with the most literal segments wins (`/users/@me` over
    /// `/users/{user_id}`). The major parameter and the route kind are derived
    /// as for generated methods, so a recognized request shares their rate
    /// limit bucket.
    ///
    /// The route kind follows the credentials the path implies: a path with
    /// an interaction token is [`RouteKind::Interaction`], one with a
    /// webhook token [`RouteKind::Webhook`] (the token authorizes it, so no
    /// bot token is sent and a `401` says nothing about the bot token), and
    /// `POST /oauth2/token` and `POST /oauth2/token/revoke`, which take the
    /// application's client credentials, are [`RouteKind::OAuth`].
    /// Everything else is [`RouteKind::Standard`].
    ///
    /// Returns `None` for an unknown path or method, and for a path with
    /// empty, `.` or `..` segments.
    ///
    /// ```
    /// use rda_http::route::{Major, Method, Route, RouteKind};
    ///
    /// let route = Route::recognize(Method::Delete, "/channels/7/messages/9").unwrap();
    /// assert_eq!(route.template(), "/channels/{channel_id}/messages/{message_id}");
    /// assert_eq!(route.major(), Major::Channel(7));
    /// assert!(Route::recognize(Method::Get, "/channels/../users").is_none());
    ///
    /// let execute = Route::recognize(Method::Post, "/webhooks/7/secret-token").unwrap();
    /// assert_eq!(execute.kind(), RouteKind::Webhook);
    /// let token = Route::recognize(Method::Post, "/oauth2/token").unwrap();
    /// assert_eq!(token.kind(), RouteKind::OAuth);
    /// ```
    pub fn recognize(method: Method, path: &str) -> Option<Self> {
        let path = path.split_once('?').map_or(path, |(path, _)| path);
        let segments: Vec<&str> = path.strip_prefix('/')?.split('/').collect();
        if segments
            .iter()
            .any(|s| s.is_empty() || *s == "." || *s == "..")
        {
            return None;
        }
        // The token endpoints are not in the OpenAPI document; they take
        // the client credentials instead of the bot token.
        // discord: developers/topics/oauth2.mdx, "OAuth2 URLs" (Token URL,
        // Token Revocation URL)
        if method == Method::Post
            && let Some(&template) = [crate::oauth::TOKEN, crate::oauth::REVOKE]
                .iter()
                .find(|&&template| template == path)
        {
            return Some(Self::new(
                method,
                template,
                Major::None,
                RouteKind::OAuth,
                path.to_owned(),
            ));
        }
        let mut best: Option<(&'static str, usize)> = None;
        for &(candidate, template) in crate::api::ROUTES.iter().chain(crate::monetization::ROUTES) {
            if candidate != method {
                continue;
            }
            let parts = template.trim_start_matches('/').split('/');
            if parts.clone().count() != segments.len() {
                continue;
            }
            let mut literals = 0;
            let matches = parts.zip(&segments).all(|(part, segment)| {
                if part.starts_with('{') {
                    true
                } else {
                    literals += 1;
                    part == *segment
                }
            });
            if matches && best.is_none_or(|(_, most)| literals > most) {
                best = Some((template, literals));
            }
        }
        let (template, _) = best?;
        let parameter = |name: &str| {
            let wanted = format!("{{{name}}}");
            template
                .trim_start_matches('/')
                .split('/')
                .position(|part| part == wanted)
                .map(|index| segments[index])
        };
        let id = |name: &str| parameter(name).and_then(|value| value.parse::<u64>().ok());
        let interaction_token = parameter("interaction_token");
        let major = if let Some(channel) = id("channel_id") {
            Major::Channel(channel)
        } else if let Some(guild) = id("guild_id") {
            Major::Guild(guild)
        } else if let Some(webhook) = id("webhook_id") {
            Major::webhook(webhook, parameter("webhook_token"))
        } else if let (Some(application), Some(token)) = (id("application_id"), interaction_token) {
            Major::webhook(application, Some(token))
        } else {
            Major::None
        };
        // As for generated methods: the token in the path authorizes the
        // request, so the bot token is not sent with it.
        // discord: developers/resources/webhook.mdx (token routes need no
        // authentication)
        let kind = if interaction_token.is_some() {
            RouteKind::Interaction
        } else if parameter("webhook_token").is_some() {
            RouteKind::Webhook
        } else {
            RouteKind::Standard
        };
        Some(Self::new(method, template, major, kind, path.to_owned()))
    }

    /// The route of a raw request on `path`, for [`Http::raw`]: the route
    /// of the Discord operation when [`recognize`](Self::recognize) knows
    /// the path, otherwise a fallback route.
    ///
    /// A fallback route takes its major parameter from the path's
    /// top-level resource, as Discord does (`/channels/{id}`,
    /// `/guilds/{id}`, `/webhooks/{id}` with its token), and a template
    /// per top-level resource (`/channels/{channel_id}/{unrecognized}`,
    /// `/users/{unrecognized}`, `/{unrecognized}`). Unknown paths under one
    /// resource therefore share a rate-limit key: the limiter learns its
    /// bucket from the first response, as for any route it has not seen,
    /// and errs on the side of waiting when two unknown endpoints share a
    /// key. Logs and metrics see only the template, so the label set stays
    /// bounded and tokens in the path stay hidden.
    ///
    /// # Errors
    ///
    /// A message saying what is wrong when `path` does not start with `/`,
    /// has empty, `.` or `..` segments, contains a query string or
    /// fragment (`?`, `#`), a backslash, an encoded `/`, `\` or `.`, a
    /// malformed percent-escape, or a character that is not visible ASCII
    /// (encode it first).
    ///
    /// [`Http::raw`]: crate::client::Http::raw
    pub(crate) fn raw(method: Method, path: &str) -> Result<Self, String> {
        check_raw_path(path)?;
        if let Some(route) = Self::recognize(method, path) {
            return Ok(route);
        }
        let segments: Vec<&str> = path[1..].split('/').collect();
        let id = |index: usize| segments.get(index).and_then(|s| s.parse::<u64>().ok());
        // discord: developers/topics/rate-limits.mdx, "Rate Limits": the
        // top-level resources are channels, guilds and webhooks (ID, plus
        // the token when the path has one).
        let (template, major) = match (segments[0], id(1)) {
            ("channels", Some(channel)) => (
                "/channels/{channel_id}/{unrecognized}",
                Major::Channel(channel),
            ),
            ("guilds", Some(guild)) => ("/guilds/{guild_id}/{unrecognized}", Major::Guild(guild)),
            ("webhooks", Some(webhook)) => (
                "/webhooks/{webhook_id}/{unrecognized}",
                Major::webhook(webhook, segments.get(2).copied()),
            ),
            (first, _) => (fallback_template(first), Major::None),
        };
        // Below `/webhooks/{id}` the next segment is the webhook token,
        // which authorizes the request instead of the bot token.
        let kind = match major {
            Major::Webhook(_, _) if segments.len() > 2 => RouteKind::Webhook,
            _ => RouteKind::Standard,
        };
        Ok(Self::new(method, template, major, kind, path.to_owned()))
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

/// The fallback template of an unknown path under the top-level resource
/// `first`; resources Discord's API does not have share `/{unrecognized}`,
/// so the set of templates stays fixed.
fn fallback_template(first: &str) -> &'static str {
    match first {
        "applications" => "/applications/{unrecognized}",
        "channels" => "/channels/{unrecognized}",
        "gateway" => "/gateway/{unrecognized}",
        "guilds" => "/guilds/{unrecognized}",
        "interactions" => "/interactions/{unrecognized}",
        "invites" => "/invites/{unrecognized}",
        "lobbies" => "/lobbies/{unrecognized}",
        "oauth2" => "/oauth2/{unrecognized}",
        "partner-sdk" => "/partner-sdk/{unrecognized}",
        "skus" => "/skus/{unrecognized}",
        "stage-instances" => "/stage-instances/{unrecognized}",
        "sticker-packs" => "/sticker-packs/{unrecognized}",
        "stickers" => "/stickers/{unrecognized}",
        "users" => "/users/{unrecognized}",
        "voice" => "/voice/{unrecognized}",
        "webhooks" => "/webhooks/{unrecognized}",
        _ => "/{unrecognized}",
    }
}

/// Checks a raw request path: see [`Route::raw`].
fn check_raw_path(path: &str) -> Result<(), String> {
    let Some(rest) = path.strip_prefix('/') else {
        return Err("the path must start with `/`, after the API base (`/channels/123`)".into());
    };
    if let Some(bad) = path.chars().find(|c| !c.is_ascii_graphic()) {
        return Err(format!(
            "the path contains {bad:?}; percent-encode characters that are not visible ASCII"
        ));
    }
    if path.contains(['?', '#']) {
        return Err("the path contains `?` or `#`; add query parameters with `.query(..)`".into());
    }
    if path.contains('\\') {
        return Err("the path contains a backslash".into());
    }
    let bytes = path.as_bytes();
    for (index, _) in path.match_indices('%') {
        let escape = bytes.get(index + 1..index + 3);
        let Some(&[high, low]) = escape else {
            return Err("the path ends in an incomplete percent-escape".into());
        };
        if !high.is_ascii_hexdigit() || !low.is_ascii_hexdigit() {
            return Err("the path contains a malformed percent-escape".into());
        }
        // `%2F`, `%5C` and `%2E` would hide a separator or a dot segment
        // from the checks here but not from every server on the way.
        if matches!(
            [high.to_ascii_uppercase(), low.to_ascii_uppercase()],
            [b'2', b'F' | b'E'] | [b'5', b'C']
        ) {
            return Err("the path contains an encoded `/`, `\\` or `.`".into());
        }
    }
    if rest
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err("the path has an empty, `.` or `..` segment".into());
    }
    Ok(())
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
    fn bearer_tokens_split_keys_without_appearing_in_them() {
        let a = Major::bearer("user-a");
        assert_eq!(a, Major::bearer("user-a"));
        assert_ne!(a, Major::bearer("user-b"));
        assert!(!format!("{a:?}").contains("user-a"));
    }

    #[test]
    fn raw_paths_use_the_known_route_or_a_fallback_by_resource() {
        let known = Route::raw(Method::Delete, "/channels/7/messages/9").unwrap();
        assert_eq!(
            known.template(),
            "/channels/{channel_id}/messages/{message_id}"
        );
        assert_eq!(known.major(), Major::Channel(7));
        let channel = Route::raw(Method::Post, "/channels/7/new-thing/3").unwrap();
        assert_eq!(channel.template(), "/channels/{channel_id}/{unrecognized}");
        assert_eq!(channel.major(), Major::Channel(7));
        assert_eq!(channel.path(), "/channels/7/new-thing/3");
        let guild = Route::raw(Method::Get, "/guilds/5/new-thing").unwrap();
        assert_eq!(guild.major(), Major::Guild(5));
        let webhook = Route::raw(Method::Post, "/webhooks/4/secret/new-thing").unwrap();
        assert_eq!(webhook.major(), Major::webhook(4, Some("secret")));
        assert!(!format!("{webhook:?}").contains("secret"));
        let user = Route::raw(Method::Get, "/users/@me/new-thing").unwrap();
        assert_eq!(
            (user.template(), user.major()),
            ("/users/{unrecognized}", Major::None)
        );
        let other = Route::raw(Method::Get, "/brand-new").unwrap();
        assert_eq!(other.template(), "/{unrecognized}");
        assert_eq!(other.kind(), RouteKind::Standard);
    }

    #[test]
    fn recognized_routes_take_the_kind_of_their_credentials() {
        let execute = Route::recognize(Method::Post, "/webhooks/4/secret").unwrap();
        assert_eq!(execute.template(), "/webhooks/{webhook_id}/{webhook_token}");
        assert_eq!(execute.kind(), RouteKind::Webhook);
        let message = Route::recognize(Method::Patch, "/webhooks/4/secret/messages/9").unwrap();
        assert_eq!(message.kind(), RouteKind::Webhook);
        // Without the token, the bot token authorizes the request.
        let get = Route::recognize(Method::Get, "/webhooks/4").unwrap();
        assert_eq!(get.kind(), RouteKind::Standard);
        for path in ["/oauth2/token", "/oauth2/token/revoke"] {
            let route = Route::recognize(Method::Post, path).unwrap();
            assert_eq!((route.template(), route.kind()), (path, RouteKind::OAuth));
            assert_eq!(route.major(), Major::None);
        }
        assert!(Route::recognize(Method::Get, "/oauth2/token").is_none());
        let raw = Route::raw(Method::Post, "/webhooks/4/secret").unwrap();
        assert_eq!(raw.kind(), RouteKind::Webhook);
        let unknown = Route::raw(Method::Post, "/webhooks/4/secret/new-thing").unwrap();
        assert_eq!(unknown.kind(), RouteKind::Webhook);
        let token = Route::raw(Method::Post, "/oauth2/token").unwrap();
        assert_eq!(token.kind(), RouteKind::OAuth);
    }

    #[test]
    fn raw_paths_that_could_escape_their_place_are_refused() {
        for path in [
            "channels/1",
            "/",
            "/channels//1",
            "/channels/../users",
            "/channels/1/.",
            "/channels/1?limit=2",
            "/channels/1#x",
            "/channels/1%2F..",
            "/channels/1%2e%2e",
            "/channels/1%5cx",
            "/channels/1\\x",
            "/channels/1%",
            "/channels/1%zz",
            "/channels/a b",
            "/channels/\u{fc}ber",
        ] {
            assert!(Route::raw(Method::Get, path).is_err(), "{path}");
        }
        assert!(
            Route::raw(
                Method::Get,
                "/channels/1/messages/2/reactions/%F0%9F%91%8D/@me"
            )
            .is_ok()
        );
    }

    #[test]
    fn idempotent_methods() {
        assert!(Method::Put.is_idempotent() && !Method::Post.is_idempotent());
        assert_eq!(Method::Patch.to_string(), "PATCH");
    }
}
