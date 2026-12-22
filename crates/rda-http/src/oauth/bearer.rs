//! [`OAuthHttp`]: requests made on a user's behalf with the user's OAuth2
//! access token.

use std::fmt;
use std::future::IntoFuture;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use http::HeaderValue;
use rda_base::rt::{BoxFuture, MaybeSend};
use rda_model::application::{ApplicationUserRoleConnection, OAuth2Scope};
use rda_model::guild::{GuildMember, MyGuild};
use rda_model::id::{ApplicationId, GuildId, SkuId};
use rda_model::monetization::Entitlement;
use rda_model::oauth::OAuth2GetAuthorization;
use rda_model::user::{ConnectedAccount, UserPii};

use super::{AccessToken, RoleConnection, ScopeSet, TokenGrant};
use crate::client::RawResponse;
use crate::client::{Http, Priority};
use crate::error::HttpError;
use crate::request::{FromResponse, Request, join, parse_json};
use crate::route::{Major, Method, Route};

/// The most guilds one `GET /users/@me/guilds` returns, and its default.
// discord: developers/resources/user.mdx, "Get Current User Guilds"
// (limit 1-200, default 200)
const MY_GUILDS_LIMIT: u16 = 200;

// The role connection endpoints take only a bearer token, so the
// generated bot-token endpoints do not provide this impl.
impl FromResponse for ApplicationUserRoleConnection {
    fn from_response(route: &Route, response: RawResponse) -> Result<Self, HttpError> {
        parse_json(route, response)
    }
}

/// The credentials of one [`OAuthHttp`], shared by its clones.
struct Bearer {
    /// `Bearer <token>`, sensitive; `None` when the token cannot be a
    /// header value.
    authorization: Option<HeaderValue>,
    /// The rate limit major parameter: a keyed hash of the token.
    major: Major,
    /// The granted scopes; `None` when unknown, which skips the checks.
    scopes: Option<ScopeSet>,
    /// Set once Discord rejected the token.
    rejected: AtomicBool,
}

/// A REST client that acts on a user's behalf with the user's OAuth2
/// access token (`Authorization: Bearer <token>`), within the scopes the
/// user granted.
///
/// Create one per user from a [`TokenGrant`] with
/// [`from_grant`](Self::from_grant), or from a stored access token with
/// [`with_http`](Self::with_http). It sends through an existing [`Http`]
/// client, sharing its connection pool and rate limiter, but never sends
/// that client's bot token: either a bot's client, or the tokenless one of
/// an [`OAuth`](super::OAuth) client built with
/// [`OAuth::builder`](super::OAuth::builder).
///
/// - Each user's requests are rate limited on their own and do not count
///   against the bot's global limit.
/// - When the granted scopes are known (always with
///   [`from_grant`](Self::from_grant)), a request that needs a scope the
///   token lacks fails with [`HttpError::MissingScope`] without being sent.
/// - When Discord rejects the token with a 401 (expired or revoked), that
///   request fails with [`HttpError::Reauthorize`], and so does every later
///   one without being sent; see [`is_rejected`](Self::is_rejected). Refresh
///   the token with [`OAuth::refresh`](super::OAuth::refresh) and create a
///   new client.
///
/// The method names follow the operation names of Discord's OpenAPI
/// description, as on [`Http`]. Cloning is cheap and shares everything.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, grant: rda_http::oauth::TokenGrant)
/// #     -> Result<(), rda_http::error::HttpError> {
/// use rda_http::oauth::OAuthHttp;
///
/// let user = OAuthHttp::from_grant(&http, &grant);
/// let me = user.get_my_user().await?;
/// let guilds = user.list_my_guilds().with_counts().await?;
/// # let _ = (me, guilds); Ok(()) }
/// ```
#[derive(Clone)]
pub struct OAuthHttp {
    http: Http,
    bearer: Arc<Bearer>,
}

impl OAuthHttp {
    /// A client for the access token `token` whose granted scopes are not
    /// known, so no scope is checked before sending. Prefer
    /// [`from_grant`](Self::from_grant), or add the stored scopes with
    /// [`with_scopes`](Self::with_scopes).
    pub fn with_http(http: &Http, token: &AccessToken) -> Self {
        Self::new(http, token, None)
    }

    /// A client for the access token of `grant`, checking requests against
    /// the scopes it was granted.
    pub fn from_grant(http: &Http, grant: &TokenGrant) -> Self {
        Self::new(http, grant.access_token(), Some(grant.scopes().clone()))
    }

    /// The same token with `scopes` as the granted scopes, checked before
    /// each request. Returns a new client that does not share
    /// [`is_rejected`](Self::is_rejected) with this one.
    pub fn with_scopes(&self, scopes: ScopeSet) -> Self {
        let bearer = Bearer {
            authorization: self.bearer.authorization.clone(),
            major: self.bearer.major,
            scopes: Some(scopes),
            rejected: AtomicBool::new(self.is_rejected()),
        };
        Self {
            http: self.http.clone(),
            bearer: Arc::new(bearer),
        }
    }

    fn new(http: &Http, token: &AccessToken, scopes: Option<ScopeSet>) -> Self {
        let token = token.expose_secret();
        let authorization =
            HeaderValue::from_str(&format!("Bearer {token}"))
                .ok()
                .map(|mut value| {
                    value.set_sensitive(true);
                    value
                });
        let bearer = Bearer {
            authorization,
            major: Major::bearer(token),
            scopes,
            rejected: AtomicBool::new(false),
        };
        Self {
            http: http.clone(),
            bearer: Arc::new(bearer),
        }
    }

    /// The granted scopes, if known.
    pub fn scopes(&self) -> Option<&ScopeSet> {
        self.bearer.scopes.as_ref()
    }

    /// Whether Discord rejected the access token. Once it did, every request
    /// fails with [`HttpError::Reauthorize`] without being sent.
    pub fn is_rejected(&self) -> bool {
        self.bearer.rejected.load(Ordering::Relaxed)
    }

    /// `GET /users/@me` (`get_my_user`): the user who authorized. Needs the
    /// `identify` scope; the `email` field is filled only with the `email`
    /// scope.
    // discord: developers/resources/user.mdx, "Get Current User"
    pub fn get_my_user(&self) -> BearerRequest<'_, UserPii> {
        self.request(Method::Get, "/users/@me", "/users/@me".to_owned())
            .needs(OAuth2Scope::Identify)
    }

    /// `GET /users/@me/guilds` (`list_my_guilds`): the servers the user is
    /// in, with the user's permissions in each. Needs the `guilds` scope.
    ///
    /// Returns up to 200 servers, the most a user can join, so one request
    /// is enough; set a range with the builder methods.
    // discord: developers/resources/user.mdx, "Get Current User Guilds"
    pub fn list_my_guilds(&self) -> ListMyGuilds<'_> {
        let request = self
            .request(
                Method::Get,
                "/users/@me/guilds",
                "/users/@me/guilds".to_owned(),
            )
            .needs(OAuth2Scope::Guilds);
        ListMyGuilds(request)
    }

    /// `GET /users/@me/guilds/{guild_id}/member` (`get_my_guild_member`):
    /// the user's member in the server `guild_id`, with their roles there.
    /// Needs the `guilds.members.read` scope. The bot does not have to be in
    /// the server.
    // discord: developers/resources/user.mdx, "Get Current User Guild
    // Member"
    pub fn get_my_guild_member(&self, guild_id: GuildId) -> BearerRequest<'_, GuildMember> {
        self.request(
            Method::Get,
            "/users/@me/guilds/{guild_id}/member",
            join(&[&"/users/@me/guilds/", &guild_id.get(), &"/member"]),
        )
        .needs(OAuth2Scope::GuildsMembersRead)
    }

    /// `GET /users/@me/applications/{application_id}/entitlements`
    /// (`get_current_user_application_entitlements`): what the user bought
    /// from the application `application_id`, limited to `sku_ids` unless
    /// they are empty (at most 100).
    ///
    /// The endpoint is part of Discord's OpenAPI description but not of its
    /// documentation, which names no scope for it, so none is checked. With
    /// a bot token, use
    /// [`Api::get_entitlements`](crate::client::Api::get_entitlements).
    // discord: discord-api-spec openapi.json,
    // get_current_user_application_entitlements
    pub fn get_current_user_application_entitlements(
        &self,
        application_id: ApplicationId,
        sku_ids: impl IntoIterator<Item = SkuId>,
    ) -> BearerRequest<'_, Vec<Entitlement>> {
        let mut request = self.request(
            Method::Get,
            "/users/@me/applications/{application_id}/entitlements",
            join(&[
                &"/users/@me/applications/",
                &application_id.get(),
                &"/entitlements",
            ]),
        );
        for sku in sku_ids {
            request.request = request.request.query("sku_ids", sku.get());
        }
        request
    }

    /// `GET /users/@me/connections` (`list_my_connections`): the user's
    /// linked third-party accounts. Needs the `connections` scope.
    // discord: developers/resources/user.mdx, "Get Current User Connections"
    pub fn list_my_connections(&self) -> BearerRequest<'_, Vec<ConnectedAccount>> {
        let path = "/users/@me/connections";
        self.request(Method::Get, path, path.to_owned())
            .needs(OAuth2Scope::Connections)
    }

    /// `GET /oauth2/@me` (`get_my_oauth2_authorization`): the current
    /// authorization: the application, the granted scopes, when the token
    /// expires and, with the `identify` scope, the user. Needs no
    /// particular scope, so it also tells the scopes of a stored token.
    // discord: developers/topics/oauth2.mdx, "Get Current Authorization
    // Information"
    pub fn get_my_oauth2_authorization(&self) -> BearerRequest<'_, OAuth2GetAuthorization> {
        self.request(Method::Get, "/oauth2/@me", "/oauth2/@me".to_owned())
    }

    /// `GET /users/@me/applications/{application_id}/role-connection`
    /// (`get_application_user_role_connection`): the role connection the
    /// application `application_id` attached to the user. Needs the
    /// `role_connections.write` scope for that application.
    // discord: developers/resources/user.mdx, "Get Current User Application
    // Role Connection"
    pub fn get_application_user_role_connection(
        &self,
        application_id: ApplicationId,
    ) -> BearerRequest<'_, ApplicationUserRoleConnection> {
        self.role_connection(Method::Get, application_id)
    }

    /// `PUT /users/@me/applications/{application_id}/role-connection`
    /// (`update_application_user_role_connection`): replaces the user's role
    /// connection for the application `application_id` with `connection`
    /// and returns it. Needs the `role_connections.write` scope.
    ///
    /// # Errors
    ///
    /// Awaiting it fails with [`HttpError::InvalidBody`] without sending
    /// anything when `connection` breaks a limit; the message is a
    /// [`LinkedRolesError`](super::LinkedRolesError).
    // discord: developers/resources/user.mdx, "Update Current User
    // Application Role Connection"
    pub fn update_application_user_role_connection(
        &self,
        application_id: ApplicationId,
        connection: &RoleConnection,
    ) -> BearerRequest<'_, ApplicationUserRoleConnection> {
        let mut request = self.role_connection(Method::Put, application_id);
        request.request = request.request.json(connection);
        if let Err(error) = connection.validate() {
            request.request = request.request.fail(error.to_string());
        }
        request
    }

    /// `DELETE /users/@me/applications/{application_id}/role-connection`
    /// (`delete_application_user_role_connection`): removes the user's role
    /// connection for the application `application_id`. Needs the
    /// `role_connections.write` scope.
    // discord: developers/resources/user.mdx, "Delete Current User
    // Application Role Connection"
    pub fn delete_application_user_role_connection(
        &self,
        application_id: ApplicationId,
    ) -> BearerRequest<'_, ()> {
        self.role_connection(Method::Delete, application_id)
    }

    fn role_connection<T>(
        &self,
        method: Method,
        application_id: ApplicationId,
    ) -> BearerRequest<'_, T> {
        let path = join(&[
            &"/users/@me/applications/",
            &application_id.get(),
            &"/role-connection",
        ]);
        self.request(
            method,
            "/users/@me/applications/{application_id}/role-connection",
            path,
        )
        .needs(OAuth2Scope::RoleConnectionsWrite)
    }

    /// A request on `template` with the bearer token.
    fn request<T>(
        &self,
        method: Method,
        template: &'static str,
        path: String,
    ) -> BearerRequest<'_, T> {
        let route = Route::new(
            method,
            template,
            self.bearer.major,
            crate::route::RouteKind::OAuth,
            path,
        );
        let request = Request::new(&self.http, route);
        let request = match &self.bearer.authorization {
            Some(authorization) => request.authorization(authorization.clone()),
            None => request.fail(
                "the access token has characters an access token never has; check how it \
                 was stored",
            ),
        };
        BearerRequest {
            client: self,
            request,
            scope: None,
        }
    }
}

impl fmt::Debug for OAuthHttp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthHttp")
            .field("scopes", &self.bearer.scopes)
            .field("rejected", &self.is_rejected())
            .finish_non_exhaustive()
    }
}

/// A request made with a user's access token, sent when awaited; returned by
/// the [`OAuthHttp`] methods.
#[must_use = "a request does nothing until it is awaited"]
pub struct BearerRequest<'a, T> {
    client: &'a OAuthHttp,
    request: Request<'a, T>,
    /// The scope the request needs, checked before sending.
    scope: Option<OAuth2Scope>,
}

impl<'a, T> BearerRequest<'a, T> {
    fn needs(mut self, scope: OAuth2Scope) -> Self {
        self.scope = Some(scope);
        self
    }

    /// How long to wait for the rate limit before failing with
    /// [`HttpError::RateLimited`]; see [`Request::max_wait`].
    pub fn max_wait(mut self, max_wait: Duration) -> Self {
        self.request = self.request.max_wait(max_wait);
        self
    }

    /// Sets the request's [`Priority`] ([`Priority::Realtime`] by default).
    pub fn priority(mut self, priority: Priority) -> Self {
        self.request = self.request.priority(priority);
        self
    }
}

impl<'a, T: FromResponse + MaybeSend + 'a> IntoFuture for BearerRequest<'a, T> {
    type Output = Result<T, HttpError>;
    type IntoFuture = BoxFuture<'a, Result<T, HttpError>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let client = self.client;
            let route = self.request.route().to_string();
            if client.is_rejected() {
                return Err(HttpError::Reauthorize { route });
            }
            if let (Some(scope), Some(scopes)) = (&self.scope, &client.bearer.scopes)
                && !scopes.contains(scope)
            {
                return Err(HttpError::MissingScope {
                    route,
                    scope: scope.value().to_owned(),
                });
            }
            match self.request.await {
                Err(error) if error.status() == Some(401) => {
                    if !client.bearer.rejected.swap(true, Ordering::Relaxed) {
                        tracing::warn!(
                            route = %route,
                            "Discord rejected the OAuth2 access token; it is no longer used"
                        );
                    }
                    Err(HttpError::Reauthorize { route })
                }
                result => result,
            }
        })
    }
}

impl<T> fmt::Debug for BearerRequest<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BearerRequest")
            .field("route", self.request.route())
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

/// The request built by [`OAuthHttp::list_my_guilds`]; set a range with its
/// methods, then await it.
#[must_use = "a request does nothing until it is awaited"]
#[derive(Debug)]
pub struct ListMyGuilds<'a>(BearerRequest<'a, Vec<MyGuild>>);

impl<'a> ListMyGuilds<'a> {
    /// Only servers with an ID below `guild` (the `before` query parameter).
    pub fn before(mut self, guild: GuildId) -> Self {
        self.0.request = self.0.request.query("before", guild.get());
        self
    }

    /// Only servers with an ID above `guild` (the `after` query parameter).
    pub fn after(mut self, guild: GuildId) -> Self {
        self.0.request = self.0.request.query("after", guild.get());
        self
    }

    /// Returns at most `limit` servers, 1 to 200 (200 by default).
    ///
    /// # Errors
    ///
    /// Awaiting it fails with [`HttpError::InvalidBody`] without sending
    /// anything when `limit` is outside 1 to 200.
    pub fn limit(mut self, limit: u16) -> Self {
        self.0.request = if (1..=MY_GUILDS_LIMIT).contains(&limit) {
            self.0.request.query("limit", limit)
        } else {
            self.0.request.fail(format!(
                "the guild limit must be 1 to {MY_GUILDS_LIMIT}, not {limit}"
            ))
        };
        self
    }

    /// Includes each server's approximate member and presence counts (the
    /// `with_counts` query parameter).
    pub fn with_counts(mut self) -> Self {
        self.0.request = self.0.request.query("with_counts", true);
        self
    }

    /// How long to wait for the rate limit; see [`BearerRequest::max_wait`].
    pub fn max_wait(self, max_wait: Duration) -> Self {
        Self(self.0.max_wait(max_wait))
    }

    /// Sets the request's [`Priority`].
    pub fn priority(self, priority: Priority) -> Self {
        Self(self.0.priority(priority))
    }
}

impl<'a> IntoFuture for ListMyGuilds<'a> {
    type Output = Result<Vec<MyGuild>, HttpError>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        self.0.into_future()
    }
}
