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
use rda_model::id::{ApplicationId, CommandId, GuildId, LobbyId, SkuId};
use rda_model::interaction::CommandPermissions;
use rda_model::lobby::LobbyMessage;
use rda_model::monetization::Entitlement;
use rda_model::oauth::OAuth2GetAuthorization;
use rda_model::user::{ConnectedAccount, UserPii};

use super::{AccessToken, RoleConnection, ScopeSet, TokenGrant};
use crate::api::{ApplicationCommandPermission, SetGuildApplicationCommandPermissionsRequest};
use crate::client::RawResponse;
use crate::client::{Http, Priority};
use crate::error::HttpError;
use crate::request::{FromResponse, Request, join, parse_json};
use crate::route::{Major, Method, Route};

/// The most guilds one `GET /users/@me/guilds` returns, and its default.
// discord: developers/resources/user.mdx, "Get Current User Guilds"
// (limit 1-200, default 200)
const MY_GUILDS_LIMIT: u16 = 200;

/// The most overwrites one command can have in a guild.
// discord: developers/interactions/application-commands.mdx, "Edit
// Application Command Permissions": "up to 100 permission overwrites"
const COMMAND_PERMISSIONS_LIMIT: usize = 100;

/// The most messages one `GET /lobbies/{lobby_id}/messages` returns.
// discord: developers/resources/lobby.mdx, "Get Lobby Messages" (limit
// 1-200)
const LOBBY_MESSAGES_LIMIT: u16 = 200;

// The role connection endpoints take only a bearer token, so the
// generated bot-token endpoints do not provide this impl.
impl FromResponse for ApplicationUserRoleConnection {
    fn from_response(route: &Route, response: RawResponse) -> Result<Self, HttpError> {
        parse_json(route, response)
    }
}

/// Describes the token itself, and takes one of any scope.
// discord: developers/topics/oauth2.mdx, "Get Current Authorization
// Information".
const WHO_AM_I: &str = "/oauth2/@me";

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
///   new client. When a missing scope could be the reason as well, the client
///   first asks `GET /oauth2/@me`, which needs none, and goes on when the
///   token works.
///
/// The method names follow the operation names of Discord's OpenAPI
/// description, as on [`Http`]. For an endpoint without a method here, build
/// the request with [`Http::api`] or [`Http::raw`] and give it to
/// [`send`](Self::send). Cloning is cheap and shares everything.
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
    /// [`Api::list_entitlements`](crate::client::Api::list_entitlements).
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
        self.request(Method::Get, WHO_AM_I, WHO_AM_I.to_owned())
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
    /// anything when `connection` breaks a limit; its source is a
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
            request.request = request.request.fail_with(error);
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

    /// `PUT /applications/{application_id}/guilds/{guild_id}/commands/{command_id}/permissions`
    /// (`set_guild_application_command_permissions`): sets who may use the
    /// command `command_id` in the server `guild_id`, and returns the new
    /// rules. `permissions` replaces every rule the command has there; an
    /// empty list removes them all. `command_id` can also be the
    /// application's own ID, for the rules of all commands that have none of
    /// their own.
    ///
    /// Discord refuses a bot token here, which is why the method is on this
    /// client. It needs the `applications.commands.permissions.update`
    /// scope, from a user who
    ///
    /// - has the Manage Server and Manage Roles permissions in the server,
    /// - may use the command, and
    /// - may manage the roles, members and channels the rules name.
    ///
    /// To read the rules a bot token is enough:
    /// [`Api::get_guild_application_command_permissions`](crate::client::Api::get_guild_application_command_permissions).
    ///
    /// # Errors
    ///
    /// Awaiting it fails with [`HttpError::InvalidBody`] without sending
    /// anything for more than 100 rules, and with
    /// [`HttpError::MissingScope`] when the token is known to lack the
    /// scope.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(user: rda_http::oauth::OAuthHttp, app: rda_model::id::ApplicationId,
    /// #     guild: rda_model::id::GuildId, command: rda_model::id::CommandId,
    /// #     moderators: rda_model::id::RoleId) -> Result<(), rda_http::error::HttpError> {
    /// use rda_http::api::ApplicationCommandPermission;
    /// use rda_model::interaction::ApplicationCommandPermissionType;
    ///
    /// // Only moderators may use the command. The server's ID stands for
    /// // `@everyone`.
    /// let rules = [
    ///     ApplicationCommandPermission::new(
    ///         guild.cast(),
    ///         ApplicationCommandPermissionType::Role,
    ///         false,
    ///     ),
    ///     ApplicationCommandPermission::new(
    ///         moderators.cast(),
    ///         ApplicationCommandPermissionType::Role,
    ///         true,
    ///     ),
    /// ];
    /// user.set_guild_application_command_permissions(app, guild, command, rules)
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/interactions/application-commands.mdx,
    // "Permissions" and "Edit Application Command Permissions"
    pub fn set_guild_application_command_permissions(
        &self,
        application_id: ApplicationId,
        guild_id: GuildId,
        command_id: CommandId,
        permissions: impl IntoIterator<Item = ApplicationCommandPermission>,
    ) -> BearerRequest<'_, CommandPermissions> {
        let permissions: Vec<_> = permissions.into_iter().collect();
        let count = permissions.len();
        let body = SetGuildApplicationCommandPermissionsRequest::new().permissions(permissions);
        let mut request = self
            .send(self.http.api().set_guild_application_command_permissions(
                application_id,
                guild_id,
                command_id,
                body,
            ))
            .needs(OAuth2Scope::ApplicationsCommandsPermissionsUpdate);
        if count > COMMAND_PERMISSIONS_LIMIT {
            request.request = request.request.fail(format!(
                "a command takes at most {COMMAND_PERMISSIONS_LIMIT} permission rules in a \
                 server, not {count}"
            ));
        }
        request
    }

    /// `GET /lobbies/{lobby_id}/messages` (`list_lobby_messages`): the latest
    /// messages of the lobby `lobby_id`, 50 unless
    /// [`limit`](ListLobbyMessages::limit) says otherwise. The user must be a
    /// member of the lobby. Needs the `sdk.social_layer` scope.
    // discord: developers/resources/lobby.mdx, "Get Lobby Messages"
    pub fn list_lobby_messages(&self, lobby_id: LobbyId) -> ListLobbyMessages<'_> {
        ListLobbyMessages(
            self.request(
                Method::Get,
                "/lobbies/{lobby_id}/messages",
                join(&[&"/lobbies/", &lobby_id.get(), &"/messages"]),
            )
            .needs(OAuth2Scope::SdkSocialLayer),
        )
    }

    /// Sends `request` with the user's access token instead of the bot
    /// token: for the endpoints Discord offers to users that this client
    /// has no method for, such as those of lobbies and of the Social SDK.
    ///
    /// Build the request on any [`Http`] client with [`Http::api`] or
    /// [`Http::raw`], and give it here instead of awaiting it. Its body,
    /// query, headers, priority and wait limit stay. It goes through this
    /// client's own `Http`, counts against the user's rate limits only, and
    /// a 401 for a token that no longer works makes this client
    /// [rejected](Self::is_rejected), as with every other method here.
    ///
    /// No scope is checked before sending, since RDA does not know which
    /// one the endpoint needs: Discord answers with a 401 or 403 when it is
    /// missing.
    ///
    /// # Errors
    ///
    /// Awaiting it fails with [`HttpError::InvalidRequest`] without sending
    /// anything for a webhook, interaction or OAuth2 token route, which
    /// never take a user's token.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(http: rda_http::client::Http, user: rda_http::oauth::OAuthHttp,
    /// #     lobby: rda_model::id::LobbyId) -> Result<(), rda_http::error::HttpError> {
    /// user.send(http.api().leave_lobby(lobby)).await?;
    /// # Ok(()) }
    /// ```
    pub fn send<'a, T>(&'a self, request: Request<'a, T>) -> BearerRequest<'a, T> {
        let request = request.with_bearer(&self.http, self.bearer.major);
        self.signed(request)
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
        self.signed(Request::new(&self.http, route))
    }

    /// The token's scopes when Discord still takes it, `None` when it
    /// rejects it.
    ///
    /// # Errors
    ///
    /// Why the token could not be checked.
    async fn working_scopes(&self) -> Result<Option<Vec<OAuth2Scope>>, HttpError> {
        let check = self
            .request::<OAuth2GetAuthorization>(Method::Get, WHO_AM_I, WHO_AM_I.to_owned())
            .request;
        match check.await {
            Ok(authorization) => Ok(Some(authorization.scopes)),
            Err(error) if error.status() == Some(401) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// `request` with the bearer token.
    fn signed<'a, T>(&'a self, request: Request<'a, T>) -> BearerRequest<'a, T> {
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
                    scope: scope.clone(),
                });
            }
            match self.request.await {
                Err(error) if error.status() == Some(401) => {
                    // With all scopes it needs, only the token can be wrong.
                    let sure = (self.scope.is_some() && client.bearer.scopes.is_some())
                        || route.ends_with(WHO_AM_I);
                    if !sure && let Some(scopes) = client.working_scopes().await? {
                        return Err(match self.scope {
                            Some(scope) if !scopes.contains(&scope) => {
                                HttpError::MissingScope { route, scope }
                            }
                            _ => error,
                        });
                    }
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

/// The request built by [`OAuthHttp::list_lobby_messages`]; set how many
/// messages to read, then await it.
#[must_use = "a request does nothing until it is awaited"]
#[derive(Debug)]
pub struct ListLobbyMessages<'a>(BearerRequest<'a, Vec<LobbyMessage>>);

impl ListLobbyMessages<'_> {
    /// Returns at most `limit` messages, 1 to 200 (50 by default).
    ///
    /// # Errors
    ///
    /// Awaiting it fails with [`HttpError::InvalidBody`] without sending
    /// anything when `limit` is outside 1 to 200.
    pub fn limit(mut self, limit: u16) -> Self {
        self.0.request = if (1..=LOBBY_MESSAGES_LIMIT).contains(&limit) {
            self.0.request.query("limit", limit)
        } else {
            self.0.request.fail(format!(
                "the message limit must be 1 to {LOBBY_MESSAGES_LIMIT}, not {limit}"
            ))
        };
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

impl<'a> IntoFuture for ListLobbyMessages<'a> {
    type Output = Result<Vec<LobbyMessage>, HttpError>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        self.0.into_future()
    }
}
