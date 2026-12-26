//! Pending authorizations: the link to Discord and the checked callback.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::client::Http;
use rda_http::oauth::{
    AuthorizationUrl, CodeVerifier, OAuthHttp, Prompt, Redirect, RedirectError, TokenGrant,
    state_from_random_bytes,
};
use rda_model::application::OAuth2Scope;
use rda_model::secret::Secret;
use rda_store::Expect;

use super::codec::{Reader, Writer};
use super::{OAuthError, OAuthManager, random};

/// The format version of a pending authorization record.
const PENDING_V1: u8 = 1;

impl OAuthManager {
    /// Starts an authorization: configure the link, then `.await` it to
    /// store the pending authorization and get the URL.
    ///
    /// The link asks for an authorization code (`response_type=code`)
    /// with the client's redirect URI, a fresh random `state` and, unless
    /// turned off with [`AuthorizeBuilder::pkce`], an S256 PKCE
    /// challenge. The state and the verifier stay in the store until the
    /// callback takes them, or until the pending TTL ends.
    ///
    /// # Errors
    ///
    /// Awaiting it fails when the store cannot keep the authorization, or
    /// the link cannot be built, for example without a redirect URI.
    pub fn authorize(&self) -> AuthorizeBuilder<'_> {
        AuthorizeBuilder {
            manager: self,
            url: self.inner.oauth.authorization_url(),
            redirect_uri: None,
            pkce: None,
            data: None,
        }
    }

    /// Completes an authorization from the query string of the request
    /// Discord redirected the user to; `.await` it for the [`Grant`].
    ///
    /// `query` may be the query string with or without `?`, or the whole
    /// URL. In order, the callback:
    ///
    /// 1. takes the pending authorization named by the `state` out of the
    ///    store, so it can be used only once, even when the callback
    ///    fails later or two requests race;
    /// 2. checks the redirect: the issuer must be Discord (`iss`,
    ///    RFC 9207), Discord must report no error, and a code must be
    ///    present;
    /// 3. exchanges the code, with the PKCE verifier and the redirect URI
    ///    of the link.
    ///
    /// Bind the authorization to the user's browser session with
    /// [`Callback::session_state`] when you can; see there.
    ///
    /// # Errors
    ///
    /// Awaiting it fails with [`OAuthError::StateMismatch`] when the `state`
    /// is unknown, too old or already used, with [`OAuthError::Redirect`]
    /// when a check of step 2 fails or there is no `state`, and with the
    /// error of the store or of the code exchange.
    pub fn callback<'a>(&'a self, query: &str) -> Callback<'a> {
        Callback {
            manager: self,
            redirect: Redirect::from_query(query),
            session_state: None,
        }
    }
}

/// Configures an authorization link; made by [`OAuthManager::authorize`].
/// `.await` it to store the pending authorization and get the
/// [`Authorization`].
#[must_use = "an authorization does nothing until it is awaited"]
pub struct AuthorizeBuilder<'a> {
    manager: &'a OAuthManager,
    url: AuthorizationUrl,
    redirect_uri: Option<String>,
    /// `None`: on where Discord allows it.
    pkce: Option<bool>,
    data: Option<Vec<u8>>,
}

impl AuthorizeBuilder<'_> {
    /// Adds the scopes to ask for, such as `identify` or
    /// `role_connections.write`. Duplicates are skipped.
    pub fn scopes(mut self, scopes: impl IntoIterator<Item = OAuth2Scope>) -> Self {
        self.url = self.url.scopes(scopes);
        self
    }

    /// Asks the user to approve again even if they already authorized
    /// these scopes ([`Prompt::Consent`]), or skips the page when they did
    /// ([`Prompt::None`]).
    pub fn prompt(mut self, prompt: Prompt) -> Self {
        self.url = self.url.prompt(prompt);
        self
    }

    /// Uses another of the application's registered redirect URIs than
    /// the client's, for this link and its code exchange.
    pub fn redirect_uri(mut self, redirect_uri: impl Into<String>) -> Self {
        let redirect_uri = redirect_uri.into();
        self.url = self.url.redirect_uri(redirect_uri.clone());
        self.redirect_uri = Some(redirect_uri);
        self
    }

    /// Whether the link carries a PKCE challenge (S256). By default it does,
    /// except when it asks for the `role_connections.write` scope, which
    /// Discord does not allow with PKCE.
    ///
    /// PKCE binds the code to this pending authorization, so a code that
    /// leaks on the way cannot be exchanged by anyone else. It is
    /// required for public clients (no client secret), so linked roles need
    /// a client with a secret. Turn it off yourself only for a client that
    /// cannot send a verifier.
    pub fn pkce(mut self, enabled: bool) -> Self {
        self.pkce = Some(enabled);
        self
    }

    /// Keeps `data` with the pending authorization and hands it back in
    /// [`Grant::data`]: where to send the user afterwards, or which
    /// session or guild started the authorization. It is stored in plain
    /// form, so do not put secrets in it.
    pub fn data(mut self, data: impl Into<Vec<u8>>) -> Self {
        self.data = Some(data.into());
        self
    }

    /// Changes the link with the protocol builder, for the parameters not
    /// wrapped here, such as [`AuthorizationUrl::integration_type`] or
    /// the bot parameters. The `state`, PKCE challenge and redirect URI
    /// are set afterwards and override what `change` sets.
    pub fn map_url(mut self, change: impl FnOnce(AuthorizationUrl) -> AuthorizationUrl) -> Self {
        self.url = change(self.url);
        self
    }
}

impl<'a> IntoFuture for AuthorizeBuilder<'a> {
    type Output = Result<Authorization, OAuthError>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let manager = self.manager;
            let state = state_from_random_bytes(random()?);
            // discord: developers/topics/oauth2.mdx, "Authorization Code
            // Grant with PKCE": not with `role_connections.write`. Without a
            // client secret there is no other way, and the link's own check
            // says so.
            let allowed = !self.url.has_scope(&OAuth2Scope::RoleConnectionsWrite)
                || !manager.inner.oauth.has_client_secret();
            let mut url = self.url.state(state.clone());
            let verifier = if self.pkce.unwrap_or(allowed) {
                let verifier = CodeVerifier::from_random_bytes(random()?);
                url = url.pkce(&verifier);
                Some(verifier)
            } else {
                None
            };
            if let Some(redirect_uri) = &self.redirect_uri {
                url = url.redirect_uri(redirect_uri.clone());
            }
            let link = url.build().map_err(OAuthError::Url)?;

            let mut record = Writer::new(PENDING_V1);
            record.optional(verifier.as_ref().map(|v| v.expose_secret().as_bytes()));
            record.optional(self.redirect_uri.as_deref().map(str::as_bytes));
            record.optional(self.data.as_deref());
            // A fresh 128-bit state never collides; `Absent` makes sure
            // an existing authorization is never replaced.
            manager
                .inner
                .kv
                .put(
                    &manager.pending_key(&state),
                    record.0,
                    Some(manager.inner.pending_ttl),
                    Expect::Absent,
                )
                .await?;
            Ok(Authorization { url: link, state })
        })
    }
}

impl fmt::Debug for AuthorizeBuilder<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthorizeBuilder")
            .field("url", &self.url)
            .field("pkce", &self.pkce)
            .finish_non_exhaustive()
    }
}

/// A stored pending authorization: the link to send the user to and its
/// `state`.
#[derive(Clone)]
pub struct Authorization {
    url: String,
    state: String,
}

impl Authorization {
    /// The URL of Discord's authorization page, for a redirect (`302`) or
    /// a link button.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The `state` of the link. Keep it in the user's browser session
    /// (an HTTP-only cookie) and pass it to [`Callback::session_state`],
    /// so a callback is accepted only in the browser that started it.
    /// It is a secret of that session: do not log it.
    pub fn state(&self) -> &str {
        &self.state
    }
}

impl fmt::Debug for Authorization {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Authorization")
            .field("state", &"***")
            .finish_non_exhaustive()
    }
}

/// A callback to complete; made by [`OAuthManager::callback`]. `.await`
/// it for the [`Grant`].
#[must_use = "a callback does nothing until it is awaited"]
pub struct Callback<'a> {
    manager: &'a OAuthManager,
    redirect: Redirect,
    session_state: Option<String>,
}

impl Callback<'_> {
    /// Requires the callback's `state` to be `state`, the one kept in the
    /// browser session that started the authorization
    /// ([`Authorization::state`]).
    ///
    /// Without it, any pending authorization is accepted, whoever's
    /// browser brings it back. That is right for a link sent to the user
    /// in Discord (there is no browser session yet), but on a website an
    /// attacker could make the victim's browser complete the attacker's
    /// authorization and so log the victim into the attacker's account
    /// (login cross-site request forgery). A callback whose state differs
    /// fails with [`OAuthError::StateMismatch`] and leaves the pending
    /// authorization in place.
    pub fn session_state(mut self, state: impl Into<String>) -> Self {
        self.session_state = Some(state.into());
        self
    }
}

impl<'a> IntoFuture for Callback<'a> {
    type Output = Result<Grant, OAuthError>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let manager = self.manager;
            let state = match self.redirect.state() {
                None | Some("") => return Err(OAuthError::Redirect(RedirectError::MissingState)),
                Some(state) => state.to_owned(),
            };
            if let Some(expected) = &self.session_state
                && !rda_rt::crypto::constant_time_eq(expected.as_bytes(), state.as_bytes())
            {
                return Err(OAuthError::StateMismatch);
            }
            let pending = take(manager, &state).await?;
            let code = self.redirect.verify(&state).map_err(|error| match error {
                RedirectError::StateMismatch => OAuthError::StateMismatch,
                error => OAuthError::Redirect(error),
            })?;
            let oauth = &manager.inner.oauth;
            let mut exchange = oauth.exchange(&code);
            if let Some(verifier) = &pending.verifier {
                exchange = exchange.code_verifier(verifier);
            }
            if let Some(redirect_uri) = pending.redirect_uri {
                exchange = exchange.redirect_uri(redirect_uri);
            }
            let token = exchange.await?;
            Ok(Grant {
                token,
                data: pending.data,
                http: oauth.http().clone(),
            })
        })
    }
}

impl fmt::Debug for Callback<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Callback")
            .field("redirect", &self.redirect)
            .field("session_bound", &self.session_state.is_some())
            .finish_non_exhaustive()
    }
}

/// What a pending authorization record holds.
struct Pending {
    verifier: Option<CodeVerifier>,
    redirect_uri: Option<String>,
    data: Option<Vec<u8>>,
}

/// Takes the pending authorization of `state` out of the store: reads it
/// and deletes exactly that version, so of two racing callbacks only one
/// gets it.
async fn take(manager: &OAuthManager, state: &str) -> Result<Pending, OAuthError> {
    let key = manager.pending_key(state);
    let kv = &manager.inner.kv;
    let Some(entry) = kv.get(&key).await? else {
        return Err(OAuthError::StateMismatch);
    };
    match kv.delete(&key, Expect::Version(entry.version)).await {
        Ok(true) => {}
        Ok(false) => return Err(OAuthError::StateMismatch),
        Err(error) if error.is_conflict() => return Err(OAuthError::StateMismatch),
        Err(error) => return Err(error.into()),
    }
    let record = Secret::new(entry.value);
    decode(record.expose_secret()).ok_or(OAuthError::Corrupt("pending authorization"))
}

fn decode(record: &[u8]) -> Option<Pending> {
    let mut reader = Reader::new(record);
    // Later versions append fields; version 1 records are read as is.
    if reader.u8()? < PENDING_V1 {
        return None;
    }
    let verifier = match reader.optional_string()? {
        Some(verifier) => Some(CodeVerifier::new(verifier).ok()?),
        None => None,
    };
    Some(Pending {
        verifier,
        redirect_uri: reader.optional_string()?,
        data: reader.optional()?.map(<[u8]>::to_vec),
    })
}

/// A completed authorization: the user's token and the data the link
/// carried.
///
/// Act as the user with [`http`](Self::http). `Debug` hides the tokens.
#[derive(Clone)]
pub struct Grant {
    token: TokenGrant,
    data: Option<Vec<u8>>,
    http: Http,
}

impl Grant {
    /// The token Discord granted: access token, refresh token, scopes and
    /// expiry (and the webhook of a `webhook.incoming` authorization).
    pub fn token(&self) -> &TokenGrant {
        &self.token
    }

    /// The token, consuming the grant.
    pub fn into_token(self) -> TokenGrant {
        self.token
    }

    /// The data given to [`AuthorizeBuilder::data`], if any.
    pub fn data(&self) -> Option<&[u8]> {
        self.data.as_deref()
    }

    /// A client that makes requests as the user with this grant's access
    /// token, checking the granted scopes before each request.
    pub fn http(&self) -> OAuthHttp {
        OAuthHttp::from_grant(&self.http, &self.token)
    }
}

impl fmt::Debug for Grant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Grant")
            .field("token", &self.token)
            .field("data", &self.data.as_ref().map(Vec::len))
            .finish_non_exhaustive()
    }
}
