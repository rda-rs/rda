//! OAuth2 user authorizations: the authorization code grant from the
//! first link to a stored, self-refreshing user token.
//!
//! The protocol pieces live in [`rda::http::oauth`](rda_http::oauth) and
//! need no store: the authorization URL, PKCE, the redirect checks and
//! the token endpoints. This module adds what needs state that outlives
//! one request, kept in the bot's [`Store`]:
//!
//! - **Pending authorizations.** [`OAuthManager::authorize`] makes a
//!   random `state` (128 bits) and, where Discord allows it, a PKCE
//!   verifier, keeps both in the
//!   store for ten minutes and returns the URL to send the user to.
//!   [`OAuthManager::callback`] takes the pending authorization back,
//!   exactly once, checks the `state`, the issuer (`iss`, RFC 9207) and
//!   Discord's answer, and exchanges the code with the verifier. An
//!   unknown, expired or reused `state` is
//!   [`OAuthError::StateMismatch`].
//! - **Stored tokens.** [`OAuthManager::save`] keeps a user's token in a
//!   [`TokenStore`]; [`KvTokenStore`] puts it in the bot's store,
//!   encrypted with AES-256-GCM under a [`TokenKey`] and bound to the
//!   user, so neither the store's operator nor a copied record reveals or
//!   moves it. Access and refresh tokens are typed secrets whose `Debug`
//!   hides them; they are never logged.
//! - **Fresh tokens.** [`OAuthManager::token`] and [`OAuthManager::http`]
//!   return a valid token of a stored user, refreshing it 60 seconds
//!   before it expires. Discord rotates refresh tokens, so concurrent
//!   refreshes of one user would break each other: a refresh runs once
//!   at a time per user, behind a lock in the process and a lease in the
//!   store across processes, and the others read its result. The new
//!   token is stored with a compare-and-set before it is used. A refresh
//!   token Discord refuses deletes the stored token and returns
//!   [`OAuthError::Reauthorize`].
//!
//! # Examples
//!
//! The two routes of a web server that lets users link their Discord
//! account:
//!
//! ```no_run
//! use rda::http::oauth::{ClientSecret, OAuth};
//! use rda::model::application::OAuth2Scope;
//! use rda::model::id::ApplicationId;
//! use rda::oauth::{OAuthManager, TokenKey};
//! use rda::store::Store;
//!
//! # async fn run(http: rda::http::client::Http, store: Store, query: &str) -> rda::Result {
//! let app = ApplicationId::new(157730590492196864).unwrap();
//! let oauth = OAuth::new(&http, app)
//!     .client_secret(ClientSecret::new(std::env::var("DISCORD_CLIENT_SECRET")?))
//!     .redirect_uri("https://example.com/callback");
//! let manager = OAuthManager::builder(oauth, &store)
//!     .token_key(TokenKey::from_env("OAUTH_TOKEN_KEY")?)
//!     .build();
//!
//! // GET /login: send the user to Discord.
//! let authorization = manager
//!     .authorize()
//!     .scopes([OAuth2Scope::Identify, OAuth2Scope::Guilds])
//!     .await?;
//! let redirect_to = authorization.url();
//! # let _ = redirect_to;
//!
//! // GET /callback?code=..&state=..&iss=..: Discord sent the user back.
//! let grant = manager.callback(query).await?;
//! let me = grant.http().get_my_user().await?;
//! manager.save(me.id, grant.token()).await?;
//!
//! // Later, in a job: act as the user, refreshing when needed.
//! let guilds = manager.http(me.id).await?.list_my_guilds().await?;
//! # let _ = guilds;
//! # Ok(())
//! # }
//! ```

use std::collections::HashMap;
use std::fmt;
use std::hash::BuildHasher as _;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use rda_http::error::HttpError;
use rda_http::oauth::{AuthorizationUrlError, OAuth, RedirectError};
use rda_model::id::UserId;
use rda_rt::crypto::RandomError;
use rda_store::{Expect, Kv, LeaseStore, StoreError};

use crate::store::Store;

mod codec;
mod pending;
mod refresh;
mod tokens;

pub use self::pending::{Authorization, AuthorizeBuilder, Callback, Grant};
pub use self::tokens::{KvTokenStore, StoredToken, TokenKey, TokenKeyError, TokenStore};
pub use rda_http::oauth::{
    AccessToken, ClientSecret, ISSUER, OAuthHttp, Prompt, RefreshToken, ScopeSet, TokenGrant,
};

/// How long a pending authorization waits for its callback unless
/// [`OAuthManagerBuilder::pending_ttl`] says otherwise: 10 minutes, long
/// enough to read Discord's consent page and log in on the way.
pub const DEFAULT_PENDING_TTL: Duration = Duration::from_secs(10 * 60);

/// How long before its expiry a stored token is refreshed unless
/// [`OAuthManagerBuilder::refresh_margin`] says otherwise: 60 seconds, so
/// a token handed out is good for at least that long.
pub const DEFAULT_REFRESH_MARGIN: Duration = Duration::from_secs(60);

/// How long one process may hold a user's refresh lease unless
/// [`OAuthManagerBuilder::refresh_lease_ttl`] says otherwise: 30 seconds,
/// longer than a refresh request takes. It is renewed while the refresh
/// runs. A process that crashes while
/// refreshing blocks that user's refreshes, and those of the few users who
/// share the lease, for at most this long.
pub const DEFAULT_REFRESH_LEASE_TTL: Duration = Duration::from_secs(30);

/// Runs the authorization code grant against the bot's [`Store`]: makes
/// authorization links and completes their callbacks.
///
/// Build one per application with [`builder`](Self::builder) and share
/// it: it is cheap to clone, and every clone uses the same state. Every
/// process of a bot that shares the store (Redis, Postgres) can answer
/// the callback of a link another process made.
///
/// See the [module documentation](self) for the flow.
#[derive(Clone)]
pub struct OAuthManager {
    inner: Arc<Inner>,
}

struct Inner {
    oauth: OAuth,
    kv: Arc<dyn Kv>,
    leases: Arc<dyn LeaseStore>,
    tokens: Option<Arc<dyn TokenStore>>,
    pending_ttl: Duration,
    refresh_margin: Duration,
    lease_ttl: Duration,
    /// This manager's name as a lease owner, unique per manager.
    owner: String,
    /// The lock of each refresh lease in use in this process, by its number.
    locks: Mutex<HashMap<u64, Weak<async_lock::Mutex<()>>>>,
    /// Refreshed tokens that could not be saved yet, with the version of
    /// the stored token each replaces.
    kept: Mutex<HashMap<UserId, (u64, TokenGrant)>>,
}

impl OAuthManager {
    /// Starts a manager for the OAuth2 client `oauth`, keeping its state
    /// in `store`.
    ///
    /// `oauth` must have the redirect URI registered for the application
    /// ([`OAuth::redirect_uri`]); a confidential client (a web server)
    /// also sets its client secret.
    pub fn builder(oauth: OAuth, store: &Store) -> OAuthManagerBuilder {
        OAuthManagerBuilder {
            oauth,
            store: store.clone(),
            tokens: None,
            pending_ttl: DEFAULT_PENDING_TTL,
            refresh_margin: DEFAULT_REFRESH_MARGIN,
            lease_ttl: DEFAULT_REFRESH_LEASE_TTL,
        }
    }

    /// The OAuth2 client, for the requests this manager does not wrap
    /// (client credentials, a bot invite URL).
    pub fn oauth(&self) -> &OAuth {
        &self.inner.oauth
    }

    /// Stores `token` as the token of `user`, replacing any earlier one:
    /// after a [`callback`](Self::callback), with the user's ID read from
    /// [`OAuthHttp::get_my_user`].
    ///
    /// # Errors
    ///
    /// [`OAuthError::NoTokenStore`] when the manager has no token store,
    /// or the store's error.
    pub async fn save(&self, user: UserId, token: &TokenGrant) -> Result<(), OAuthError> {
        self.tokens()?.save(user, token, Expect::Any).await?;
        Ok(())
    }

    /// Deletes the stored token of `user` without telling Discord; returns
    /// whether there was one. To end the authorization at Discord too,
    /// revoke the token first.
    ///
    /// # Errors
    ///
    /// [`OAuthError::NoTokenStore`] when the manager has no token store,
    /// or the store's error.
    pub async fn forget(&self, user: UserId) -> Result<bool, OAuthError> {
        let deleted = self.tokens()?.delete(user, Expect::Any).await?;
        // Also a refreshed token that could not be saved.
        self.kept().remove(&user);
        Ok(deleted)
    }

    /// The stored token of `user` as it is, without refreshing it, or
    /// `None` when there is none.
    ///
    /// # Errors
    ///
    /// [`OAuthError::NoTokenStore`] when the manager has no token store,
    /// or the store's error.
    pub async fn stored(&self, user: UserId) -> Result<Option<TokenGrant>, OAuthError> {
        Ok(self.tokens()?.load(user).await?.map(|stored| stored.token))
    }

    fn tokens(&self) -> Result<&Arc<dyn TokenStore>, OAuthError> {
        self.inner.tokens.as_ref().ok_or(OAuthError::NoTokenStore)
    }

    /// The store key of the pending authorization with `state`: a hash,
    /// so the state itself is not visible in the store's key space.
    fn pending_key(&self, state: &str) -> String {
        let hash = rda_rt::crypto::hmac_sha256(b"rda-oauth-state", state.as_bytes());
        let mut key = format!("rda:oauth:{}:state:", self.inner.oauth.client_id().get());
        for byte in &hash[..16] {
            key.push_str(&format!("{byte:02x}"));
        }
        key
    }
}

impl fmt::Debug for OAuthManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthManager")
            .field("oauth", &self.inner.oauth)
            .field("pending_ttl", &self.inner.pending_ttl)
            .field("refresh_margin", &self.inner.refresh_margin)
            .field("tokens", &self.inner.tokens.is_some())
            .finish_non_exhaustive()
    }
}

/// Configures an [`OAuthManager`]; made by [`OAuthManager::builder`].
#[must_use = "call `build` to create the manager"]
pub struct OAuthManagerBuilder {
    oauth: OAuth,
    store: Store,
    tokens: Option<Arc<dyn TokenStore>>,
    pending_ttl: Duration,
    refresh_margin: Duration,
    lease_ttl: Duration,
}

impl OAuthManagerBuilder {
    /// Keeps user tokens in the manager's store, encrypted with `key`
    /// ([`KvTokenStore`]).
    pub fn token_key(self, key: TokenKey) -> Self {
        let application = self.oauth.client_id();
        let tokens = KvTokenStore::new(&self.store, application, key);
        self.tokens(tokens)
    }

    /// Keeps user tokens in `tokens`, such as a [`KvTokenStore`] with a
    /// [previous key](KvTokenStore::previous_key) or a store of your own.
    pub fn tokens(mut self, tokens: impl TokenStore) -> Self {
        self.tokens = Some(Arc::new(tokens));
        self
    }

    /// How long an authorization link stays valid: a callback that comes
    /// later fails with [`OAuthError::StateMismatch`].
    /// [`DEFAULT_PENDING_TTL`] (10 minutes) by default; raised to one
    /// second when shorter.
    pub fn pending_ttl(mut self, ttl: Duration) -> Self {
        self.pending_ttl = ttl.max(Duration::from_secs(1));
        self
    }

    /// How long before its expiry a stored token is refreshed by
    /// [`OAuthManager::token`]; [`DEFAULT_REFRESH_MARGIN`] (60 seconds) by
    /// default. A token that came without a refresh token is deleted that
    /// long before its expiry instead, and the user has to authorize again.
    pub fn refresh_margin(mut self, margin: Duration) -> Self {
        self.refresh_margin = margin;
        self
    }

    /// How long a user's refresh lease lasts after the process that holds
    /// it is gone (it is renewed while the refresh runs), and how
    /// long another waits for it; [`DEFAULT_REFRESH_LEASE_TTL`] (30
    /// seconds) by default, raised to one second when shorter.
    pub fn refresh_lease_ttl(mut self, ttl: Duration) -> Self {
        self.lease_ttl = ttl.max(Duration::from_secs(1));
        self
    }

    /// Creates the manager.
    pub fn build(self) -> OAuthManager {
        let clock = self.oauth.http().clock();
        let owner = format!(
            "rda-oauth-{:016x}",
            std::hash::RandomState::new().hash_one((clock.mono(), clock.wall()))
        );
        OAuthManager {
            inner: Arc::new(Inner {
                kv: Arc::clone(self.store.kv()),
                leases: Arc::clone(self.store.leases()),
                oauth: self.oauth,
                tokens: self.tokens,
                pending_ttl: self.pending_ttl,
                refresh_margin: self.refresh_margin,
                lease_ttl: self.lease_ttl,
                owner,
                locks: Mutex::default(),
                kept: Mutex::default(),
            }),
        }
    }
}

impl fmt::Debug for OAuthManagerBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OAuthManagerBuilder")
            .field("oauth", &self.oauth)
            .field("pending_ttl", &self.pending_ttl)
            .field("tokens", &self.tokens.is_some())
            .field("refresh_margin", &self.refresh_margin)
            .field("lease_ttl", &self.lease_ttl)
            .finish_non_exhaustive()
    }
}

/// Why an OAuth2 operation of this module failed.
///
/// Converts into [`rda::Error`](crate::Error) with `?`.
#[derive(Debug)]
#[non_exhaustive]
pub enum OAuthError {
    /// The callback's `state` names no pending authorization: it is
    /// unknown (forged, or made by another application), expired, or was
    /// already used. Send the user back to the start; never exchange
    /// anything after this error.
    StateMismatch,
    /// The callback is not a complete answer of Discord: the issuer is
    /// not Discord (a possible mix-up attack), Discord reported an error
    /// (such as `access_denied` when the user cancelled), or there is no
    /// code or no `state`.
    Redirect(RedirectError),
    /// The authorization URL is invalid, such as a scope with a space.
    Url(AuthorizationUrlError),
    /// A request to Discord failed.
    Http(HttpError),
    /// The store failed.
    Store(StoreError),
    /// No secure random value could be drawn for a `state` or verifier.
    Random(RandomError),
    /// A stored record could not be read: it was written by an
    /// incompatible version or damaged.
    Corrupt(&'static str),
    /// The stored token of the user could not be decrypted: it was
    /// written under a key the token store does not have (a lost or
    /// rotated key without [`KvTokenStore::previous_key`]) or was changed.
    /// The user has to authorize again.
    #[non_exhaustive]
    Decrypt {
        /// The user.
        user: UserId,
    },
    /// A token could not be encrypted for storage.
    Encrypt,
    /// The user has no stored token, or it expired and cannot be
    /// refreshed (Discord refused the refresh token, or there is none);
    /// a dead token was deleted. Send the user through the authorization
    /// again.
    #[non_exhaustive]
    Reauthorize {
        /// The user.
        user: UserId,
    },
    /// Another process held the user's refresh lease for the whole lease
    /// TTL without storing a fresh token. Try again later.
    #[non_exhaustive]
    RefreshBusy {
        /// The user.
        user: UserId,
    },
    /// The operation needs a token store, and the manager has none: set
    /// one with [`OAuthManagerBuilder::token_key`] or
    /// [`OAuthManagerBuilder::tokens`].
    NoTokenStore,
}

impl fmt::Display for OAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StateMismatch => f.write_str(
                "the OAuth2 callback's state is unknown, expired or already used; start the \
                 authorization again",
            ),
            Self::Redirect(error) => write!(f, "the OAuth2 callback failed its checks: {error}"),
            Self::Url(error) => write!(f, "the OAuth2 authorization URL is invalid: {error}"),
            Self::Http(error) => write!(f, "an OAuth2 request failed: {error}"),
            Self::Store(error) => write!(f, "the OAuth2 state could not be stored: {error}"),
            Self::Random(error) => write!(f, "{error}"),
            Self::Corrupt(what) => write!(f, "the stored {what} is unreadable"),
            Self::Decrypt { user } => write!(
                f,
                "the stored OAuth2 token of user {user} could not be decrypted: the token key \
                 differs from the one it was written with, or the record was changed"
            ),
            Self::Encrypt => f.write_str("an OAuth2 token could not be encrypted"),
            Self::Reauthorize { user } => write!(
                f,
                "user {user} has no usable OAuth2 token; send them through the authorization \
                 again"
            ),
            Self::RefreshBusy { user } => write!(
                f,
                "another process is still refreshing the OAuth2 token of user {user}; try again \
                 later"
            ),
            Self::NoTokenStore => f.write_str(
                "the OAuth2 manager has no token store; set one with \
                 `OAuthManagerBuilder::token_key`",
            ),
        }
    }
}

impl std::error::Error for OAuthError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Redirect(error) => Some(error),
            Self::Url(error) => Some(error),
            Self::Http(error) => Some(error),
            Self::Store(error) => Some(error),
            Self::Random(error) => Some(error),
            _ => None,
        }
    }
}

impl From<StoreError> for OAuthError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

impl From<HttpError> for OAuthError {
    fn from(error: HttpError) -> Self {
        Self::Http(error)
    }
}

/// `N` bytes from the secure random source.
fn random<const N: usize>() -> Result<[u8; N], OAuthError> {
    let mut bytes = [0; N];
    rda_rt::crypto::fill_random(&mut bytes).map_err(OAuthError::Random)?;
    Ok(bytes)
}

#[cfg(test)]
pub(crate) mod tests;
