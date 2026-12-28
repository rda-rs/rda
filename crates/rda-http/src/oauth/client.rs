//! [`OAuth`]: the application's side of the token endpoints: code exchange,
//! refresh, client credentials and revocation.

use std::fmt;
use std::future::IntoFuture;
use std::sync::Arc;

use http::HeaderValue;
use rda_base::rt::{BoxFuture, Runtime, TaskHandle};
use rda_base::time::Clock;
use rda_model::application::{ApplicationIdentityProviderAuthType, OAuth2Scope};
use rda_model::id::ApplicationId;
use rda_model::oauth::TokenResponse;
use rda_model::secret::Secret;

use super::pkce::base64;
use super::{
    AccessToken, AuthorizationCode, AuthorizationUrl, ClientSecret, CodeVerifier, RefreshToken,
    TokenGrant,
};
use crate::client::{Body, Http, HttpBuilder, RawResponse};
use crate::error::HttpError;
use crate::request::{FromResponse, Request, encode, parse_json};
use crate::route::{Major, Method, Route, RouteKind};
use crate::transport::TransportError;

/// The token endpoints only accept form bodies.
// discord: developers/topics/oauth2.mdx, "OAuth2 URLs" (the warning below
// the table: application/x-www-form-urlencoded only)
const FORM: &str = "application/x-www-form-urlencoded";

/// The token URL, relative to the API base URL.
// discord: developers/topics/oauth2.mdx, "OAuth2 URLs" (Token URL)
pub(crate) const TOKEN: &str = "/oauth2/token";

/// The token revocation URL, relative to the API base URL.
// discord: developers/topics/oauth2.mdx, "OAuth2 URLs" (Token Revocation URL)
pub(crate) const REVOKE: &str = "/oauth2/token/revoke";

/// The device authorization URL, relative to the API base URL.
// discord: developers/discord-social-sdk/development-guides/
// account-linking-on-consoles.mdx, "Step 1: Request a Device Code from
// Discord"
pub(crate) const DEVICE: &str = "/oauth2/device/authorize";

impl FromResponse for TokenResponse {
    fn from_response(route: &Route, response: RawResponse) -> Result<Self, HttpError> {
        let token: Self = parse_json(route, response)?;
        // RFC 6749, section 7.1: a client must not use a token whose type
        // it does not understand; the type is case-insensitive (section
        // 5.1). Only bearer tokens are sent by `OAuthHttp`.
        // discord: developers/topics/oauth2.mdx, "Access Token Response"
        // (`"token_type": "Bearer"`)
        if !token.token_type.eq_ignore_ascii_case("Bearer") {
            return Err(HttpError::UnsupportedTokenType {
                route: route.to_string(),
                token_type: token.token_type.to_string(),
            });
        }
        Ok(token)
    }
}

/// Builds an [`OAuth`] client with its own connection pool and rate
/// limiter, for servers that have no bot [`Http`] client; from
/// [`OAuth::builder`].
#[must_use = "call `build` to create the client"]
pub struct OAuthBuilder {
    http: HttpBuilder,
    client_id: ApplicationId,
    secret: Option<ClientSecret>,
    redirect_uri: Option<String>,
}

impl OAuthBuilder {
    /// Authenticates the application with `secret` (a confidential client,
    /// such as a web server). Without it the client is public and the code
    /// exchange needs a PKCE verifier.
    pub fn client_secret(mut self, secret: ClientSecret) -> Self {
        self.secret = Some(secret);
        self
    }

    /// Sets the redirect URI sent with the code exchange; see
    /// [`OAuth::redirect_uri`].
    pub fn redirect_uri(mut self, redirect_uri: impl Into<String>) -> Self {
        self.redirect_uri = Some(redirect_uri.into());
        self
    }

    crate::client::http_settings!();

    /// Creates the client and starts its rate limiter on `runtime`.
    ///
    /// Returns the client and the rate limiter task's handle. The client's
    /// [`http`](OAuth::http) carries no bot token; share it with
    /// [`OAuthHttp::with_http`](super::OAuthHttp::with_http) for requests
    /// made with users' access tokens.
    ///
    /// # Errors
    ///
    /// Fails when the default transport cannot be created (TLS
    /// initialization) or the user agent suffix is not a valid header value.
    pub fn build(
        self,
        runtime: &dyn Runtime,
        clock: Arc<dyn Clock>,
    ) -> Result<(OAuth, TaskHandle), TransportError> {
        let (http, task) = self.http.build(runtime, clock)?;
        let oauth = OAuth {
            http,
            client_id: self.client_id,
            secret: self.secret,
            redirect_uri: self.redirect_uri,
        };
        Ok((oauth, task))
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
    /// use rda_http::oauth::{ClientSecret, OAuth};
    /// use rda_model::id::ApplicationId;
    ///
    /// let oauth = OAuth::builder(ApplicationId::new(157730590492196864).unwrap())
    ///     .client_secret(ClientSecret::new(std::env::var("DISCORD_CLIENT_SECRET")?))
    ///     .redirect_uri("https://example.com/callback")
    ///     .build_default()?;
    /// # let _ = oauth; Ok(()) }
    /// ```
    #[cfg(any(not(target_arch = "wasm32"), feature = "fetch"))]
    #[cfg_attr(docsrs, doc(cfg(any(not(target_arch = "wasm32"), feature = "fetch"))))]
    pub fn build_default(self) -> Result<OAuth, TransportError> {
        Ok(OAuth {
            http: self.http.build_default()?,
            client_id: self.client_id,
            secret: self.secret,
            redirect_uri: self.redirect_uri,
        })
    }
}

/// An application's OAuth2 client: exchanges authorization codes for access
/// tokens, refreshes and revokes them, and gets the owner's token with the
/// client credentials grant.
///
/// Create one from the bot's [`Http`] client with [`new`](Self::new), or
/// with its own connection pool with [`builder`](Self::builder). A web
/// server that knows its client secret is a *confidential* client: set the
/// secret with [`client_secret`](Self::client_secret) and it authenticates
/// every token request with HTTP Basic authentication. Without a secret the
/// client is *public* (a desktop app, a CLI): it sends only its client ID,
/// and Discord then requires a PKCE verifier on the code exchange.
///
/// Token requests are sent with the application's credentials, never with
/// the bot token, and do not count against the bot's global rate limit.
/// Codes and refresh tokens are single-use, so token requests are never
/// retried after a network error.
///
/// Cloning is cheap.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, query: &str, state: &str,
/// #     verifier: rda_http::oauth::CodeVerifier) -> Result<(), Box<dyn std::error::Error>> {
/// use rda_http::oauth::{ClientSecret, OAuth, OAuthHttp, Redirect};
/// use rda_model::id::ApplicationId;
///
/// let oauth = OAuth::new(&http, ApplicationId::new(157730590492196864).unwrap())
///     .client_secret(ClientSecret::new(std::env::var("DISCORD_CLIENT_SECRET")?))
///     .redirect_uri("https://example.com/callback");
///
/// // In the handler of the redirect URI:
/// let code = Redirect::from_query(query).verify(state)?;
/// let grant = oauth.exchange(&code).code_verifier(&verifier).await?;
/// let user = OAuthHttp::from_grant(&http, &grant).get_my_user().await?;
/// # let _ = user; Ok(()) }
/// ```
#[derive(Clone)]
pub struct OAuth {
    http: Http,
    client_id: ApplicationId,
    secret: Option<ClientSecret>,
    redirect_uri: Option<String>,
}

impl OAuth {
    /// A client for the application `client_id` that sends through `http`,
    /// sharing its connection pool and rate limiter. The bot token of
    /// `http` is not sent with token requests.
    pub fn new(http: &Http, client_id: ApplicationId) -> Self {
        Self {
            http: http.clone(),
            client_id,
            secret: None,
            redirect_uri: None,
        }
    }

    /// Starts building a client for the application `client_id` with its
    /// own connection pool and rate limiter and no bot token.
    pub fn builder(client_id: ApplicationId) -> OAuthBuilder {
        OAuthBuilder {
            http: Http::builder_with(None),
            client_id,
            secret: None,
            redirect_uri: None,
        }
    }

    /// Authenticates the application with `secret`, making it a
    /// confidential client.
    pub fn client_secret(mut self, secret: ClientSecret) -> Self {
        self.secret = Some(secret);
        self
    }

    /// Sets the redirect URI: sent with every code exchange, and set on the
    /// URLs from [`authorization_url`](Self::authorization_url). It must be
    /// one of the redirect URIs registered for the application, and the
    /// same one the authorization URL used.
    pub fn redirect_uri(mut self, redirect_uri: impl Into<String>) -> Self {
        self.redirect_uri = Some(redirect_uri.into());
        self
    }

    /// The application's client ID.
    pub fn client_id(&self) -> ApplicationId {
        self.client_id
    }

    /// The HTTP client token requests go through.
    pub fn http(&self) -> &Http {
        &self.http
    }

    /// Whether this client has a secret; without one it is a public client.
    pub fn has_client_secret(&self) -> bool {
        self.secret.is_some()
    }

    /// An authorization code grant URL for this application, with the
    /// redirect URI set. Add the scopes, a `state` and PKCE, then build it.
    pub fn authorization_url(&self) -> AuthorizationUrl {
        let url = AuthorizationUrl::code(self.client_id);
        match &self.redirect_uri {
            Some(redirect_uri) => url.redirect_uri(redirect_uri.clone()),
            None => url,
        }
    }

    /// `POST /oauth2/token` with `grant_type=authorization_code`: exchanges
    /// the `code` of a verified [`Redirect`](super::Redirect) for an access
    /// token. Add the PKCE verifier with
    /// [`code_verifier`](ExchangeCode::code_verifier) if the authorization
    /// URL had a challenge, then await it.
    ///
    /// The exchange needs the redirect URI the authorization URL used: set
    /// it on the client with [`redirect_uri`](Self::redirect_uri) or on the
    /// exchange with [`ExchangeCode::redirect_uri`]. Without one, awaiting
    /// it fails with [`HttpError::InvalidBody`] without sending anything
    /// (the code stays unused).
    // discord: developers/topics/oauth2.mdx, "Authorization Code Grant"
    pub fn exchange(&self, code: &AuthorizationCode) -> ExchangeCode<'_> {
        ExchangeCode {
            oauth: self,
            code: code.clone(),
            verifier: None,
            redirect_uri: self.redirect_uri.clone(),
            no_redirect: false,
            external: None,
        }
    }

    /// `POST /oauth2/token` with `grant_type=refresh_token`: a new access
    /// token for the user whose refresh token is `token`.
    ///
    /// The old refresh token may stop working: store the refresh token of
    /// the returned grant. When Discord answers without a new refresh
    /// token, the returned grant keeps `token` (RFC 6749, section 6), so
    /// its [`refresh_token`](TokenGrant::refresh_token) is always the one
    /// to store. Never run two refreshes of the same token at once. A refresh that fails with `invalid_grant` (see
    /// [`TokenError::is_invalid_grant`]) means the user revoked access or
    /// the token is dead: have the user authorize again.
    // discord: developers/topics/oauth2.mdx, "Refresh Token Exchange Example"
    pub fn refresh(&self, token: &RefreshToken) -> TokenRequest<'_> {
        let mut form = Form::default();
        form.push("grant_type", "refresh_token");
        form.push("refresh_token", token.expose_secret());
        let mut request = TokenRequest::new(self, self.token_request(TOKEN, form));
        request.previous = Some(token.clone());
        request
    }

    /// `POST /oauth2/token` with `grant_type=client_credentials`: an access
    /// token for the application's owner (for a team application, limited
    /// to `identify` and `applications.commands.update`), without a refresh
    /// token. Handy for scripts and tests that need a bearer token.
    ///
    /// One use is setting who may use a command, which Discord refuses to a
    /// bot: ask for the `applications.commands.permissions.update` scope and
    /// call
    /// [`set_guild_application_command_permissions`](super::OAuthHttp::set_guild_application_command_permissions).
    /// The owner of a team application cannot get that scope this way; one
    /// of its members authorizes the application for it instead (see
    /// [`AuthorizationUrl`](super::AuthorizationUrl)).
    ///
    /// Awaiting it fails with [`HttpError::InvalidBody`] without sending
    /// anything when the client has no secret: this grant requires client
    /// authentication.
    // discord: developers/topics/oauth2.mdx, "Client Credentials Grant"
    pub fn client_credentials(
        &self,
        scopes: impl IntoIterator<Item = OAuth2Scope>,
    ) -> TokenRequest<'_> {
        let scopes: super::ScopeSet = scopes.into_iter().collect();
        let mut form = Form::default();
        form.push("grant_type", "client_credentials");
        form.push("scope", &scopes.to_string());
        let request = self.token_request(TOKEN, form);
        let request = if self.secret.is_none() {
            request.fail(
                "the client credentials grant needs the client secret; set it with \
                 `OAuth::client_secret`",
            )
        } else {
            request
        };
        TokenRequest::new(self, request)
    }

    /// `POST /oauth2/token/revoke`: revokes an access token. Discord revokes
    /// the whole authorization, so the matching refresh token stops working
    /// too.
    // discord: developers/topics/oauth2.mdx, "Token Revocation Example"
    pub fn revoke_access_token(&self, token: &AccessToken) -> Request<'_, ()> {
        self.revoke(token.expose_secret(), "access_token")
    }

    /// `POST /oauth2/token/revoke`: revokes a refresh token, and with it the
    /// whole authorization (its access tokens too).
    pub fn revoke_refresh_token(&self, token: &RefreshToken) -> Request<'_, ()> {
        self.revoke(token.expose_secret(), "refresh_token")
    }

    fn revoke(&self, token: &str, hint: &str) -> Request<'_, ()> {
        let mut form = Form::default();
        form.push("token", token);
        form.push("token_type_hint", hint);
        self.token_request(REVOKE, form)
    }

    /// A `POST` to a token endpoint with `form`, authenticated as the
    /// application: Basic authentication with the client secret, or the
    /// client ID in the body for a public client.
    pub(super) fn token_request<T>(
        &self,
        template: &'static str,
        mut form: Form,
    ) -> Request<'_, T> {
        let route = Route::new(
            Method::Post,
            template,
            Major::None,
            RouteKind::OAuth,
            template.to_owned(),
        );
        let mut request = Request::new(&self.http, route);
        match &self.secret {
            // discord: developers/topics/oauth2.mdx, "OAuth2 URLs"
            // (client_secret_basic); RFC 6749, section 2.3.1 form-encodes
            // both parts before base64.
            Some(secret) => {
                let mut credentials = String::new();
                encode(&mut credentials, &self.client_id.to_string());
                credentials.push(':');
                encode(&mut credentials, secret.expose_secret());
                let value = format!("Basic {}", base64(credentials.as_bytes()));
                match HeaderValue::from_str(&value) {
                    Ok(value) => request = request.authorization(value),
                    // Base64 is always a valid header value.
                    Err(_) => request = request.fail("the client credentials are invalid"),
                }
            }
            // discord: developers/topics/oauth2.mdx, "OAuth2 URLs" (none:
            // client_id in the body)
            None => form.push("client_id", &self.client_id.to_string()),
        }
        request.body(Body {
            bytes: form.0.into_bytes().into(),
            content_type: FORM,
        })
    }
}

impl fmt::Debug for OAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuth")
            .field("client_id", &self.client_id)
            .field("confidential", &self.secret.is_some())
            .field("redirect_uri", &self.redirect_uri)
            .finish_non_exhaustive()
    }
}

/// An `application/x-www-form-urlencoded` body.
#[derive(Default)]
pub(super) struct Form(String);

impl Form {
    pub(super) fn push(&mut self, name: &str, value: &str) {
        if !self.0.is_empty() {
            self.0.push('&');
        }
        encode(&mut self.0, name);
        self.0.push('=');
        encode(&mut self.0, value);
    }
}

/// A code exchange, sent when awaited; from [`OAuth::exchange`].
///
/// Awaiting it returns the [`TokenGrant`].
#[must_use = "a request does nothing until it is awaited"]
pub struct ExchangeCode<'a> {
    oauth: &'a OAuth,
    code: AuthorizationCode,
    verifier: Option<CodeVerifier>,
    redirect_uri: Option<String>,
    /// Whether the code came without a redirect.
    no_redirect: bool,
    external: Option<ExternalAuth>,
}

/// The provisional account to merge into the one that logs in.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct ExternalAuth {
    pub(super) kind: ApplicationIdentityProviderAuthType,
    pub(super) token: Secret<String>,
}

impl ExternalAuth {
    // discord: developers/discord-social-sdk/development-guides/
    // provisional-accounts/merging-accounts.mdx, "Merging Provisional
    // Accounts for Servers"
    pub(super) fn push_to(&self, form: &mut Form) {
        form.push("external_auth_type", self.kind.value());
        form.push("external_auth_token", self.token.expose_secret());
    }
}

impl ExchangeCode<'_> {
    /// Sends the PKCE `verifier` whose challenge was in the authorization
    /// URL. Required for a public client; Discord rejects the exchange when
    /// the URL had a challenge and the verifier is missing or wrong.
    pub fn code_verifier(mut self, verifier: &CodeVerifier) -> Self {
        self.verifier = Some(verifier.clone());
        self
    }

    /// Sends `redirect_uri` instead of the client's
    /// [`redirect_uri`](OAuth::redirect_uri). It must be the one the
    /// authorization URL used.
    pub fn redirect_uri(mut self, redirect_uri: impl Into<String>) -> Self {
        self.redirect_uri = Some(redirect_uri.into());
        self.no_redirect = false;
        self
    }

    /// Sends no redirect URI, also when the client has one: for a code that
    /// came without a redirect. That is the login of an Activity, whose page
    /// gets the code from the `authorize` command of the Embedded App SDK
    /// and hands it to your server.
    ///
    /// ```no_run
    /// # async fn login(oauth: rda_http::oauth::OAuth, code: String)
    /// #     -> Result<(), rda_http::error::HttpError> {
    /// use rda_http::oauth::AuthorizationCode;
    ///
    /// // `code` is what the page of the Activity sent.
    /// let grant = oauth
    ///     .exchange(&AuthorizationCode::new(code))
    ///     .without_redirect_uri()
    ///     .await?;
    /// // The page needs it for the SDK's `authenticate` command.
    /// let access_token = grant.access_token().expose_secret();
    /// # let _ = access_token; Ok(()) }
    /// ```
    // discord: developers/activities/building-an-activity.mdx, "Step 5:
    // Authorizing & authenticating users" (the token request of the server
    // has no `redirect_uri`)
    pub fn without_redirect_uri(mut self) -> Self {
        self.redirect_uri = None;
        self.no_redirect = true;
        self
    }

    /// Merges a provisional account into the account of the user who logs
    /// in: `kind` and `token` are the identity the provisional account was
    /// made with. For an account made with your bot's token, that is
    /// `DiscordBotIssuedAccessToken` and the access token you got for it.
    ///
    /// For a login on another device, see
    /// [`DeviceCode::external_auth`](super::DeviceCode::external_auth).
    pub fn external_auth(
        mut self,
        kind: ApplicationIdentityProviderAuthType,
        token: impl Into<String>,
    ) -> Self {
        self.external = Some(ExternalAuth {
            kind,
            token: Secret::new(token.into()),
        });
        self
    }
}

impl<'a> IntoFuture for ExchangeCode<'a> {
    type Output = Result<TokenGrant, HttpError>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        let oauth = self.oauth;
        let mut form = Form::default();
        form.push("grant_type", "authorization_code");
        form.push("code", self.code.expose_secret());
        if let Some(redirect_uri) = &self.redirect_uri {
            form.push("redirect_uri", redirect_uri);
        }
        if let Some(verifier) = &self.verifier {
            form.push("code_verifier", verifier.expose_secret());
        }
        if let Some(external) = &self.external {
            external.push_to(&mut form);
        }
        let mut request = oauth.token_request(TOKEN, form);
        // discord: developers/topics/oauth2.mdx, "Authorization Code Grant"
        // (`redirect_uri` is a parameter of the exchange; RFC 6749, section
        // 4.1.3, requires it when the authorization request had one)
        if self.redirect_uri.is_none() && !self.no_redirect {
            request = request.fail(
                "the code exchange needs the redirect URI the authorization URL used; set it \
                 with `OAuth::redirect_uri` or `ExchangeCode::redirect_uri` (or say with \
                 `ExchangeCode::without_redirect_uri` that the code came from an Activity)",
            );
        }
        // discord: developers/topics/oauth2.mdx, "OAuth2 URLs" (`none` only
        // with an S256 PKCE code_verifier)
        let request = if oauth.secret.is_none() && self.verifier.is_none() {
            request.fail(
                "a public client (no client secret) must send a PKCE code verifier with the \
                 code exchange; add one with `code_verifier`",
            )
        } else {
            request
        };
        TokenRequest::new(oauth, request).into_future()
    }
}

impl fmt::Debug for ExchangeCode<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExchangeCode")
            .field("client_id", &self.oauth.client_id)
            .field("pkce", &self.verifier.is_some())
            .field("redirect_uri", &self.redirect_uri)
            .field("merge", &self.external.is_some())
            .finish_non_exhaustive()
    }
}

/// A token request, sent when awaited; from [`OAuth::refresh`] and
/// [`OAuth::client_credentials`].
///
/// Awaiting it returns the [`TokenGrant`], whose expiry is counted from the
/// client's clock at the moment the request was started, before any wait
/// for the rate limit: Discord counts `expires_in` from when it answered,
/// so counting from earlier errs on the side of refreshing a little early,
/// never late.
#[must_use = "a request does nothing until it is awaited"]
pub struct TokenRequest<'a> {
    oauth: &'a OAuth,
    request: Request<'a, TokenResponse>,
    /// The refresh token a refresh sends, kept when the answer has none.
    previous: Option<RefreshToken>,
}

impl<'a> TokenRequest<'a> {
    pub(super) fn new(oauth: &'a OAuth, request: Request<'a, TokenResponse>) -> Self {
        Self {
            oauth,
            request,
            previous: None,
        }
    }
}

impl<'a> IntoFuture for TokenRequest<'a> {
    type Output = Result<TokenGrant, HttpError>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            // Read before sending: waits for the rate limit or retries must
            // not push the expiry past Discord's.
            let requested_at = self.oauth.http.clock().wall();
            let response = self.request.await?;
            let grant = TokenGrant::from_response(response, requested_at);
            Ok(match &self.previous {
                Some(previous) => grant.or_refresh_token(previous),
                None => grant,
            })
        })
    }
}

impl fmt::Debug for TokenRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenRequest")
            .field("route", self.request.route())
            .finish_non_exhaustive()
    }
}

/// The OAuth2 error a token endpoint answered with (RFC 6749, section
/// 5.2), read from an [`HttpError`].
///
/// # Examples
///
/// ```no_run
/// # async fn run(oauth: rda_http::oauth::OAuth, token: rda_http::oauth::RefreshToken) {
/// use rda_http::oauth::TokenError;
///
/// match oauth.refresh(&token).await {
///     Ok(grant) => { /* store the new tokens */ }
///     Err(error) if TokenError::from_http_error(&error).is_some_and(|e| e.is_invalid_grant()) => {
///         // The user revoked access or the token is dead: authorize again.
///     }
///     Err(error) => { /* a transient failure: retry later */ }
/// }
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenError {
    error: String,
    description: Option<String>,
}

impl TokenError {
    /// The OAuth2 error in `error`, if it is an error status whose body has
    /// an `error` field.
    pub fn from_http_error(error: &HttpError) -> Option<Self> {
        use rda_model::json::FromJson as _;
        use rda_model::raw::RawValue;

        let HttpError::Status { body, .. } = error else {
            return None;
        };
        let value = RawValue::from_json(&mut body.to_vec()).ok()?;
        Some(Self {
            error: value.get("error")?.as_str()?.to_owned(),
            description: value
                .get("error_description")
                .and_then(RawValue::as_str)
                .map(str::to_owned),
        })
    }

    /// The error code, such as `invalid_grant` or `invalid_client`.
    pub fn error(&self) -> &str {
        &self.error
    }

    /// Discord's description of the error, if it sent one.
    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// Whether the code, refresh token or PKCE verifier was rejected
    /// (`invalid_grant`): expired, used already, revoked or not matching.
    /// Retrying cannot help; the user has to authorize again.
    pub fn is_invalid_grant(&self) -> bool {
        self.error == "invalid_grant"
    }
}

impl fmt::Display for TokenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.description {
            Some(description) => write!(f, "OAuth2 error {}: {description}", self.error),
            None => write!(f, "OAuth2 error {}", self.error),
        }
    }
}

impl std::error::Error for TokenError {}
