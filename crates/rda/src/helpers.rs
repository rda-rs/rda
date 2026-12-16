//! Helpers on top of the lower-level crates: planning
//! [role and channel moves](positions), merging
//! [permission overwrite edits](overwrites) and, with the `cache` feature,
//! refreshing a cached guild over REST and the
//! [permission preflight].
//!
#![cfg_attr(feature = "cache", doc = "[permission preflight]: preflight")]
#![cfg_attr(
    not(feature = "cache"),
    doc = "[permission preflight]: crate#feature-flags"
)]

pub mod overwrites;
pub mod positions;
#[cfg(feature = "cache")]
pub mod preflight;

#[cfg(feature = "cache")]
pub use self::refresh::{RefreshError, refresh_guild};

#[cfg(feature = "cache")]
mod refresh {
    use rda_cache::{Cache, CacheCommand, GuildRefresh, SubmitError};
    use rda_http::client::Http;
    use rda_http::error::HttpError;
    use rda_model::id::GuildId;

    /// Why [`refresh_guild`] failed.
    #[derive(Debug)]
    #[non_exhaustive]
    pub enum RefreshError {
        /// A REST request failed; the guild keeps its old data and state.
        Http(HttpError),
        /// The refresh could not be queued for the guild's writer.
        Submit(SubmitError),
    }

    impl std::fmt::Display for RefreshError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Http(error) => write!(f, "refreshing the guild over REST failed: {error}"),
                Self::Submit(error) => write!(f, "queuing the guild refresh failed: {error}"),
            }
        }
    }

    impl std::error::Error for RefreshError {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            match self {
                Self::Http(error) => Some(error),
                Self::Submit(error) => Some(error),
            }
        }
    }

    /// Fetches guild `guild` over REST and queues its data for the cache's
    /// writer as a [`CacheCommand::Refresh`], which replaces the guild's data if
    /// it is not `Ready` (for example `Suspect` after a failed update).
    ///
    /// The guild's [`version`](rda_cache::GuildCache::version) is read before
    /// the first request. If gateway events change the guild while the
    /// requests are in flight, the REST copy is partly older than the cache:
    /// the refresh then only fills gaps (it never brings back a deleted
    /// channel or drops a new one) and leaves the guild in its state. Check
    /// [`GuildCache::state`](rda_cache::GuildCache::state) after the command
    /// ran and call this again, about a second later, while it is not
    /// `Ready`.
    ///
    /// It sends four requests, one after another: the guild, its channels, its
    /// active threads, and the bot's own member (skipped if the cache has not
    /// seen a `READY`, since the bot's user ID is not known then). Call it at
    /// most about once a second per guild; it competes with the bot's other
    /// requests for rate limits.
    ///
    /// The gateway bot client already calls this for every `Suspect` guild,
    /// unless `ClientBuilder::cache_refresh(false)` turned that off; call it
    /// yourself for other caches, or after turning that off.
    ///
    /// # Errors
    ///
    /// [`RefreshError::Http`] if a request fails (nothing is queued), and
    /// [`RefreshError::Submit`] if the command cannot be queued.
    pub async fn refresh_guild(
        http: &Http,
        cache: &Cache,
        guild: GuildId,
    ) -> Result<(), RefreshError> {
        let base_version = cache.guild(guild).map(|cached| cached.version());
        let metadata = http
            .api()
            .get_guild(guild)
            .await
            .map_err(RefreshError::Http)?;
        let channels = http
            .api()
            .list_guild_channels(guild)
            .await
            .map_err(RefreshError::Http)?;
        let threads = http
            .api()
            .get_active_guild_threads(guild)
            .await
            .map_err(RefreshError::Http)?;
        let current_member = match cache.current_user_id() {
            Some(user) => Some(
                http.api()
                    .get_guild_member(guild, user)
                    .await
                    .map_err(RefreshError::Http)?,
            ),
            None => None,
        };
        let mut refresh = GuildRefresh::new(metadata.into(), channels, threads, current_member);
        if let Some(version) = base_version {
            refresh = refresh.with_base_version(version);
        }
        cache
            .submit(CacheCommand::Refresh(Box::new(refresh)))
            .map_err(RefreshError::Submit)
    }
}
