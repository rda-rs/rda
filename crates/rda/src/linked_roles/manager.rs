//! [`LinkedRoles`]: the verification link, computing a user's values and
//! pushing them as the user's role connection.

use std::fmt;
use std::future::{Future, IntoFuture};
use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_http::client::Http;
use rda_http::oauth::OAuthHttp;
use rda_model::application::{ApplicationRoleConnectionsMetadataItem, OAuth2Scope};
use rda_model::id::UserId;
use rda_model::str::Str;
use rda_model::user::UserPii;

use super::{RoleConnection, RoleMetadata, validate_records};
use crate::error::{Error, Result};
use crate::oauth::{AuthorizeBuilder, OAuthError, OAuthManager};

/// Computes the values of one user.
type Resolver<T> = Arc<dyn Fn(UserId) -> BoxFuture<'static, Result<T>> + Send + Sync>;

/// Runs an application's linked roles on an [`OAuthManager`]: the
/// verification link users open from Discord, and pushing each user's
/// values ([`RoleMetadata`]) as their role connection.
///
/// Discord sends a user who wants a linked role to the application's
/// *Linked Roles Verification URL* (set in the Developer Portal). Your web
/// server answers it with a redirect to [`start`](Self::start)'s URL,
/// which asks for the `identify` and `role_connections.write` scopes; the
/// callback route hands its query to [`complete`](Self::complete), which
/// checks it, stores the user's token, computes the user's values with
/// the [resolver](Self::resolve) and pushes them. Later, when a value
/// changes, [`push`](Self::push) pushes it again with the stored token,
/// refreshed when needed (once at a time per user, see
/// [`OAuthManager::token`]); with the `gateway` feature,
/// [`refresh_task`](Self::refresh_task) does that on a schedule.
///
/// It is cheap to clone; clones share the resolver.
///
/// # Examples
///
/// ```no_run
/// use rda::linked_roles::{LinkedRoles, RoleConnectionMetadata};
/// use rda::model::id::UserId;
/// use rda::oauth::OAuthManager;
///
/// #[derive(RoleConnectionMetadata)]
/// struct Rank {
///     /// Reached at least this level
///     #[meta(integer_gte, name = "Level")]
///     level: i64,
/// }
///
/// async fn level_of(user: UserId) -> rda::Result<i64> {
///     # let _ = user;
///     Ok(7) // read it from your database
/// }
///
/// # async fn run(http: rda::http::client::Http, manager: OAuthManager, query: &str, cookie: &str) -> rda::Result {
/// let linked = LinkedRoles::<Rank>::new(manager)
///     .platform_name("Example Game")
///     .resolve(async |user| Ok(Rank { level: level_of(user).await? }));
///
/// // Once, at deploy: register the records.
/// linked.register_metadata(&http).await?;
///
/// // GET /linked-role (the verification URL): redirect to Discord, and
/// // keep `authorization.state()` in an HTTP-only cookie.
/// let authorization = linked.start().await?;
/// # let _ = authorization.url();
///
/// // GET /callback: store the token and push the values.
/// let done = linked.complete(query).session_state(cookie).await?;
/// println!("{} linked at level {}", done.user.username, done.values.level);
///
/// // Whenever the level changes:
/// linked.push(done.user.id).await?;
/// # Ok(()) }
/// ```
pub struct LinkedRoles<T: RoleMetadata> {
    manager: OAuthManager,
    resolver: Option<Resolver<T>>,
    platform_name: Option<Str>,
}

impl<T: RoleMetadata> LinkedRoles<T> {
    /// Linked roles that authorize users with `manager`. The manager needs
    /// a token store ([`OAuthManagerBuilder::token_key`](crate::oauth::OAuthManagerBuilder::token_key))
    /// for [`push`](Self::push); without one, values can only be pushed in
    /// [`complete`](Self::complete).
    pub fn new(manager: OAuthManager) -> Self {
        Self {
            manager,
            resolver: None,
            platform_name: None,
        }
    }

    /// Sets the platform name shown on users' profiles with the
    /// connection, such as the name of your game (at most 50 characters;
    /// longer names fail each push without sending it).
    #[must_use]
    pub fn platform_name(mut self, name: impl Into<Str>) -> Self {
        self.platform_name = Some(name.into());
        self
    }

    /// Sets how the values of a user are computed: `resolve` gets the
    /// user's ID and returns their values, read from your own storage.
    /// Capture what it needs (a database pool) in the closure.
    ///
    /// An error fails the push it was called for, and
    /// [`complete`](Self::complete) or [`push`](Self::push) return it.
    #[must_use]
    pub fn resolve<F, Fut>(mut self, resolve: F) -> Self
    where
        F: Fn(UserId) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
    {
        self.resolver = Some(Arc::new(move |user| Box::pin(resolve(user))));
        self
    }

    /// The OAuth2 manager.
    pub fn manager(&self) -> &OAuthManager {
        &self.manager
    }

    /// Registers the records of `T` ([`RoleMetadata::records`]) as the
    /// application's role connection metadata, replacing the registered
    /// ones, with the bot's REST client `http`. Returns the records as
    /// Discord stored them.
    ///
    /// Records left out are deleted, so servers lose requirements on them.
    /// Run it when the records change (at deploy), not at every start;
    /// `rda linked-roles sync` does the same from a JSON file of the
    /// records.
    ///
    /// # Errors
    ///
    /// A [`LinkedRolesError`](super::LinkedRolesError) when the records
    /// break Discord's limits (only possible with a hand-written
    /// [`RoleMetadata`]), or the request's error.
    pub async fn register_metadata(
        &self,
        http: &Http,
    ) -> Result<Vec<ApplicationRoleConnectionsMetadataItem>> {
        let records = T::records();
        validate_records(&records)?;
        let application = self.manager.oauth().client_id();
        Ok(http
            .api()
            .update_application_role_connections_metadata(application, records)
            .await?)
    }

    /// Starts a verification: an authorization asking for the `identify`
    /// and `role_connections.write` scopes. Add to it if needed (such as
    /// [`data`](AuthorizeBuilder::data)), then `.await` it for the URL to
    /// redirect the user to and the `state` to keep in their browser
    /// session.
    ///
    /// Discord does not allow PKCE with this scope, so the link has none and
    /// the [`OAuth`](rda_http::oauth::OAuth) client needs its client secret;
    /// without one, awaiting it fails with [`OAuthError::Url`].
    pub fn start(&self) -> AuthorizeBuilder<'_> {
        self.manager
            .authorize()
            .scopes([OAuth2Scope::Identify, OAuth2Scope::RoleConnectionsWrite])
    }

    /// Completes a verification from the query string of the callback
    /// request; `.await` it for the [`Linked`] user.
    ///
    /// It completes the authorization ([`OAuthManager::callback`]), reads
    /// the user, stores their token when the manager has a token store,
    /// computes their values with the resolver and pushes them.
    ///
    /// # Errors
    ///
    /// Awaiting it fails with the errors of [`OAuthManager::callback`], or
    /// when the user cannot be read. The resolver and the push come last:
    /// when one of them fails the user's token is stored already, so
    /// [`push`](Self::push) can be tried again without a new verification.
    pub fn complete<'a>(&'a self, query: &str) -> Complete<'a, T> {
        Complete {
            linked: self,
            query: query.to_owned(),
            session_state: None,
        }
    }

    /// Computes the values of `user` with the resolver and pushes them
    /// with the user's stored token, refreshed first when it is about to
    /// expire. Returns the values pushed.
    ///
    /// # Errors
    ///
    /// - [`OAuthError::Reauthorize`] when the user has no usable token;
    ///   they have to verify again.
    /// - [`HttpError::MissingScope`](rda_http::error::HttpError::MissingScope),
    ///   without sending anything, when the token lacks
    ///   `role_connections.write`.
    /// - An error when no resolver is set, the resolver's error, or the
    ///   request's error.
    pub async fn push(&self, user: UserId) -> Result<T> {
        let values = self.resolve_values(user).await?;
        self.push_values(user, &values).await?;
        Ok(values)
    }

    /// Pushes `values` as the role connection of `user` with the user's
    /// stored token, without the resolver: when the code that changed a
    /// value has the new values at hand.
    ///
    /// # Errors
    ///
    /// The errors of [`push`](Self::push) other than the resolver's.
    pub async fn push_values(&self, user: UserId, values: &T) -> Result<()> {
        let http = self.manager.http(user).await?;
        self.put(&http, values).await
    }

    /// Removes the role connection of `user`, with the user's stored
    /// token: the linked roles that needed it are taken away. The token
    /// stays stored; revoke it with [`OAuthManager::revoke`] to end the
    /// authorization as well.
    ///
    /// # Errors
    ///
    /// The errors of [`push_values`](Self::push_values).
    pub async fn unlink(&self, user: UserId) -> Result<()> {
        let http = self.manager.http(user).await?;
        let application = self.manager.oauth().client_id();
        http.delete_application_user_role_connection(application)
            .await?;
        Ok(())
    }

    async fn resolve_values(&self, user: UserId) -> Result<T> {
        let Some(resolve) = &self.resolver else {
            return Err(Error::internal(
                "the linked roles have no resolver; set one with `LinkedRoles::resolve`",
            ));
        };
        resolve(user).await
    }

    /// Sends `values` with `http`, the user's client.
    async fn put(&self, http: &OAuthHttp, values: &T) -> Result<()> {
        let connection = self.connection(values);
        let application = self.manager.oauth().client_id();
        http.update_application_user_role_connection(application, &connection)
            .await?;
        Ok(())
    }

    fn connection(&self, values: &T) -> RoleConnection {
        let connection = values.to_connection();
        match &self.platform_name {
            Some(name) => connection.platform_name(name.clone()),
            None => connection,
        }
    }
}

impl<T: RoleMetadata> Clone for LinkedRoles<T> {
    fn clone(&self) -> Self {
        Self {
            manager: self.manager.clone(),
            resolver: self.resolver.clone(),
            platform_name: self.platform_name.clone(),
        }
    }
}

impl<T: RoleMetadata> fmt::Debug for LinkedRoles<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkedRoles")
            .field("manager", &self.manager)
            .field("platform_name", &self.platform_name)
            .field("resolver", &self.resolver.is_some())
            .finish()
    }
}

/// A verification to complete; made by [`LinkedRoles::complete`].
/// `.await` it for the [`Linked`] user.
#[must_use = "a verification does nothing until it is awaited"]
pub struct Complete<'a, T: RoleMetadata> {
    linked: &'a LinkedRoles<T>,
    query: String,
    session_state: Option<String>,
}

impl<T: RoleMetadata> Complete<'_, T> {
    /// Requires the callback's `state` to be the one kept in the browser
    /// session that started the verification; see
    /// [`Callback::session_state`](crate::oauth::Callback::session_state).
    pub fn session_state(mut self, state: impl Into<String>) -> Self {
        self.session_state = Some(state.into());
        self
    }
}

impl<'a, T: RoleMetadata> IntoFuture for Complete<'a, T> {
    type Output = Result<Linked<T>>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let linked = self.linked;
            let manager = &linked.manager;
            let mut callback = manager.callback(&self.query);
            if let Some(state) = self.session_state {
                callback = callback.session_state(state);
            }
            let grant = callback.await?;
            let http = grant.http();
            let user = http.get_my_user().await?;
            match manager.save(user.id, grant.token()).await {
                Ok(()) | Err(OAuthError::NoTokenStore) => {}
                Err(error) => return Err(error.into()),
            }
            let values = linked.resolve_values(user.id).await?;
            linked.put(&http, &values).await?;
            Ok(Linked {
                user,
                values,
                data: grant.data().map(<[u8]>::to_vec),
            })
        })
    }
}

impl<T: RoleMetadata> fmt::Debug for Complete<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Complete")
            .field("session_bound", &self.session_state.is_some())
            .finish_non_exhaustive()
    }
}

/// A user who completed the verification: who they are and the values
/// pushed for them.
#[derive(Debug)]
#[non_exhaustive]
pub struct Linked<T> {
    /// The user, as the `identify` scope shows them.
    pub user: UserPii,
    /// The values pushed as their role connection.
    pub values: T,
    /// The data given to [`AuthorizeBuilder::data`] when the verification
    /// started, if any.
    pub data: Option<Vec<u8>>,
}
