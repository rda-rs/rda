//! Permission preflight: checking against the cache, before a request,
//! whether Discord would refuse it for lack of permissions.
//!
//! It is on by default for a client with a cache; turn it off with
//! [`ClientBuilder::without_preflight`](crate::client::ClientBuilder::without_preflight).
//! The mutating helpers of [`ext`](crate::ext) (sending, deleting,
//! pinning, reacting, ...) then check first when called through a handler
//! context:
//!
//! - **Denied**: nothing is sent; the helper fails with
//!   [`ErrorKind::MissingPermissions`](crate::error::ErrorKind::MissingPermissions),
//!   a [user error](crate::Error::is_user) whose message names what is
//!   missing, for example `Pin Messages missing in <#123>` or `Ban Members
//!   missing; target member's highest role 'Mod' is above the bot's
//!   highest role 'Bot'`.
//! - **Unknown** (the cache lacks the data, the channel is obfuscated):
//!   the request is sent, and Discord decides.
//! - **Allowed**: the request is sent.
//!
//! A preflight **never grants permission**: it only avoids requests that
//! are certain to fail, which also keeps the bot away from Discord's limit
//! on invalid requests. Never use it to decide what a *user* may do.
//!
//! [`Preflighter`] is the entry point for code of your own (and for
//! helpers that take a target member); [`enforce`] turns its answer into a
//! helper's result. The rules themselves are in
//! [`rda_model::permissions::preflight`].
//!
//! # Examples
//!
//! ```
//! use rda::helpers::preflight::{Preflighter, enforce};
//! use rda::model::id::{GuildId, UserId};
//! use rda::model::permissions::preflight::{MemberAction, Target};
//!
//! /// Fails unless banning `user` may work.
//! fn check_ban(preflighter: &Preflighter, guild: GuildId, user: UserId) -> rda::Result {
//!     enforce(preflighter.member(guild, Target::Unknown(user), MemberAction::Ban))?;
//!     // ... send the ban request ...
//!     Ok(())
//! }
//! ```

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rda_base::time::Clock;
use rda_cache::Cache;
use rda_model::id::{ChannelId, GuildId, RoleId};
use rda_model::permissions::Preflight;
use rda_model::permissions::preflight::{
    ChannelAction, GuildAction, MemberAction, RoleAction, Target,
};

use crate::error::{Error, Result};

/// Runs permission preflight checks against a cache, at the time a clock
/// tells. Cheap to clone.
///
/// The client makes one unless [preflight is off](crate::client::ClientBuilder::without_preflight)
/// and hands it out through the handler contexts
/// ([`AsHttp::preflighter`](crate::ext::AsHttp::preflighter)). Make your
/// own with [`new`](Self::new) to check from elsewhere.
#[derive(Clone)]
pub struct Preflighter {
    cache: Arc<Cache>,
    clock: Arc<dyn Clock>,
    /// Whether the cache hears of every change to a member. Shared with the
    /// clones, since the client knows its intents only at the end of the
    /// build.
    member_updates: Arc<AtomicBool>,
}

impl fmt::Debug for Preflighter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Preflighter").finish_non_exhaustive()
    }
}

impl Preflighter {
    /// Checks against `cache`, with the current time from `clock` (which
    /// decides whether the bot's own timeout is over).
    pub fn new(cache: Arc<Cache>, clock: Arc<dyn Clock>) -> Self {
        Self {
            cache,
            clock,
            member_updates: Arc::default(),
        }
    }

    /// Says whether the cache hears of every change to a member, which is so
    /// when it gets the events of a connection with the privileged
    /// `GUILD_MEMBERS` intent. The client sets it by itself; a new
    /// `Preflighter` assumes it does not.
    ///
    /// Only then do helpers that send a member's whole role list, such as
    /// [`add_roles`](crate::ext::GuildIdExt::add_roles), make it from the
    /// cached roles; a list that is old would give back a role a moderator
    /// has taken away.
    ///
    /// It applies to the clones too.
    #[must_use]
    pub fn member_updates(self, received: bool) -> Self {
        self.set_member_updates(received);
        self
    }

    pub(crate) fn set_member_updates(&self, received: bool) {
        self.member_updates.store(received, Ordering::Relaxed);
    }

    /// Whether the cached members are kept current; see
    /// [`member_updates`](Self::member_updates).
    #[cfg_attr(not(feature = "framework"), allow(dead_code))]
    pub(crate) fn has_member_updates(&self) -> bool {
        self.member_updates.load(Ordering::Relaxed)
    }

    /// The cache the checks read.
    pub fn cache(&self) -> &Arc<Cache> {
        &self.cache
    }

    /// Whether the bot may do `action` in channel or thread `channel`. The
    /// guild is found from the cached channel; a channel the cache does
    /// not have is `Unknown`.
    pub fn channel(&self, channel: ChannelId, action: ChannelAction) -> Preflight {
        self.cache
            .preflight_channel(None, channel, action, self.clock.wall())
    }

    /// Like [`channel`](Self::channel), for a channel known to be in
    /// `guild` (no lookup of the guild).
    pub fn guild_channel(
        &self,
        guild: GuildId,
        channel: ChannelId,
        action: ChannelAction,
    ) -> Preflight {
        self.cache
            .preflight_channel(Some(guild), channel, action, self.clock.wall())
    }

    /// Whether the bot may do the guild-wide `action` in `guild`; for
    /// example a bulk ban needs
    /// `GuildAction::Require(Permissions::BAN_MEMBERS | Permissions::MANAGE_GUILD)`.
    pub fn guild(&self, guild: GuildId, action: GuildAction) -> Preflight {
        self.cache.preflight_guild(guild, action, self.clock.wall())
    }

    /// Whether the bot may do `action` (kick, ban, timeout, nickname) to
    /// `target` in `guild`, role hierarchy included.
    ///
    /// The cache keeps only the bot's own membership by default, so a
    /// [`Target::Unknown`] user usually gives `Unknown` for the hierarchy
    /// (a missing permission is still reported). Pass a
    /// [`Target::Member`] from data you have, such as an interaction's
    /// resolved member, for a full check.
    pub fn member(&self, guild: GuildId, target: Target<'_>, action: MemberAction) -> Preflight {
        self.cache
            .preflight_member(guild, target, action, self.clock.wall())
    }

    /// Whether the bot may do `action` (assign, remove, edit, delete) with
    /// role `role` of `guild`.
    pub fn role(&self, guild: GuildId, role: RoleId, action: RoleAction) -> Preflight {
        self.cache
            .preflight_role(guild, role, action, self.clock.wall())
    }
}

/// Turns a preflight answer into a helper's result: `Ok` for
/// [`Allowed`](Preflight::Allowed) and [`Unknown`](Preflight::Unknown)
/// (the request should be sent; an unknown answer is logged at DEBUG with
/// its reason and hint), the
/// [`MissingPermissions`](crate::error::ErrorKind::MissingPermissions)
/// user error for [`Denied`](Preflight::Denied).
///
/// # Errors
///
/// [`Error::missing_permissions`] with the denial's message when the
/// answer is `Denied`.
pub fn enforce(answer: Preflight) -> Result {
    match answer {
        Preflight::Denied(denial) => {
            tracing::debug!(%denial, "preflight: not sending a request that would be refused");
            Err(Error::missing_permissions(&denial))
        }
        Preflight::Unknown(reason) => {
            match reason.likely_missing() {
                Some(likely) => tracing::debug!(
                    %reason,
                    likely_missing = ?likely,
                    "preflight: permissions unknown, sending anyway"
                ),
                None => tracing::debug!(%reason, "preflight: permissions unknown, sending anyway"),
            }
            Ok(())
        }
        _ => Ok(()),
    }
}
