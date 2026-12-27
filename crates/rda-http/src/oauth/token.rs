//! OAuth2 credentials and grants: client secrets, access and refresh
//! tokens, scope sets and the result of a token request.

use std::fmt;
use std::time::Duration;

use rda_base::time::Wall;
use rda_model::application::OAuth2Scope;
use rda_model::id::GuildId;
use rda_model::oauth::TokenResponse;
use rda_model::raw::RawValue;
use rda_model::secret::Secret;
use rda_model::timestamp::Timestamp;
use rda_model::webhook::Webhook;

macro_rules! secret_type {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq)]
        pub struct $name(Secret<String>);

        impl $name {
            #[doc = concat!("Wraps a ", stringify!($name), "; surrounding whitespace is removed.")]
            pub fn new(value: impl Into<String>) -> Self {
                let value = Secret::new(value.into());
                Self(Secret::new(value.expose_secret().trim().to_owned()))
            }

            /// The value in clear. Use it only to send it to Discord or to
            /// store it somewhere safe, never for logging.
            pub fn expose_secret(&self) -> &str {
                self.0.expose_secret()
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(***)"))
            }
        }
    };
}

secret_type! {
    /// An application's client secret, from the OAuth2 page of the
    /// Developer Portal: the password of the application on the token
    /// endpoints.
    ///
    /// Load it from the environment or a secrets file, never from source
    /// code. `Debug` hides it and it is wiped from memory on drop.
    ///
    /// ```
    /// use rda_http::oauth::ClientSecret;
    ///
    /// let secret = ClientSecret::new("937it3ow87i4ery69876wqire");
    /// assert_eq!(format!("{secret:?}"), "ClientSecret(***)");
    /// ```
    ClientSecret
}

secret_type! {
    /// A user's OAuth2 access token: sent as `Authorization: Bearer
    /// <token>` by [`OAuthHttp`](super::OAuthHttp) to act on the user's
    /// behalf, within the scopes the user granted.
    ///
    /// Access tokens expire (see [`TokenGrant::expires_at`]); get a new one
    /// with the refresh token. `Debug` hides it and it is wiped from memory
    /// on drop.
    AccessToken
}

secret_type! {
    /// A user's OAuth2 refresh token: exchanged for a new access token with
    /// [`OAuth::refresh`](super::OAuth::refresh) once the access token
    /// expires.
    ///
    /// Discord may return a new refresh token with each refresh; always
    /// store the newest one. `Debug` hides it and it is wiped from memory
    /// on drop.
    RefreshToken
}

/// The OAuth2 scopes an access token was granted.
///
/// Parsed from the space-separated `scope` of a token response; see
/// [`TokenGrant::scopes`]. [`OAuthHttp`](super::OAuthHttp) checks it before
/// sending a request that needs a scope.
///
/// # Examples
///
/// ```
/// use rda_http::oauth::ScopeSet;
/// use rda_model::application::OAuth2Scope;
///
/// let scopes = ScopeSet::parse("identify guilds");
/// assert!(scopes.contains(&OAuth2Scope::Guilds));
/// assert!(!scopes.contains(&OAuth2Scope::Email));
/// assert_eq!(scopes.to_string(), "identify guilds");
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScopeSet(Vec<OAuth2Scope>);

impl ScopeSet {
    /// Parses a space-separated scope list. Empty entries are skipped, as
    /// are repeated scopes; unknown scopes are kept as
    /// [`OAuth2Scope::Unknown`].
    pub fn parse(scopes: &str) -> Self {
        scopes
            .split_ascii_whitespace()
            .map(OAuth2Scope::from_value)
            .collect()
    }

    /// Whether `scope` was granted.
    pub fn contains(&self, scope: &OAuth2Scope) -> bool {
        self.0.contains(scope)
    }

    /// The granted scopes, in the order Discord listed them.
    pub fn iter(&self) -> impl Iterator<Item = &OAuth2Scope> {
        self.0.iter()
    }

    /// The number of granted scopes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether no scope was granted (as when only `bot` was requested).
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl FromIterator<OAuth2Scope> for ScopeSet {
    fn from_iter<I: IntoIterator<Item = OAuth2Scope>>(scopes: I) -> Self {
        let mut set = Vec::new();
        for scope in scopes {
            if !set.contains(&scope) {
                set.push(scope);
            }
        }
        Self(set)
    }
}

/// Space-separated, as Discord writes scope lists.
impl fmt::Display for ScopeSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, scope) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(" ")?;
            }
            f.write_str(scope.value())?;
        }
        Ok(())
    }
}

/// The result of a successful token request: an access token, usually a
/// refresh token, the granted scopes and when the access token expires.
///
/// Returned by [`OAuth::exchange`](super::OAuth::exchange),
/// [`OAuth::refresh`](super::OAuth::refresh) and
/// [`OAuth::client_credentials`](super::OAuth::client_credentials). Store
/// the tokens, the scopes and [`expires_at`](Self::expires_at) to use them
/// later, and restore them with [`new`](Self::new). `Debug` hides the
/// tokens, and shows only the ID and channel of the incoming webhook: its
/// token and URL are credentials that let anyone post with it.
#[derive(Clone, PartialEq)]
pub struct TokenGrant {
    access_token: AccessToken,
    refresh_token: Option<RefreshToken>,
    scopes: ScopeSet,
    expires_at: Wall,
    webhook: Option<Webhook>,
    guild_id: Option<GuildId>,
}

impl TokenGrant {
    /// A grant restored from storage: the tokens, the granted scopes and
    /// the access token's expiry.
    pub fn new(
        access_token: AccessToken,
        refresh_token: Option<RefreshToken>,
        scopes: ScopeSet,
        expires_at: impl Into<Wall>,
    ) -> Self {
        Self {
            access_token,
            refresh_token,
            scopes,
            expires_at: expires_at.into(),
            webhook: None,
            guild_id: None,
        }
    }

    /// The grant described by a token endpoint `response`; the expiry is
    /// counted from `issued_at`.
    ///
    /// Pass the time the request was sent rather than when the answer
    /// arrived: Discord counts `expires_in` from its answer, so an earlier
    /// start only makes the grant expire a little early, never after the
    /// token. [`OAuth`](super::OAuth)'s requests do this.
    ///
    /// The grant's refresh token is the response's, if any; to keep the
    /// refresh token a refresh was sent with when the response has none,
    /// chain [`or_refresh_token`](Self::or_refresh_token).
    pub fn from_response(response: TokenResponse, issued_at: Wall) -> Self {
        let guild_id = response
            .guild
            .as_ref()
            .and_then(|guild| guild.get("id"))
            .and_then(RawValue::as_str)
            .and_then(|id| id.parse().ok())
            .and_then(GuildId::new);
        Self {
            access_token: AccessToken::new(response.access_token.expose_secret().as_str()),
            refresh_token: response
                .refresh_token
                .as_ref()
                .map(|token| RefreshToken::new(token.expose_secret().as_str())),
            scopes: ScopeSet::parse(&response.scope),
            expires_at: issued_at.saturating_add(Duration::from_secs(response.expires_in)),
            webhook: response.webhook.and_then(|webhook| {
                webhook
                    .into_typed::<Webhook>()
                    .inspect_err(|error| {
                        tracing::warn!(%error, "the webhook of the token response could not be read");
                    })
                    .ok()
            }),
            guild_id,
        }
    }

    /// This grant, with `previous` as its refresh token when it has none.
    ///
    /// A refresh response may leave out the refresh token, and then the
    /// one the refresh was sent with stays valid (RFC 6749, section 6:
    /// the server *may* issue a new one). Merge it in so that the grant
    /// you store can be refreshed again; a refresh token in the response
    /// replaces `previous`. [`OAuth::refresh`](super::OAuth::refresh) does
    /// this already; use it when you build grants with
    /// [`from_response`](Self::from_response) yourself.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_base::time::Wall;
    /// use rda_http::oauth::{AccessToken, RefreshToken, ScopeSet, TokenGrant};
    ///
    /// let refreshed = TokenGrant::new(AccessToken::new("new"), None, ScopeSet::default(), Wall::UNIX_EPOCH);
    /// let kept = refreshed.or_refresh_token(&RefreshToken::new("old"));
    /// assert_eq!(kept.refresh_token().unwrap().expose_secret(), "old");
    /// ```
    #[must_use]
    pub fn or_refresh_token(mut self, previous: &RefreshToken) -> Self {
        if self.refresh_token.is_none() {
            self.refresh_token = Some(previous.clone());
        }
        self
    }

    /// The access token, for [`OAuthHttp`](super::OAuthHttp).
    pub fn access_token(&self) -> &AccessToken {
        &self.access_token
    }

    /// The refresh token; `None` for the client credentials grant, whose
    /// token cannot be refreshed (request a new one instead).
    pub fn refresh_token(&self) -> Option<&RefreshToken> {
        self.refresh_token.as_ref()
    }

    /// The scopes the user granted. They can be fewer than requested.
    pub fn scopes(&self) -> &ScopeSet {
        &self.scopes
    }

    /// When the access token expires.
    pub fn expires_at(&self) -> Timestamp {
        Timestamp::saturating_from_wall(self.expires_at)
    }

    /// Whether the access token expires within `margin` of `now`. Refresh
    /// it before using it when this is true; a margin of a minute or so
    /// covers clock skew and the request's own time in flight.
    ///
    /// Pass the time from your [`Clock`](rda_base::time::Clock), for
    /// example the one of the [`Http`](crate::client::Http) client.
    pub fn expires_within(&self, now: impl Into<Wall>, margin: Duration) -> bool {
        now.into().saturating_add(margin) >= self.expires_at
    }

    /// The webhook created by the `webhook.incoming` scope; store its ID
    /// and token to post with it.
    pub fn webhook(&self) -> Option<&Webhook> {
        self.webhook.as_ref()
    }

    /// The server the bot was added to, when the authorization included the
    /// `bot` scope.
    pub fn guild_id(&self) -> Option<GuildId> {
        self.guild_id
    }
}

impl fmt::Debug for TokenGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenGrant")
            .field("access_token", &self.access_token)
            .field("refresh_token", &self.refresh_token)
            .field("scopes", &self.scopes)
            .field("expires_at", &self.expires_at)
            .field("webhook", &self.webhook.as_ref().map(RedactedWebhook))
            .field("guild_id", &self.guild_id)
            .finish()
    }
}

/// Prints a webhook's ID and channel, never its token or URL.
struct RedactedWebhook<'a>(&'a Webhook);

impl fmt::Debug for RedactedWebhook<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (id, channel_id) = match self.0 {
            Webhook::GuildIncoming(webhook) => (Some(webhook.id), webhook.channel_id),
            Webhook::ApplicationIncoming(webhook) => (Some(webhook.id), webhook.channel_id),
            Webhook::ChannelFollower(webhook) => (Some(webhook.id), webhook.channel_id),
            _ => (None, None),
        };
        f.debug_struct("Webhook")
            .field("id", &id)
            .field("channel_id", &channel_id)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rda_model::json::FromJson as _;

    #[test]
    fn scope_sets_parse_dedupe_and_print() {
        let scopes = ScopeSet::parse("  identify  guilds identify custom.scope ");
        assert_eq!(scopes.len(), 3);
        assert!(scopes.contains(&OAuth2Scope::from_value("custom.scope")));
        assert_eq!(scopes.to_string(), "identify guilds custom.scope");
        assert!(ScopeSet::parse("").is_empty());
    }

    #[test]
    fn secrets_are_trimmed_and_hidden() {
        let token = AccessToken::new(" abc \n");
        assert_eq!(token.expose_secret(), "abc");
        assert_eq!(format!("{token:?}"), "AccessToken(***)");
        assert_eq!(format!("{:?}", RefreshToken::new("x")), "RefreshToken(***)");
    }

    #[test]
    fn incoming_webhook_grants_carry_the_webhook() {
        // discord: developers/topics/oauth2.mdx, "Webhook Token Response Example"
        let mut body =
            br#"{"token_type": "Bearer", "access_token": "GNaVzEtATqdh173tNHEXY9ZYAuhiYxvy",
            "scope": "webhook.incoming", "expires_in": 604800,
            "refresh_token": "PvPL7ELyMDc1836457XCDh1Y8jPbRm",
            "webhook": {"application_id": "310954232226357250", "name": "testwebhook",
                "url": "https://discord.com/api/webhooks/347114750880120863/kKDdjXa1g9tKNs0",
                "channel_id": "345626669224982402", "token": "kKDdjXa1g9tKNs0", "type": 1,
                "avatar": null, "guild_id": "290926792226357250", "id": "347114750880120863"}}"#
                .to_vec();
        let response = TokenResponse::from_json(&mut body).unwrap();
        let grant = TokenGrant::from_response(response, Wall::UNIX_EPOCH);
        assert!(grant.webhook().is_some());
        // The webhook's token and URL let anyone post with it.
        let debug = format!("{grant:?}");
        assert!(!debug.contains("kKDdjXa1g9tKNs0"), "{debug}");
        assert!(!debug.contains("discord.com/api/webhooks"), "{debug}");
        assert!(
            !debug.contains("GNaVzEtATqdh173tNHEXY9ZYAuhiYxvy"),
            "{debug}"
        );
        assert!(debug.contains("347114750880120863"), "{debug}");
        assert!(debug.contains("345626669224982402"), "{debug}");
    }

    #[test]
    fn a_refresh_token_is_kept_only_when_the_response_has_none() {
        let parse = |body: &str| {
            let response = TokenResponse::from_json(&mut body.as_bytes().to_vec()).unwrap();
            TokenGrant::from_response(response, Wall::UNIX_EPOCH)
        };
        let old = RefreshToken::new("old-refresh");
        let without = parse(
            r#"{"access_token": "a", "token_type": "Bearer", "expires_in": 60, "scope": "identify"}"#,
        );
        assert_eq!(without.or_refresh_token(&old).refresh_token(), Some(&old));
        let with = parse(
            r#"{"access_token": "a", "token_type": "Bearer", "expires_in": 60,
            "refresh_token": "new-refresh", "scope": "identify"}"#,
        );
        assert_eq!(
            with.or_refresh_token(&old)
                .refresh_token()
                .unwrap()
                .expose_secret(),
            "new-refresh"
        );
    }

    #[test]
    fn grants_count_the_expiry_from_the_response() {
        let mut body = br#"{"access_token": "access", "token_type": "Bearer",
            "expires_in": 604800, "refresh_token": "refresh", "scope": "identify",
            "guild": {"id": "290926798626357250"}}"#
            .to_vec();
        let response = TokenResponse::from_json(&mut body).unwrap();
        let grant = TokenGrant::from_response(response, Wall::from_unix_millis(1_000));
        assert_eq!(grant.access_token().expose_secret(), "access");
        assert_eq!(grant.refresh_token().unwrap().expose_secret(), "refresh");
        assert_eq!(
            grant.expires_at().to_wall(),
            Wall::from_unix_millis(604_801_000)
        );
        assert_eq!(grant.guild_id().map(GuildId::get), Some(290926798626357250));
        let almost = Wall::from_unix_millis(604_700_000);
        assert!(!grant.expires_within(almost, Duration::from_secs(60)));
        assert!(grant.expires_within(almost, Duration::from_secs(101)));
        let debug = format!("{grant:?}");
        assert!(
            !debug.contains("access\"") && !debug.contains("refresh\""),
            "{debug}"
        );
    }
}
