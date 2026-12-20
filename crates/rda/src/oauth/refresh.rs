//! Fresh user tokens: proactive, single-flight refresh guarded by a lease
//! per user.
//!
//! Discord rotates refresh tokens: a refresh returns a new refresh token
//! and the old one may stop working. Two refreshes of the same user that
//! run at once would each spend the same refresh token, and the loser
//! could end up with a dead one. So a refresh runs at most once at a time
//! per user: in a process, behind an async lock per user; across
//! processes, behind a lease per user in the store. Whoever waited reads
//! the token the winner stored instead of refreshing again. The new token
//! is written with a compare-and-set on the version that was refreshed,
//! before anyone uses it, so a write from a process that lost its lease
//! cannot replace a newer token.

use std::sync::{Arc, PoisonError, Weak};

use rda_base::time::Clock;
use rda_http::oauth::{OAuthHttp, TokenError, TokenGrant};
use rda_model::id::UserId;
use rda_store::Expect;

use super::tokens::{StoredToken, TokenStore};
use super::{OAuthError, OAuthManager};

/// How often a process that waits for another process's refresh looks
/// for its result.
const POLL: std::time::Duration = std::time::Duration::from_millis(250);

impl OAuthManager {
    /// A valid access token of `user`, refreshed first when it expires
    /// within the refresh margin (60 seconds by default, see
    /// [`OAuthManagerBuilder::refresh_margin`](super::OAuthManagerBuilder::refresh_margin)).
    ///
    /// Concurrent calls for one user share one refresh, also across
    /// processes that share the store; see the module documentation.
    ///
    /// # Errors
    ///
    /// - [`OAuthError::Reauthorize`] when the user has no stored token, or
    ///   it expired and cannot be refreshed: Discord refused the refresh
    ///   token (`invalid_grant`, the user revoked the authorization) or
    ///   there is none. The stored token is deleted; send the user through
    ///   the authorization again.
    /// - [`OAuthError::RefreshBusy`] when another process held the user's
    ///   refresh lease for longer than the lease TTL without storing a
    ///   fresh token.
    /// - [`OAuthError::Http`] when the refresh failed for another reason
    ///   (Discord unreachable); the stored token is kept, so a later call
    ///   can retry.
    /// - [`OAuthError::NoTokenStore`], or the token store's error.
    pub async fn token(&self, user: UserId) -> Result<TokenGrant, OAuthError> {
        let tokens = self.tokens()?;
        let stored = load(tokens, user).await?;
        if !self.is_due(&stored.token) {
            return Ok(stored.token);
        }
        let lock = self.user_lock(user);
        let _held = lock.lock().await;
        let clock = self.clock();
        let deadline = clock.mono().saturating_add(self.inner.lease_ttl);
        let lease_key = self.lease_key(user);
        loop {
            // Whoever held the lock or the lease before may have stored a
            // fresh token meanwhile.
            let stored = load(tokens, user).await?;
            if !self.is_due(&stored.token) {
                return Ok(stored.token);
            }
            let leases = &self.inner.leases;
            if let Some(lease) = leases
                .acquire(&lease_key, &self.inner.owner, self.inner.lease_ttl)
                .await?
            {
                let refreshed = self.refresh(tokens, user).await;
                if let Err(error) = leases.release(&lease).await {
                    // The lease expires by itself; the result stands.
                    tracing::debug!(%error, "the OAuth2 refresh lease could not be released");
                }
                return refreshed;
            }
            if clock.mono() >= deadline {
                return Err(OAuthError::RefreshBusy { user });
            }
            clock.sleep(POLL).await;
        }
    }

    /// A client that makes requests as `user` with a valid access token
    /// (see [`token`](Self::token)), checking the granted scopes before
    /// each request. Ask for a new one for each piece of work rather than
    /// keeping it: it holds the token it was made with.
    ///
    /// # Errors
    ///
    /// The errors of [`token`](Self::token).
    pub async fn http(&self, user: UserId) -> Result<OAuthHttp, OAuthError> {
        let token = self.token(user).await?;
        Ok(OAuthHttp::from_grant(self.inner.oauth.http(), &token))
    }

    /// Ends the authorization of `user`: revokes the stored token at
    /// Discord, which revokes every token of that authorization, and
    /// deletes it. Returns whether the user had a token.
    ///
    /// # Errors
    ///
    /// [`OAuthError::Http`] when Discord could not be reached (the token
    /// is kept, so the call can be retried), [`OAuthError::NoTokenStore`]
    /// or the token store's error.
    pub async fn revoke(&self, user: UserId) -> Result<bool, OAuthError> {
        let tokens = self.tokens()?;
        let Some(stored) = tokens.load(user).await? else {
            return Ok(false);
        };
        let oauth = &self.inner.oauth;
        // discord: developers/topics/oauth2.mdx, "Token Revocation
        // Example" (revoking either token revokes the whole authorization)
        match stored.token.refresh_token() {
            Some(refresh) => oauth.revoke_refresh_token(refresh).await?,
            None => {
                oauth
                    .revoke_access_token(stored.token.access_token())
                    .await?
            }
        }
        tokens.delete(user, Expect::Any).await
    }

    /// Refreshes the token of `user` under the lease.
    async fn refresh(
        &self,
        tokens: &Arc<dyn TokenStore>,
        user: UserId,
    ) -> Result<TokenGrant, OAuthError> {
        // Read again under the lease: the previous holder may have
        // finished between our last read and the acquire.
        let stored = load(tokens, user).await?;
        if !self.is_due(&stored.token) {
            return Ok(stored.token);
        }
        let Some(refresh) = stored.token.refresh_token() else {
            return self.give_up(tokens, user, stored.version).await;
        };
        match self.inner.oauth.refresh(refresh).await {
            Ok(fresh) => match tokens
                .save(user, &fresh, Expect::Version(stored.version))
                .await
            {
                Ok(_) => Ok(fresh),
                // Someone wrote a newer token: use theirs.
                Err(error) if is_conflict(&error) => self.newer(tokens, user, error).await,
                Err(error) => Err(error),
            },
            Err(error)
                if TokenError::from_http_error(&error)
                    .is_some_and(|error| error.is_invalid_grant()) =>
            {
                self.give_up(tokens, user, stored.version).await
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Deletes the dead token at `version` and asks for a new
    /// authorization, unless a newer token was stored meanwhile.
    async fn give_up(
        &self,
        tokens: &Arc<dyn TokenStore>,
        user: UserId,
        version: u64,
    ) -> Result<TokenGrant, OAuthError> {
        match tokens.delete(user, Expect::Version(version)).await {
            Ok(_) => {
                tracing::info!(
                    user = user.get(),
                    "the stored OAuth2 token can no longer be refreshed; it was deleted"
                );
                Err(OAuthError::Reauthorize { user })
            }
            Err(error) if is_conflict(&error) => self.newer(tokens, user, error).await,
            Err(error) => Err(error),
        }
    }

    /// The token another writer stored after a conflict, if it is fresh.
    async fn newer(
        &self,
        tokens: &Arc<dyn TokenStore>,
        user: UserId,
        conflict: OAuthError,
    ) -> Result<TokenGrant, OAuthError> {
        match tokens.load(user).await? {
            Some(stored) if !self.is_due(&stored.token) => Ok(stored.token),
            Some(_) => Err(conflict),
            None => Err(OAuthError::Reauthorize { user }),
        }
    }

    /// Whether `token` expires within the refresh margin.
    fn is_due(&self, token: &TokenGrant) -> bool {
        token.expires_within(self.clock().wall(), self.inner.refresh_margin)
    }

    fn clock(&self) -> &Arc<dyn Clock> {
        self.inner.oauth.http().clock()
    }

    fn lease_key(&self, user: UserId) -> String {
        format!(
            "rda:lease:oauth:{}:{}",
            self.inner.oauth.client_id().get(),
            user.get()
        )
    }

    /// The lock that serialises this process's refreshes of `user`.
    fn user_lock(&self, user: UserId) -> Arc<async_lock::Mutex<()>> {
        let mut locks = self
            .inner
            .locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(lock) = locks.get(&user).and_then(Weak::upgrade) {
            return lock;
        }
        // Drop the entries of finished refreshes so the map stays as small
        // as the number of refreshes in progress.
        locks.retain(|_, lock| lock.strong_count() > 0);
        let lock = Arc::new(async_lock::Mutex::new(()));
        locks.insert(user, Arc::downgrade(&lock));
        lock
    }
}

/// The stored token of `user`, or [`OAuthError::Reauthorize`].
async fn load(tokens: &Arc<dyn TokenStore>, user: UserId) -> Result<StoredToken, OAuthError> {
    tokens
        .load(user)
        .await?
        .ok_or(OAuthError::Reauthorize { user })
}

fn is_conflict(error: &OAuthError) -> bool {
    matches!(error, OAuthError::Store(error) if error.is_conflict())
}
