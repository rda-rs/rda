//! Fresh user tokens: proactive, single-flight refresh guarded by a lease
//! per user.
//!
//! Discord rotates refresh tokens: a refresh returns a new refresh token
//! and the old one may stop working. Two refreshes of the same user that
//! run at once would each spend the same refresh token, and the loser
//! could end up with a dead one. So a refresh runs at most once at a time
//! per user: in a process, behind an async lock per user; across
//! processes, behind a lease in the store. Whoever waited reads
//! the token the winner stored instead of refreshing again. The new token
//! is written with a compare-and-set on the version that was refreshed,
//! before anyone uses it, so a write from a process that lost its lease
//! cannot replace a newer token.
//!
//! The locks and leases have a fixed number of names ([`LEASES`]), each for
//! a part of the users: a store keeps a record of every lease name it ever
//! saw, so one per user would grow with the users and outlive them. Two
//! users with the same name wait for each other.
//!
//! Once Discord answered, the new refresh token exists only in this
//! process until it is saved. So a refresh runs in a task of its own, which
//! a caller that gives up (a handler's timeout, a dropped future) does not
//! stop; the holder renews its lease while it runs; and a save that fails
//! is tried again, at last with the next call for the user.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, Weak};
use std::time::Duration;

use rda_base::time::Clock;
use rda_http::client::Priority;
use rda_http::oauth::{OAuthHttp, TokenError, TokenGrant};
use rda_model::id::UserId;
use rda_store::{Expect, Lease};
use tracing::Instrument as _;

use super::tokens::{StoredToken, TokenStore};
use super::{OAuthError, OAuthManager};
use crate::race::{Either, first};

/// How often a process that waits for another process's refresh looks
/// for its result.
const POLL: Duration = Duration::from_millis(250);

/// How many leases the users are spread over. Every process of a bot must
/// use the same number.
const LEASES: u64 = 1024;

/// The waits before a refreshed token that could not be saved is saved
/// again.
const SAVE_RETRIES: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_secs(1),
    Duration::from_secs(4),
];

impl OAuthManager {
    /// A valid access token of `user`, refreshed first when it expires
    /// within the refresh margin (60 seconds by default, see
    /// [`OAuthManagerBuilder::refresh_margin`](super::OAuthManagerBuilder::refresh_margin)).
    ///
    /// Concurrent calls for one user share one refresh, also across
    /// processes that share the store; see the module documentation.
    ///
    /// A token that was refreshed but could not be saved is returned all the
    /// same (an error is logged): this process keeps it and saves it with a
    /// later call for the user. Dropping the returned future does not stop a
    /// refresh that was sent.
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
        // In a task of its own: a caller that gives up must not drop a new
        // refresh token between Discord's reply and the save.
        let this = self.clone();
        let refresh = async move { this.refreshed(user).await }.in_current_span();
        let priority = Priority::current();
        let refresh = async move {
            match priority {
                Some(priority) => priority.scope(refresh).await,
                None => refresh.await,
            }
        };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return refresh.await;
        };
        match runtime.spawn(refresh).await {
            Ok(refreshed) => refreshed,
            Err(error) => match error.try_into_panic() {
                Ok(panic) => std::panic::resume_unwind(panic),
                // The runtime is shutting down.
                Err(_) => Err(OAuthError::RefreshBusy { user }),
            },
        }
    }

    /// The token of `user` after this process's or another one's refresh.
    async fn refreshed(&self, user: UserId) -> Result<TokenGrant, OAuthError> {
        let tokens = self.tokens()?;
        let lock = self.lease_lock(user);
        let _held = lock.lock().await;
        if let Some(token) = self.save_kept(tokens, user).await? {
            return Ok(token);
        }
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
                let refreshed = {
                    let refresh = std::pin::pin!(self.refresh(tokens, user));
                    let keep = std::pin::pin!(self.keep(&lease));
                    match first(refresh, keep).await {
                        Either::Left(refreshed) => refreshed,
                        Either::Right(never) => match never {},
                    }
                };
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
        // A refreshed token that could not be saved replaces the stored one,
        // unless the user authorized again since: that one is another
        // authorization, which revoking the old token would leave alive.
        let kept = self.kept().get(&user).cloned();
        let token = match kept {
            Some((version, token)) if version == stored.version => token,
            _ => stored.token,
        };
        // discord: developers/topics/oauth2.mdx, "Token Revocation
        // Example" (revoking either token revokes the whole authorization)
        match token.refresh_token() {
            Some(refresh) => oauth.revoke_refresh_token(refresh).await?,
            None => oauth.revoke_access_token(token.access_token()).await?,
        }
        // Only now: after a failed request the next call needs it again.
        self.kept().remove(&user);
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
            Ok(fresh) => self.store(tokens, user, fresh, stored.version).await,
            Err(error)
                if TokenError::from_http_error(&error)
                    .is_some_and(|error| error.is_invalid_grant()) =>
            {
                self.give_up(tokens, user, stored.version).await
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Saves the token `fresh` that replaces the one at `version`, trying
    /// again when the store fails. If it keeps failing the token is still
    /// returned, and kept for [`save_kept`](Self::save_kept).
    async fn store(
        &self,
        tokens: &Arc<dyn TokenStore>,
        user: UserId,
        fresh: TokenGrant,
        version: u64,
    ) -> Result<TokenGrant, OAuthError> {
        let mut waits = SAVE_RETRIES.iter();
        loop {
            let error = match tokens.save(user, &fresh, Expect::Version(version)).await {
                Ok(_) => return Ok(fresh),
                // Someone wrote a newer token: use theirs.
                Err(error) if is_conflict(&error) => {
                    return self.newer(tokens, user, error).await;
                }
                Err(error) => error,
            };
            let Some(wait) = waits.next() else {
                tracing::error!(
                    user = user.get(),
                    %error,
                    "a refreshed OAuth2 token could not be saved; this process keeps it and tries \
                     again with the next request for the user"
                );
                self.kept().insert(user, (version, fresh.clone()));
                return Ok(fresh);
            };
            tracing::warn!(user = user.get(), %error, "could not save a refreshed OAuth2 token; trying again");
            self.clock().sleep(*wait).await;
        }
    }

    /// Saves the token that an earlier refresh could not, if there is one
    /// and nothing else was stored since. While the store still refuses it,
    /// returns it if it is good for use.
    async fn save_kept(
        &self,
        tokens: &Arc<dyn TokenStore>,
        user: UserId,
    ) -> Result<Option<TokenGrant>, OAuthError> {
        let Some((version, token)) = self.kept().get(&user).cloned() else {
            return Ok(None);
        };
        match tokens.save(user, &token, Expect::Version(version)).await {
            Ok(_) => {}
            Err(error) if is_conflict(&error) => {}
            // Refreshing with the stored token would spend a dead refresh
            // token, so nothing can be done before this one is saved.
            Err(_) if !self.is_due(&token) => return Ok(Some(token)),
            Err(error) => return Err(error),
        }
        self.kept().remove(&user);
        Ok(None)
    }

    /// The refreshed tokens that could not be saved, by user, with the
    /// version of the stored token each replaces.
    pub(super) fn kept(&self) -> std::sync::MutexGuard<'_, HashMap<UserId, (u64, TokenGrant)>> {
        self.inner
            .kept
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Renews `lease` while a refresh runs: a refresh that waits for a rate
    /// limit can outlast it, and another process would then spend the same
    /// refresh token.
    ///
    /// A lease that was lost is not renewed again, since that cannot succeed.
    /// The refresh goes on all the same: Discord may have taken the old
    /// refresh token already, and the save checks the version it replaces.
    pub(super) async fn keep(&self, lease: &Lease) -> std::convert::Infallible {
        let ttl = self.inner.lease_ttl;
        let mut lease = lease.clone();
        loop {
            self.clock().sleep(ttl / 3).await;
            match self.inner.leases.renew(&lease, ttl).await {
                Ok(renewed) => lease = renewed,
                Err(error) if error.is_conflict() => {
                    tracing::warn!(%error, "lost the lease of an OAuth2 token refresh");
                    break;
                }
                Err(error) => {
                    tracing::warn!(%error, "could not renew the lease of an OAuth2 token refresh");
                }
            }
        }
        std::future::pending().await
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

    /// The name of the lease that guards the refreshes of `user`.
    pub(super) fn lease_key(&self, user: UserId) -> String {
        format!(
            "rda:lease:oauth:{}:{}",
            self.inner.oauth.client_id().get(),
            lease_of(user)
        )
    }

    /// The lock that serialises this process's refreshes under the lease of
    /// `user`: this process takes it as one owner, so the lease itself does
    /// not keep two of its refreshes apart.
    fn lease_lock(&self, user: UserId) -> Arc<async_lock::Mutex<()>> {
        let lease = lease_of(user);
        let mut locks = self
            .inner
            .locks
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(lock) = locks.get(&lease).and_then(Weak::upgrade) {
            return lock;
        }
        // Drop the entries of finished refreshes so the map stays as small
        // as the number of refreshes in progress.
        locks.retain(|_, lock| lock.strong_count() > 0);
        let lock = Arc::new(async_lock::Mutex::new(()));
        locks.insert(lease, Arc::downgrade(&lock));
        lock
    }
}

/// Which of the [`LEASES`] guards the refreshes of `user`.
fn lease_of(user: UserId) -> u64 {
    // discord: discord-api-docs developers/reference.mdx, "Snowflakes": the
    // milliseconds since 2015 are above the 22 lowest bits, most of which
    // are the same for many IDs.
    (user.get() >> 22) % LEASES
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
