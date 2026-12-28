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
use std::time::Duration;

use rda_base::time::Wall;
use rda_model::id::MessageId;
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
    /// retried after any network error (`GET`, `PUT`, `DELETE`).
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
    /// Whether this is the first response to an interaction.
    pub(crate) fn is_interaction_callback(&self) -> bool {
        self.template.ends_with("/callback")
    }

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
#[derive(Clone)]
pub struct Route {
    key: RouteKey,
    /// Stands for the template in [`key`](Self::key) when Discord limits
    /// requests on one template apart.
    limited_as: Option<&'static str>,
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
            limited_as: None,
            kind,
            path: Secret::new(path),
        }
    }

    /// The same target, sent with a user's OAuth2 access token whose major
    /// parameter is `major`: Discord limits each token on its own.
    pub(crate) fn with_bearer(self, major: Major) -> Self {
        Self {
            key: RouteKey { major, ..self.key },
            limited_as: None,
            kind: RouteKind::OAuth,
            path: self.path,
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
        let path = path
            .bytes()
            .position(|byte| byte == b'?')
            .map_or(path, |query| &path[..query]);
        let rest = path.strip_prefix('/')?;
        // Split once; a path with more segments than any template has
        // matches none.
        let mut split = [""; MAX_SEGMENTS];
        let mut count = 0;
        for segment in segments(rest) {
            if segment.is_empty() || segment == "." || segment == ".." {
                return None;
            }
            *split.get_mut(count)? = segment;
            count += 1;
        }
        let split = &split[..count];
        if method == Method::Post
            && let Some(&template) = TOKEN_ENDPOINTS.iter().find(|&&template| template == path)
        {
            return Some(Self::new(
                method,
                template,
                Major::None,
                RouteKind::OAuth,
                path.to_owned(),
            ));
        }
        // The generated routes are grouped by their first segment: only
        // the group of the path's top-level resource can match.
        let first = split[0];
        let routes = crate::api::ROUTES;
        let start = routes.partition_point(|&(_, _, parts)| parts[0] < first);
        let length = routes[start..].partition_point(|&(_, _, parts)| parts[0] == first);
        let group = &routes[start..start + length];
        let mut best: Option<(&'static str, &'static [&'static str], usize)> = None;
        for &(candidate, template, parts) in group.iter().chain(crate::monetization::ROUTES) {
            if candidate != method {
                continue;
            }
            if let Some(literals) = match_template(parts, split)
                && best.is_none_or(|(_, _, most)| literals > most)
            {
                best = Some((template, parts, literals));
            }
        }
        let (template, parts, _) = best?;
        let parameters = Parameters::of(parts, split);
        let id = |value: Option<&str>| value.and_then(|value| value.parse::<u64>().ok());
        let major = if let Some(channel) = id(parameters.channel) {
            Major::Channel(channel)
        } else if let Some(guild) = id(parameters.guild) {
            Major::Guild(guild)
        } else if let Some(webhook) = id(parameters.webhook) {
            Major::webhook(webhook, parameters.webhook_token)
        } else if let (Some(application), Some(token)) =
            (id(parameters.application), parameters.interaction_token)
        {
            Major::webhook(application, Some(token))
        } else {
            Major::None
        };
        // As for generated methods: the token in the path authorizes the
        // request, so the bot token is not sent with it.
        // discord: developers/resources/webhook.mdx (token routes need no
        // authentication)
        let kind = if parameters.interaction_token.is_some() {
            RouteKind::Interaction
        } else if parameters.webhook_token.is_some() {
            RouteKind::Webhook
        } else {
            RouteKind::Standard
        };
        Some(Self::new(method, template, major, kind, path.to_owned()))
    }

    /// Every operation that [`recognize`](Self::recognize) knows, as its
    /// method and path template.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::route::{Method, Route};
    ///
    /// assert!(Route::templates().any(|known| known == (Method::Get, "/guilds/{guild_id}")));
    /// ```
    pub fn templates() -> impl Iterator<Item = (Method, &'static str)> {
        crate::api::ROUTES
            .iter()
            .chain(crate::monetization::ROUTES)
            .map(|&(method, template, _)| (method, template))
            .chain(TOKEN_ENDPOINTS.map(|template| (Method::Post, template)))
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
        RouteKey {
            template: self.limited_as.unwrap_or(self.key.template),
            ..self.key
        }
    }

    /// This route with a rate limit identity for the age that the message it
    /// deletes has at `now`: Discord limits deleting new messages, those older
    /// than two weeks and the ones in between apart, on one path. `None` for
    /// every other route, whose identity does not depend on the time.
    // Not a discord: fact; undocumented (discord-api-docs issues 1092 and
    // 1295, the same cases as in discord.py's `delete_message`).
    #[doc(hidden)]
    pub fn __at_age(&self, now: Wall) -> Option<Self> {
        const DELETE: &str = "/channels/{channel_id}/messages/{message_id}";
        if self.key.method != Method::Delete || self.key.template != DELETE {
            return None;
        }
        let id = self.path().rsplit('/').next()?.parse::<u64>().ok()?;
        let age = now
            .checked_duration_since(MessageId::new(id)?.created_at().to_wall())
            .unwrap_or_default();
        let limited_as = if age <= Duration::from_secs(10) {
            "/channels/{channel_id}/messages/{message_id}#new"
        } else if age >= Duration::from_secs(14 * 24 * 60 * 60) {
            "/channels/{channel_id}/messages/{message_id}#old"
        } else {
            return None;
        };
        Some(Self {
            limited_as: Some(limited_as),
            ..self.clone()
        })
    }

    /// Whether this is the first response to an interaction, which Discord
    /// takes for three seconds only.
    pub(crate) fn is_interaction_callback(&self) -> bool {
        self.key.is_interaction_callback()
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

/// A route known to [`Route::recognize`]: method, path template and the
/// template's segments (`["channels", "{channel_id}"]`).
pub(crate) type Template = (Method, &'static str, &'static [&'static str]);

/// The `/`-separated segments of `text`, like `text.split('/')` but with a
/// plain byte scan: the paths are short, and the general string searcher
/// costs more to set up than these scans take.
fn segments(text: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(text);
    std::iter::from_fn(move || {
        let current = rest?;
        match current.bytes().position(|byte| byte == b'/') {
            Some(slash) => {
                rest = Some(&current[slash + 1..]);
                Some(&current[..slash])
            }
            None => {
                rest = None;
                Some(current)
            }
        }
    })
}

/// The token endpoints, which only take `POST`. They are not in the OpenAPI
/// document, and take the client credentials instead of the bot token.
// discord: developers/topics/oauth2.mdx, "OAuth2 URLs" (Token URL, Token
// Revocation URL)
const TOKEN_ENDPOINTS: [&str; 3] = [
    crate::oauth::TOKEN,
    crate::oauth::REVOKE,
    crate::oauth::DEVICE,
];

/// The most segments a route template has; a test checks it.
const MAX_SEGMENTS: usize = 8;

/// The number of literal segments of the template split into `template`
/// when the path split into `path` matches it, or `None`.
///
/// A literal segment must equal the path's segment; a parameter segment
/// (`{name}`) matches any path segment (the caller has rejected empty
/// ones). Templates usually differ from the path in their second or third
/// segment and are rejected there; nothing is allocated.
fn match_template(template: &[&str], path: &[&str]) -> Option<usize> {
    if template.len() != path.len() {
        return None;
    }
    let mut literals = 0;
    for (part, segment) in template.iter().zip(path) {
        if part.starts_with('{') {
            continue;
        }
        if part != segment {
            return None;
        }
        literals += 1;
    }
    Some(literals)
}

/// The path segments of the parameters that decide a recognized route's
/// major parameter and kind.
#[derive(Default)]
struct Parameters<'a> {
    channel: Option<&'a str>,
    guild: Option<&'a str>,
    webhook: Option<&'a str>,
    webhook_token: Option<&'a str>,
    application: Option<&'a str>,
    interaction_token: Option<&'a str>,
}

impl<'a> Parameters<'a> {
    /// The parameters of the path split into `path`, which matches
    /// `template`. A name that appears twice keeps its first segment.
    fn of(template: &[&str], path: &[&'a str]) -> Self {
        let mut parameters = Self::default();
        for (&part, &segment) in template.iter().zip(path) {
            let slot = match part {
                "{channel_id}" => &mut parameters.channel,
                "{guild_id}" => &mut parameters.guild,
                "{webhook_id}" => &mut parameters.webhook,
                "{webhook_token}" => &mut parameters.webhook_token,
                "{application_id}" => &mut parameters.application,
                "{interaction_token}" => &mut parameters.interaction_token,
                _ => continue,
            };
            slot.get_or_insert(segment);
        }
        parameters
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
    fn deleting_a_message_is_limited_by_its_age() {
        let id = MessageId::new(175_928_847_299_117_063).unwrap();
        let sent = id.created_at().to_wall();
        let path = format!("/channels/5/messages/{id}");
        let route = Route::recognize(Method::Delete, &path).unwrap();
        let after = |age: Duration| {
            let aged = route.__at_age(sent.saturating_add(age));
            aged.map(|aged| {
                assert_eq!(aged.to_string(), route.to_string());
                assert_eq!(aged.path(), route.path());
                aged.key().template
            })
        };
        const DAY: Duration = Duration::from_secs(24 * 60 * 60);
        assert!(after(Duration::from_secs(9)).unwrap().ends_with("#new"));
        assert_eq!(after(Duration::from_secs(11)), None);
        assert_eq!(after(DAY * 13), None);
        assert!(after(DAY * 15).unwrap().ends_with("#old"));

        let edit = Route::recognize(Method::Patch, &path).unwrap();
        assert!(edit.__at_age(sent).is_none());
    }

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
            let listed = Route::templates().any(|known| known == (Method::Post, path));
            assert!(listed, "{path} is recognized but not listed");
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

    /// The straightforward matcher `recognize` replaced: every template
    /// split into segments, the path collected into a `Vec`, parameters
    /// found by name. The fast matcher must agree with it everywhere.
    fn recognize_by_splitting(
        method: Method,
        path: &str,
    ) -> Option<(&'static str, Major, RouteKind)> {
        let path = path.split_once('?').map_or(path, |(path, _)| path);
        let segments: Vec<&str> = path.strip_prefix('/')?.split('/').collect();
        if segments
            .iter()
            .any(|s| s.is_empty() || *s == "." || *s == "..")
        {
            return None;
        }
        if method == Method::Post && TOKEN_ENDPOINTS.contains(&path) {
            let route = Route::recognize(method, path)?;
            return Some((route.template(), Major::None, RouteKind::OAuth));
        }
        let mut best: Option<(&'static str, usize)> = None;
        for &(candidate, template, _) in
            crate::api::ROUTES.iter().chain(crate::monetization::ROUTES)
        {
            let parts: Vec<&str> = template.trim_start_matches('/').split('/').collect();
            if candidate != method || parts.len() != segments.len() {
                continue;
            }
            let mut literals = 0;
            let matches = parts.iter().zip(&segments).all(|(part, segment)| {
                part.starts_with('{') || {
                    literals += 1;
                    part == segment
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
        let major = if let Some(channel) = id("channel_id") {
            Major::Channel(channel)
        } else if let Some(guild) = id("guild_id") {
            Major::Guild(guild)
        } else if let Some(webhook) = id("webhook_id") {
            Major::webhook(webhook, parameter("webhook_token"))
        } else if let (Some(application), Some(token)) =
            (id("application_id"), parameter("interaction_token"))
        {
            Major::webhook(application, Some(token))
        } else {
            Major::None
        };
        let kind = if parameter("interaction_token").is_some() {
            RouteKind::Interaction
        } else if parameter("webhook_token").is_some() {
            RouteKind::Webhook
        } else {
            RouteKind::Standard
        };
        Some((template, major, kind))
    }

    #[test]
    fn generated_routes_are_grouped_by_their_first_segment() {
        // `recognize` finds a group by binary search on the first segment
        // and matches the pre-split segments.
        let firsts: Vec<&str> = crate::api::ROUTES
            .iter()
            .map(|&(_, _, parts)| parts[0])
            .collect();
        assert!(firsts.is_sorted(), "{firsts:?}");
        for &(_, template, parts) in crate::api::ROUTES.iter().chain(crate::monetization::ROUTES) {
            assert!(template.starts_with('/'), "{template}");
            assert_eq!(
                parts,
                template[1..].split('/').collect::<Vec<_>>(),
                "{template}"
            );
            assert!(parts.len() <= MAX_SEGMENTS, "{template}");
        }
    }

    #[test]
    fn every_route_is_recognized_as_by_splitting() {
        const METHODS: [Method; 5] = [
            Method::Get,
            Method::Post,
            Method::Put,
            Method::Patch,
            Method::Delete,
        ];
        let routes = crate::api::ROUTES.iter().chain(crate::monetization::ROUTES);
        let mut paths = vec![
            "/oauth2/token".to_owned(),
            "/oauth2/token/revoke".to_owned(),
            "/".to_owned(),
            "".to_owned(),
            "channels".to_owned(),
            "/channels//messages".to_owned(),
            "/channels/../users".to_owned(),
            "/channels/1/.".to_owned(),
            "/users/@me?with_counts=true".to_owned(),
            "/guilds/1/members/2/roles/3/a/b/c/d".to_owned(),
            "/channels/1/messages/2/reactions/x/@me/3/4/5".to_owned(),
        ];
        for (index, &(_, template, _)) in routes.enumerate() {
            // Parameters as IDs, as non-numeric tokens, and as values that
            // look like a literal segment.
            for value in ["7", "aW50ZXJhY3Rpb24", "@me", "messages"] {
                let path: String = template
                    .split('/')
                    .map(|part| if part.starts_with('{') { value } else { part })
                    .collect::<Vec<_>>()
                    .join("/");
                paths.push(path.clone());
                paths.push(format!("{path}?limit={index}"));
                paths.push(format!("{path}/extra"));
                paths.push(format!("{path}/"));
                if let Some((shorter, _)) = path.rsplit_once('/') {
                    paths.push(shorter.to_owned());
                }
                // A literal segment one byte off.
                paths.push(path.replacen('s', "z", 1));
                paths.push(format!("{path}x"));
            }
        }
        for path in &paths {
            for method in METHODS {
                let fast = Route::recognize(method, path)
                    .map(|route| (route.template(), route.major(), route.kind()));
                assert_eq!(
                    fast,
                    recognize_by_splitting(method, path),
                    "{method} {path}"
                );
                if let Some(route) = Route::recognize(method, path) {
                    let without_query = path.split_once('?').map_or(path.as_str(), |(p, _)| p);
                    assert_eq!(route.path(), without_query);
                }
            }
        }
        // Every template is reached by a path made from it.
        for &(method, template, _) in crate::api::ROUTES.iter().chain(crate::monetization::ROUTES) {
            let numbered: String = template
                .split('/')
                .map(|part| if part.starts_with('{') { "7" } else { part })
                .collect::<Vec<_>>()
                .join("/");
            let route = Route::recognize(method, &numbered).expect(template);
            assert_eq!(route.template(), template);
        }
    }

    #[test]
    fn idempotent_methods() {
        assert!(Method::Put.is_idempotent() && !Method::Post.is_idempotent());
        assert_eq!(Method::Patch.to_string(), "PATCH");
    }
}
