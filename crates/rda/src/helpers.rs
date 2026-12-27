//! Helpers on top of the lower-level crates: planning
//! [role and channel moves](positions), merging
//! [permission overwrite edits](overwrites) and, with the `cache` feature,
//! refreshing a cached guild over REST, the [permission preflight], the
//! [moderation predicates] (`bannable`, `kickable`, ...), a
//! [lasting typing indicator], [edits at a steady pace] and `content_safe`, which writes mentions
//! in text as cached names.
//!
#![cfg_attr(feature = "cache", doc = "[permission preflight]: preflight")]
#![cfg_attr(
    not(feature = "cache"),
    doc = "[permission preflight]: crate#feature-flags"
)]
#![cfg_attr(
    all(feature = "cache", feature = "framework"),
    doc = "[moderation predicates]: moderation"
)]
#![cfg_attr(
    not(all(feature = "cache", feature = "framework")),
    doc = "[moderation predicates]: crate#feature-flags"
)]
#![cfg_attr(feature = "framework", doc = "[lasting typing indicator]: typing")]
#![cfg_attr(feature = "framework", doc = "[edits at a steady pace]: refresher")]
#![cfg_attr(
    not(feature = "framework"),
    doc = "[edits at a steady pace]: crate#feature-flags"
)]
#![cfg_attr(
    not(feature = "framework"),
    doc = "[lasting typing indicator]: crate#feature-flags"
)]

#[cfg(all(feature = "cache", feature = "framework"))]
pub mod channels;
#[cfg(feature = "cache")]
pub(crate) mod clean;
#[cfg(feature = "framework")]
pub(crate) mod later;
#[cfg(all(feature = "cache", feature = "framework"))]
pub mod moderation;
pub mod overwrites;
pub mod positions;
#[cfg(feature = "cache")]
pub mod preflight;
#[cfg(feature = "framework")]
pub mod refresher;
#[cfg(all(feature = "cache", feature = "framework"))]
pub mod roles;
#[cfg(feature = "framework")]
pub mod typing;

#[cfg(feature = "cache")]
pub use self::clean::content_safe;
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
        /// The bot is no longer in the guild: Discord answered the request
        /// with `Unknown Guild`, or `GET /guilds/{id}` with
        /// `Missing Access`. Its removal from the cache is queued for the
        /// guild's writer (see [`CacheCommand::RemoveGuild`]); do not
        /// refresh it again.
        Gone(HttpError),
    }

    impl RefreshError {
        /// Whether the refresh failed because the bot is no longer in the
        /// guild ([`Gone`](Self::Gone)).
        pub fn is_gone(&self) -> bool {
            matches!(self, Self::Gone(_))
        }
    }

    impl std::fmt::Display for RefreshError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Http(error) => write!(f, "refreshing the guild over REST failed: {error}"),
                Self::Submit(error) => write!(f, "queuing the guild refresh failed: {error}"),
                Self::Gone(error) => write!(
                    f,
                    "the bot is no longer in the guild, so it is removed from the cache: {error}"
                ),
            }
        }
    }

    impl std::error::Error for RefreshError {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            match self {
                Self::Http(error) | Self::Gone(error) => Some(error),
                Self::Submit(error) => Some(error),
            }
        }
    }

    /// Fetches guild `guild` over REST and queues its data for the cache's
    /// writer as a [`CacheCommand::Refresh`], which replaces the guild's data if
    /// it is neither `Ready` nor `Partial` (for example `Suspect` after a
    /// failed update) and makes it
    /// [`Partial`](rda_cache::GuildCacheState::Partial).
    ///
    /// The guild's [`version`](rda_cache::GuildCache::version) is read before
    /// the first request. If gateway events change the guild while the
    /// requests are in flight, the REST copy is partly older than the cache:
    /// the refresh then only fills gaps (it never brings back a deleted
    /// channel or drops a new one) and leaves the guild in its state. Check
    /// [`GuildCache::state`](rda_cache::GuildCache::state) after the command
    /// ran and call this again, about a second later, while it is still
    /// `Suspect`.
    ///
    /// It sends five requests, one after another: the guild, its channels,
    /// its active threads, the bot's own member and the bot's own voice
    /// state (the last two skipped if the cache has not seen a `READY`,
    /// since the bot's user ID is not known then). Call it at most about
    /// once a second per guild; it competes with the bot's other requests
    /// for rate limits.
    ///
    /// The bot's own voice state matters to voice: whether and where the
    /// bot is connected. Discord answers `Unknown Voice State` when the bot
    /// is in no voice channel of the guild, which the refresh records as
    /// such. If that request fails otherwise, the rest of the refresh still
    /// goes ahead and the bot's voice state stays as the cache has it.
    ///
    /// # What a refresh does not restore
    ///
    /// Only the guild's structure (metadata, roles, emojis, stickers,
    /// channels), its active threads and the bot's own member and voice
    /// state come back, which is why the guild is `Partial` afterwards
    /// rather than `Ready`.
    /// The rest of what a `GUILD_CREATE` carries stays as the cache had it,
    /// which for a guild the cache never filled (its `GUILD_CREATE` was
    /// lost) means empty, until the guild's next `GUILD_CREATE` (a new
    /// session):
    ///
    /// - **Other users' voice states:** REST has no list of a guild's voice
    ///   states, only one user's at a time
    ///   (`GET /guilds/{id}/voice-states/{user id}`), so who is in a voice
    ///   channel cannot be read back in bulk.
    /// - **Presences:** REST has no endpoint for presences at all.
    /// - **Other members:** listing them over REST (`GET
    ///   /guilds/{id}/members`, 1000 per page) needs the privileged
    ///   `GUILD_MEMBERS` intent and many requests for a large guild, so it
    ///   is not part of a refresh. Request them over the gateway with
    ///   `Client::request_members` (opcode 8) when the bot needs them; with
    ///   `presences` set and the `GUILD_PRESENCES` intent the answer
    ///   carries their presences too. The client does not do this by
    ///   itself.
    /// - Stage instances and scheduled events, which a refresh does not
    ///   fetch either.
    ///
    /// The gateway bot client already calls this for every `Suspect` guild,
    /// unless `ClientBuilder::cache_refresh(false)` turned that off; call it
    /// yourself for other caches, or after turning that off.
    ///
    /// If Discord says the bot is no longer in the guild, the guild is
    /// removed from the cache instead, as a `GUILD_DELETE` for a guild the
    /// bot left would remove it (its `GUILD_DELETE` may have been lost):
    /// see [`RefreshError::Gone`]. The removal is skipped if events changed
    /// the guild meanwhile, for example because the bot was added back.
    /// When the guild's writer removes it, the gateway pipeline dispatches a
    /// `GUILD_DELETE` for it in place of the lost one, so per-guild handler
    /// state, health readiness and `GuildDelete` handlers learn of the
    /// removal as they would from Discord.
    ///
    /// # Errors
    ///
    /// [`RefreshError::Http`] if a request fails (nothing is queued),
    /// [`RefreshError::Gone`] if the bot is no longer in the guild (its
    /// removal is queued), and [`RefreshError::Submit`] if a command cannot
    /// be queued.
    // discord: developers/resources/voice.mdx, "Get User Voice State" (one
    // user per request, no list) and "Get Current User Voice State";
    // developers/topics/opcodes-and-status-codes.mdx, 10065 "Unknown voice
    // state"; developers/resources/guild.mdx, "List Guild Members"
    // (GUILD_MEMBERS intent, at most 1000 per request).
    pub async fn refresh_guild(
        http: &Http,
        cache: &Cache,
        guild: GuildId,
    ) -> Result<(), RefreshError> {
        let base_version = cache.guild(guild).map(|cached| cached.version());
        let failed = |guild_request: bool| {
            move |error: HttpError| {
                if is_not_a_member(&error, guild_request) {
                    RefreshError::Gone(error)
                } else {
                    RefreshError::Http(error)
                }
            }
        };
        let fetched = async {
            let metadata = http.api().get_guild(guild).await.map_err(failed(true))?;
            let channels = http
                .api()
                .list_guild_channels(guild)
                .await
                .map_err(failed(false))?;
            let threads = http
                .api()
                .get_active_guild_threads(guild)
                .await
                .map_err(failed(false))?;
            let current_member = match cache.current_user_id() {
                Some(user) => Some(
                    http.api()
                        .get_guild_member(guild, user)
                        .await
                        .map_err(failed(false))?,
                ),
                None => None,
            };
            let voice_state = match cache.current_user_id() {
                Some(_) => own_voice_state(http, guild).await?,
                None => None,
            };
            Ok((metadata, channels, threads, current_member, voice_state))
        };
        let (metadata, channels, threads, current_member, voice_state) = match fetched.await {
            Ok(fetched) => fetched,
            Err(gone @ RefreshError::Gone(_)) => {
                if let Some(base_version) = base_version {
                    cache
                        .submit(CacheCommand::RemoveGuild {
                            guild_id: guild,
                            base_version,
                        })
                        .map_err(RefreshError::Submit)?;
                }
                return Err(gone);
            }
            Err(error) => return Err(error),
        };
        let mut refresh = GuildRefresh::new(metadata.into(), channels, threads, current_member);
        if let Some(version) = base_version {
            refresh = refresh.with_base_version(version);
        }
        if let Some(state) = voice_state {
            refresh = refresh.with_current_voice_state(state);
        }
        cache
            .submit(CacheCommand::Refresh(Box::new(refresh)))
            .map_err(RefreshError::Submit)
    }

    /// The bot's own voice state in `guild`: `Some(None)` when it is in no
    /// voice channel there, `None` when the request failed (the cache's
    /// copy is kept then).
    ///
    /// # Errors
    ///
    /// [`RefreshError::Gone`] if Discord says the bot is no longer in the
    /// guild.
    async fn own_voice_state(
        http: &Http,
        guild: GuildId,
    ) -> Result<Option<Option<rda_model::voice::VoiceState>>, RefreshError> {
        use rda_http::error::codes::UNKNOWN_VOICE_STATE;
        match http.api().get_self_voice_state(guild).await {
            Ok(state) => Ok(Some(Some(state))),
            Err(error) if error.code() == Some(UNKNOWN_VOICE_STATE) => Ok(Some(None)),
            Err(error) if is_not_a_member(&error, false) => Err(RefreshError::Gone(error)),
            Err(error) => {
                tracing::debug!(
                    guild = guild.get(),
                    %error,
                    "fetching the bot's own voice state failed; the cache keeps its copy"
                );
                Ok(None)
            }
        }
    }

    /// Whether `error` says the bot is no longer in the guild.
    ///
    /// `Unknown Guild` from any of the guild's endpoints means Discord does
    /// not know the guild for the bot. `Missing Access` is ambiguous in
    /// general (the bot may lack a permission, such as viewing a channel),
    /// but `GET /guilds/{id}` needs no permission beyond being a member, so
    /// on that request alone it means the bot is not in the guild. On the
    /// other requests it is an ordinary failure: the guild stays.
    fn is_not_a_member(error: &HttpError, guild_request: bool) -> bool {
        use rda_http::error::codes::{MISSING_ACCESS, UNKNOWN_GUILD};
        match (error.status(), error.code()) {
            (Some(404), Some(UNKNOWN_GUILD)) => true,
            (Some(403), Some(MISSING_ACCESS)) => guild_request,
            _ => false,
        }
    }
}
