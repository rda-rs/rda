//! OAuth2 protocol support: authorization URLs, PKCE, redirect checks, the
//! token endpoints and requests made with a user's access token.
//!
//! [`AuthorizationUrl`] builds the link a user opens to authorize an
//! application: the bot invite link that adds a bot to a server, an install
//! link for user-installed commands, or the first step of the authorization
//! code grant that lets an application act on a user's behalf.
//!
//! For the authorization code grant, the rest of the flow is:
//!
//! 1. Make a `state` ([`state_from_random_bytes`]) and, for PKCE, a
//!    [`CodeVerifier`]; store both with the user's session and put them into
//!    the URL ([`AuthorizationUrl::state`], [`AuthorizationUrl::pkce`]).
//! 2. When Discord redirects the user back, read the query string with
//!    [`Redirect::from_query`] and check it with [`Redirect::verify`], which
//!    compares the `state` and the issuer and returns the
//!    [`AuthorizationCode`].
//! 3. Exchange the code for a [`TokenGrant`] with [`OAuth::exchange`];
//!    refresh it later with [`OAuth::refresh`].
//! 4. Act as the user with [`OAuthHttp`], which sends the access token and
//!    checks the granted scopes before each request.
//!
//! A program without a browser or a redirect address, such as a command line
//! tool, logs a user in with a code instead: [`OAuth::device_code`].
//!
//! Linked roles use the same pieces: register the application's
//! [`RoleConnectionMetadata`] with the bot token, then store each user's
//! [`RoleConnection`] with their access token.
//!
//! The builder checks the parameters that Discord's documentation makes
//! checkable before you send anyone to the link, such as bot-only parameters
//! without the `bot` scope or a user-data scope without a `response_type`,
//! and [`build`](AuthorizationUrl::build) reports those mistakes as an
//! [`AuthorizationUrlError`].
//!
//! # Examples
//!
//! A bot invite link with the permissions the bot needs:
//!
//! ```
//! use rda_http::oauth::AuthorizationUrl;
//! use rda_model::id::{ApplicationId, GuildId};
//! use rda_model::permissions::Permissions;
//!
//! let app = ApplicationId::new(157730590492196864).unwrap();
//! let url = AuthorizationUrl::bot(app)
//!     .permissions(Permissions::SEND_MESSAGES | Permissions::EMBED_LINKS)
//!     .build()?;
//! assert_eq!(
//!     url,
//!     "https://discord.com/oauth2/authorize?client_id=157730590492196864\
//!      &scope=bot&permissions=18432"
//! );
//! # Ok::<(), rda_http::oauth::AuthorizationUrlError>(())
//! ```
//!
//! The authorization code grant, with a `state` that protects against
//! cross-site request forgery:
//!
//! ```
//! use rda_http::oauth::{AuthorizationUrl, Prompt};
//! use rda_model::application::OAuth2Scope;
//! use rda_model::id::ApplicationId;
//!
//! let app = ApplicationId::new(157730590492196864).unwrap();
//! let url = AuthorizationUrl::code(app)
//!     .scopes([OAuth2Scope::Identify, OAuth2Scope::GuildsJoin])
//!     .redirect_uri("https://example.com/callback")
//!     .state("15773059ghq9183habn")
//!     .prompt(Prompt::Consent)
//!     .build()?;
//! assert_eq!(
//!     url,
//!     "https://discord.com/oauth2/authorize?client_id=157730590492196864\
//!      &response_type=code&scope=identify%20guilds.join\
//!      &redirect_uri=https%3A%2F%2Fexample.com%2Fcallback\
//!      &state=15773059ghq9183habn&prompt=consent"
//! );
//! # Ok::<(), rda_http::oauth::AuthorizationUrlError>(())
//! ```

use std::fmt::{self, Write as _};

use rda_model::application::{ApplicationIntegrationType, OAuth2Scope};
use rda_model::id::{ApplicationId, GuildId};
use rda_model::permissions::Permissions;

use crate::request::encode;

mod bearer;
mod client;
mod device;
mod linked_roles;
mod pkce;
mod redirect;
mod token;

pub use bearer::{BearerRequest, ListLobbyMessages, ListMyGuilds, OAuthHttp};
pub(crate) use client::{DEVICE, REVOKE, TOKEN};
pub use client::{ExchangeCode, OAuth, OAuthBuilder, TokenError, TokenRequest};
pub use device::{DeviceCode, DeviceCodeRequest, DeviceLoginError};
pub use linked_roles::{
    LinkedRolesError, RoleConnection, RoleConnectionMetadata, validate_records,
};

pub use pkce::{
    CODE_VERIFIER_RANDOM_BYTES, CodeVerifier, InvalidCodeVerifier, state_from_random_bytes,
};
pub(crate) use pkce::{base64, sha256};
pub use redirect::{AuthorizationCode, ISSUER, Redirect, RedirectError};
pub use token::{AccessToken, ClientSecret, RefreshToken, ScopeSet, TokenGrant};

/// Discord's base authorization URL, the page where users authorize an
/// application.
// discord: developers/topics/oauth2.mdx, "OAuth2 URLs" (Base authorization URL)
pub const AUTHORIZATION_URL: &str = "https://discord.com/oauth2/authorize";

/// The length of an S256 PKCE code challenge: an unpadded base64url SHA-256
/// digest (RFC 7636, section 4.2).
const CODE_CHALLENGE_LEN: usize = 43;

/// What Discord returns to the redirect URI when the user accepts: the
/// `response_type` parameter.
// discord: developers/topics/oauth2.mdx, "Authorization Code Grant" and
// "Implicit Grant" (response_type=code / response_type=token)
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ResponseType {
    /// An authorization `code` in the query string, to be exchanged for an
    /// access token (`code`). Use this for anything beyond a quick prototype.
    Code,
    /// The access token itself in the URL fragment (`token`): the implicit
    /// grant. Discord does not recommend it outside prototypes: the token can
    /// leak through browser history and logs, and there is no refresh token.
    /// The `role_connections.write` scope cannot be used with it.
    Token,
}

impl ResponseType {
    /// The value Discord uses in the URL, such as `"code"`.
    pub const fn value(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Token => "token",
        }
    }
}

/// How the authorization page treats a user who already authorized the
/// application with the requested scopes: the `prompt` parameter.
///
/// It has no effect on passthrough scopes such as `bot` and
/// `webhook.incoming`; those always show the authorization page.
// discord: developers/topics/oauth2.mdx, "Authorization Code Grant" (prompt)
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Prompt {
    /// Ask the user to approve the authorization again (`consent`).
    Consent,
    /// Skip the authorization page and redirect straight back when the user
    /// already authorized these scopes (`none`).
    None,
}

impl Prompt {
    /// The value Discord uses in the URL, such as `"consent"`.
    pub const fn value(self) -> &'static str {
        match self {
            Self::Consent => "consent",
            Self::None => "none",
        }
    }
}

/// A builder for a Discord OAuth2 authorization URL.
///
/// Start from [`bot`](Self::bot) for a bot invite link,
/// [`code`](Self::code) for the authorization code grant, or
/// [`new`](Self::new) to set every parameter yourself. Add parameters with the
/// builder methods, then call [`build`](Self::build) to check them and get
/// the URL.
///
/// A link with only the client ID (optionally with
/// [`permissions`](Self::permissions), [`guild`](Self::guild) and
/// [`disable_guild_select`](Self::disable_guild_select)) uses the default
/// install settings from the Developer Portal; adding scopes, an
/// [`integration_type`](Self::integration_type) or a
/// [`redirect_uri`](Self::redirect_uri) overrides them.
///
/// # Examples
///
/// A link that installs the application's commands to the user's account:
///
/// ```
/// use rda_http::oauth::AuthorizationUrl;
/// use rda_model::application::{ApplicationIntegrationType, OAuth2Scope};
/// use rda_model::id::ApplicationId;
///
/// let app = ApplicationId::new(157730590492196864).unwrap();
/// let url = AuthorizationUrl::new(app)
///     .scope(OAuth2Scope::ApplicationsCommands)
///     .integration_type(ApplicationIntegrationType::UserInstall)
///     .build()?;
/// assert!(url.ends_with("scope=applications.commands&integration_type=1"));
/// # Ok::<(), rda_http::oauth::AuthorizationUrlError>(())
/// ```
// discord: developers/topics/oauth2.mdx, "Authorization Code Grant" and
// "Bot Authorization Flow" (parameters)
#[derive(Clone, PartialEq, Eq)]
#[must_use = "call `build` to get the URL"]
pub struct AuthorizationUrl {
    client_id: ApplicationId,
    response_type: Option<ResponseType>,
    scopes: Vec<OAuth2Scope>,
    permissions: Option<Permissions>,
    guild_id: Option<GuildId>,
    disable_guild_select: bool,
    integration_type: Option<ApplicationIntegrationType>,
    redirect_uri: Option<String>,
    state: Option<String>,
    prompt: Option<Prompt>,
    code_challenge: Option<String>,
}

// Without the `state`, which is a secret of the user's session.
impl fmt::Debug for AuthorizationUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthorizationUrl")
            .field("client_id", &self.client_id)
            .field("response_type", &self.response_type)
            .field("scopes", &self.scopes)
            .field("permissions", &self.permissions)
            .field("guild_id", &self.guild_id)
            .field("disable_guild_select", &self.disable_guild_select)
            .field("integration_type", &self.integration_type)
            .field("redirect_uri", &self.redirect_uri)
            .field("state", &self.state.as_ref().map(|_| "***"))
            .field("prompt", &self.prompt)
            .field("code_challenge", &self.code_challenge)
            .finish()
    }
}

impl AuthorizationUrl {
    /// An authorization URL for the application `client_id` with no other
    /// parameters. On its own it opens the default install link configured
    /// in the Developer Portal.
    pub fn new(client_id: ApplicationId) -> Self {
        Self {
            client_id,
            response_type: None,
            scopes: Vec::new(),
            permissions: None,
            guild_id: None,
            disable_guild_select: false,
            integration_type: None,
            redirect_uri: None,
            state: None,
            prompt: None,
            code_challenge: None,
        }
    }

    /// A bot invite link: the `bot` scope, which adds the application's bot
    /// to the server the user picks. The `bot` scope includes
    /// `applications.commands`.
    ///
    /// Add [`permissions`](Self::permissions) for the permissions the bot
    /// needs; [`guild`](Self::guild) preselects a server.
    pub fn bot(client_id: ApplicationId) -> Self {
        Self::new(client_id).scope(OAuth2Scope::Bot)
    }

    /// The authorization code grant: `response_type=code`. On acceptance,
    /// Discord redirects the user to the redirect URI with a `code` to
    /// exchange for an access token.
    ///
    /// Add the scopes you need; set a [`state`](Self::state) to protect the
    /// flow against cross-site request forgery.
    pub fn code(client_id: ApplicationId) -> Self {
        Self::new(client_id).response_type(ResponseType::Code)
    }

    /// Sets what Discord returns to the redirect URI (`response_type`).
    ///
    /// Required when the scopes include anything beyond `bot` and
    /// `applications.commands`. [`code`](Self::code) sets it to
    /// [`ResponseType::Code`].
    pub fn response_type(mut self, response_type: ResponseType) -> Self {
        self.response_type = Some(response_type);
        self
    }

    /// Adds a scope. Adding a scope twice has no effect.
    ///
    /// Scopes this version of RDA does not know can be passed as
    /// `OAuth2Scope::from_value("...")`.
    pub fn scope(mut self, scope: OAuth2Scope) -> Self {
        if !self.scopes.contains(&scope) {
            self.scopes.push(scope);
        }
        self
    }

    /// Adds several scopes, skipping ones already added.
    pub fn scopes(self, scopes: impl IntoIterator<Item = OAuth2Scope>) -> Self {
        scopes.into_iter().fold(self, Self::scope)
    }

    /// Sets the permissions requested for the bot (`permissions`). The user
    /// can untick them on the authorization page.
    ///
    /// Requires the `bot` scope, unless the link has no scopes and uses the
    /// default install settings.
    pub fn permissions(mut self, permissions: Permissions) -> Self {
        self.permissions = Some(permissions);
        self
    }

    /// Preselects a server in the authorization page's server picker
    /// (`guild_id`), if the user may add the application there.
    ///
    /// Requires the `bot` or `applications.commands` scope, unless the link
    /// has no scopes and uses the default install settings.
    pub fn guild(mut self, guild_id: GuildId) -> Self {
        self.guild_id = Some(guild_id);
        self
    }

    /// Stops the user from picking a different server than the one set with
    /// [`guild`](Self::guild) (`disable_guild_select=true`).
    pub fn disable_guild_select(self) -> Self {
        self.disable_guild_select_if(true)
    }

    /// Locks the server choice like
    /// [`disable_guild_select`](Self::disable_guild_select) if `condition`
    /// is true and lets the user pick another server if it is false.
    pub fn disable_guild_select_if(mut self, condition: bool) -> Self {
        self.disable_guild_select = condition;
        self
    }

    /// Sets where the application is installed (`integration_type`): to a
    /// server or to the user's account.
    ///
    /// Only has an effect when the scopes include `applications.commands`
    /// (which `bot` includes). The application must support the installation
    /// context in the Developer Portal.
    pub fn integration_type(mut self, integration_type: ApplicationIntegrationType) -> Self {
        self.integration_type = Some(integration_type);
        self
    }

    /// Sets the URI Discord redirects the user to (`redirect_uri`). It must be
    /// one of the redirect URIs registered for the application; without it,
    /// Discord uses the first registered one.
    pub fn redirect_uri(mut self, redirect_uri: impl Into<String>) -> Self {
        self.redirect_uri = Some(redirect_uri.into());
        self
    }

    /// Sets the `state` value Discord returns to the redirect URI unchanged.
    ///
    /// Use a value that is unique to the user's request and check it in the
    /// redirect, so that nobody can make a user complete an authorization
    /// they did not start (cross-site request forgery).
    pub fn state(mut self, state: impl Into<String>) -> Self {
        self.state = Some(state.into());
        self
    }

    /// Sets how users who already authorized the application are treated
    /// (`prompt`).
    pub fn prompt(mut self, prompt: Prompt) -> Self {
        self.prompt = Some(prompt);
        self
    }

    /// Sets a PKCE code challenge (`code_challenge`, with
    /// `code_challenge_method=S256`).
    ///
    /// `challenge` is the unpadded base64url encoding of the SHA-256 digest
    /// of a random code verifier (RFC 7636); the verifier is sent later with
    /// the code exchange. Requires [`ResponseType::Code`].
    pub fn code_challenge(mut self, challenge: impl Into<String>) -> Self {
        self.code_challenge = Some(challenge.into());
        self
    }

    /// Protects the authorization with PKCE: sets the S256 challenge of
    /// `verifier`. Keep the verifier and send it with the code exchange.
    /// Requires [`ResponseType::Code`].
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::oauth::{AuthorizationUrl, CodeVerifier};
    /// use rda_model::application::OAuth2Scope;
    /// use rda_model::id::ApplicationId;
    ///
    /// # let random_bytes = [7; 32];
    /// let verifier = CodeVerifier::from_random_bytes(random_bytes);
    /// let url = AuthorizationUrl::code(ApplicationId::new(157730590492196864).unwrap())
    ///     .scope(OAuth2Scope::Identify)
    ///     .pkce(&verifier)
    ///     .build()?;
    /// assert!(url.ends_with("&code_challenge_method=S256"));
    /// # Ok::<(), rda_http::oauth::AuthorizationUrlError>(())
    /// ```
    pub fn pkce(self, verifier: &CodeVerifier) -> Self {
        self.code_challenge(verifier.challenge())
    }

    /// Checks the parameters and returns the URL.
    ///
    /// # Errors
    ///
    /// Returns an [`AuthorizationUrlError`] when the parameters cannot work
    /// together; each variant says which rule was broken.
    pub fn build(&self) -> Result<String, AuthorizationUrlError> {
        self.validate()?;

        let mut url = format!("{AUTHORIZATION_URL}?client_id={}", self.client_id);
        if let Some(response_type) = self.response_type {
            push_raw(&mut url, "response_type", response_type.value());
        }
        if !self.scopes.is_empty() {
            // discord: developers/topics/oauth2.mdx, "Authorization URL
            // Example" (scopes separated by url-encoded spaces, `%20`)
            url.push_str("&scope=");
            for (index, scope) in self.scopes.iter().enumerate() {
                if index > 0 {
                    url.push_str("%20");
                }
                encode(&mut url, scope.value());
            }
        }
        if let Some(permissions) = self.permissions {
            push_raw(&mut url, "permissions", permissions.bits());
        }
        if let Some(guild_id) = self.guild_id {
            push_raw(&mut url, "guild_id", guild_id);
        }
        if self.disable_guild_select {
            push_raw(&mut url, "disable_guild_select", "true");
        }
        if let Some(integration_type) = &self.integration_type {
            push_raw(&mut url, "integration_type", integration_type.value());
        }
        if let Some(redirect_uri) = &self.redirect_uri {
            push_encoded(&mut url, "redirect_uri", redirect_uri);
        }
        if let Some(state) = &self.state {
            push_encoded(&mut url, "state", state);
        }
        if let Some(prompt) = self.prompt {
            push_raw(&mut url, "prompt", prompt.value());
        }
        if let Some(challenge) = &self.code_challenge {
            push_encoded(&mut url, "code_challenge", challenge);
            push_raw(&mut url, "code_challenge_method", "S256");
        }
        Ok(url)
    }

    /// Whether the link asks for `scope`.
    pub fn has_scope(&self, scope: &OAuth2Scope) -> bool {
        self.scopes.contains(scope)
    }

    fn validate(&self) -> Result<(), AuthorizationUrlError> {
        if let Some(scope) = self
            .scopes
            .iter()
            .find(|scope| !is_scope_token(scope.value()))
        {
            return Err(AuthorizationUrlError::InvalidScope {
                scope: scope.clone(),
            });
        }

        if self.scopes.is_empty() {
            // Only the default install link works without scopes.
            // discord: developers/topics/oauth2.mdx, "Bot Authorization Flow"
            let grant_parameter = [
                (self.response_type.is_some(), "response_type"),
                (self.integration_type.is_some(), "integration_type"),
                (self.redirect_uri.is_some(), "redirect_uri"),
                (self.state.is_some(), "state"),
                (self.prompt.is_some(), "prompt"),
                (self.code_challenge.is_some(), "code_challenge"),
            ]
            .into_iter()
            .find_map(|(set, name)| set.then_some(name));
            if let Some(parameter) = grant_parameter {
                return Err(AuthorizationUrlError::NoScopes { parameter });
            }
        } else {
            // discord: developers/topics/oauth2.mdx, "Bot Auth Parameters"
            let bot = self.has_scope(&OAuth2Scope::Bot);
            let commands = bot || self.has_scope(&OAuth2Scope::ApplicationsCommands);
            if self.permissions.is_some() && !bot {
                return Err(AuthorizationUrlError::MissingBotScope {
                    parameter: "permissions",
                });
            }
            if self.guild_id.is_some() && !commands {
                return Err(AuthorizationUrlError::MissingBotScope {
                    parameter: "guild_id",
                });
            }
        }

        if self.disable_guild_select && self.guild_id.is_none() {
            return Err(AuthorizationUrlError::GuildSelectWithoutGuild);
        }

        // discord: developers/topics/oauth2.mdx, "Advanced Bot Authorization"
        // (scopes outside `bot` and `applications.commands` need response_type)
        if self.response_type.is_none()
            && let Some(scope) = self.scopes.iter().find(|scope| {
                !matches!(scope, OAuth2Scope::Bot | OAuth2Scope::ApplicationsCommands)
            })
        {
            return Err(AuthorizationUrlError::MissingResponseType {
                scope: scope.clone(),
            });
        }

        // discord: developers/topics/oauth2.mdx, "OAuth2 Scopes" (note below
        // the table: no `role_connections.write` with the implicit grant)
        if self.response_type == Some(ResponseType::Token)
            && self.has_scope(&OAuth2Scope::RoleConnectionsWrite)
        {
            return Err(AuthorizationUrlError::ScopeNotAllowedWithImplicitGrant {
                scope: OAuth2Scope::RoleConnectionsWrite,
            });
        }

        // discord: developers/topics/oauth2.mdx, "Authorization Code Grant
        // with PKCE": "The `role_connections.write` scope cannot be
        // requested with PKCE, even if you also use a client secret."
        if self.code_challenge.is_some() && self.has_scope(&OAuth2Scope::RoleConnectionsWrite) {
            return Err(AuthorizationUrlError::ScopeNotAllowedWithPkce {
                scope: OAuth2Scope::RoleConnectionsWrite,
            });
        }

        if let Some(challenge) = &self.code_challenge {
            if self.response_type != Some(ResponseType::Code) {
                return Err(AuthorizationUrlError::CodeChallengeWithoutCodeGrant);
            }
            let valid = challenge.len() == CODE_CHALLENGE_LEN
                && challenge
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
            if !valid {
                return Err(AuthorizationUrlError::InvalidCodeChallenge);
            }
        }
        Ok(())
    }
}

/// Whether `scope` is a valid OAuth2 scope token: non-empty, printable ASCII
/// without spaces, `"` or `\` (RFC 6749, section 3.3). Anything else would
/// split or corrupt the space-separated scope list.
fn is_scope_token(scope: &str) -> bool {
    !scope.is_empty()
        && scope
            .bytes()
            .all(|byte| matches!(byte, 0x21 | 0x23..=0x5B | 0x5D..=0x7E))
}

/// Appends `&name=value` for a value that never needs escaping.
fn push_raw(url: &mut String, name: &str, value: impl fmt::Display) {
    // Writing to a String cannot fail.
    let _ = write!(url, "&{name}={value}");
}

/// Appends `&name=value`, percent-encoding `value`.
fn push_encoded(url: &mut String, name: &str, value: &str) {
    let _ = write!(url, "&{name}=");
    encode(url, value);
}

/// The error returned by [`AuthorizationUrl::build`] when the parameters
/// cannot work together.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AuthorizationUrlError {
    /// A scope is empty or contains a character that is not allowed in a
    /// scope, such as a space. Only possible with
    /// `OAuth2Scope::from_value`.
    #[non_exhaustive]
    InvalidScope {
        /// The rejected scope.
        scope: OAuth2Scope,
    },
    /// A parameter that needs scopes was set, but no scope was added. Only a
    /// bare install link (client ID, permissions, server) works without
    /// scopes.
    #[non_exhaustive]
    NoScopes {
        /// The parameter that needs scopes, such as `"redirect_uri"`.
        parameter: &'static str,
    },
    /// A bot install parameter was set without the scope it belongs to:
    /// `permissions` needs `bot`, `guild_id` needs `bot` or
    /// `applications.commands`.
    #[non_exhaustive]
    MissingBotScope {
        /// The parameter, such as `"permissions"`.
        parameter: &'static str,
    },
    /// `disable_guild_select` was set without a server to preselect.
    GuildSelectWithoutGuild,
    /// A scope beyond `bot` and `applications.commands` was requested without
    /// a `response_type`.
    #[non_exhaustive]
    MissingResponseType {
        /// The first scope that needs a response type.
        scope: OAuth2Scope,
    },
    /// A scope that Discord does not allow with the implicit grant
    /// ([`ResponseType::Token`]) was requested.
    #[non_exhaustive]
    ScopeNotAllowedWithImplicitGrant {
        /// The scope, such as `"role_connections.write"`.
        scope: OAuth2Scope,
    },
    /// A scope that Discord does not allow with PKCE was requested together
    /// with a code challenge. Leave the challenge out; the code exchange then
    /// needs the client secret.
    #[non_exhaustive]
    ScopeNotAllowedWithPkce {
        /// The scope, such as `"role_connections.write"`.
        scope: OAuth2Scope,
    },
    /// A PKCE code challenge was set without [`ResponseType::Code`].
    CodeChallengeWithoutCodeGrant,
    /// The PKCE code challenge is not 43 base64url characters, the length of
    /// an unpadded S256 challenge.
    InvalidCodeChallenge,
}

impl fmt::Display for AuthorizationUrlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidScope { scope } => write!(
                f,
                "invalid OAuth2 scope {:?}: a scope cannot be empty or contain \
                 spaces, quotes or backslashes",
                scope.value()
            ),
            Self::NoScopes { parameter } => write!(
                f,
                "`{parameter}` needs at least one scope; add one with `scope` or `scopes`"
            ),
            Self::MissingBotScope {
                parameter: "permissions",
            } => f.write_str(
                "`permissions` only applies to the `bot` scope; add `OAuth2Scope::Bot` \
                 or remove the permissions",
            ),
            Self::MissingBotScope { parameter } => write!(
                f,
                "`{parameter}` only applies to the `bot` or `applications.commands` \
                 scope; add one of them or remove `{parameter}`"
            ),
            Self::GuildSelectWithoutGuild => f.write_str(
                "`disable_guild_select` needs a server to preselect; set one with `guild`",
            ),
            Self::MissingResponseType { scope } => write!(
                f,
                "the `{}` scope needs a response type; use `AuthorizationUrl::code` \
                 or set `response_type`",
                scope.value()
            ),
            Self::ScopeNotAllowedWithImplicitGrant { scope } => write!(
                f,
                "Discord does not allow the `{}` scope with the implicit grant; \
                 use `ResponseType::Code`",
                scope.value()
            ),
            Self::ScopeNotAllowedWithPkce { scope } => write!(
                f,
                "Discord does not allow the `{}` scope with PKCE; leave out the code \
                 challenge and exchange the code with the client secret",
                scope.value()
            ),
            Self::CodeChallengeWithoutCodeGrant => f.write_str(
                "a PKCE code challenge only works with the authorization code grant; \
                 set `ResponseType::Code`",
            ),
            Self::InvalidCodeChallenge => write!(
                f,
                "invalid PKCE code challenge: expected {CODE_CHALLENGE_LEN} base64url \
                 characters (the unpadded SHA-256 digest of the code verifier)"
            ),
        }
    }
}

impl std::error::Error for AuthorizationUrlError {}

#[cfg(test)]
mod tests;
