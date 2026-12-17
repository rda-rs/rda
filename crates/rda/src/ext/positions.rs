//! Moving roles and channels from [`GuildIdExt::set_role_position`] and
//! [`ChannelIdExt::set_position`]: read the current order, plan the
//! smallest bulk update with [`helpers::positions`] and send it.
//!
//! [`GuildIdExt::set_role_position`]: super::GuildIdExt::set_role_position
//! [`ChannelIdExt::set_position`]: super::ChannelIdExt::set_position
//! [`helpers::positions`]: crate::helpers::positions

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::client::Http;
use rda_http::positions::{ChannelPosition, RolePosition};
use rda_model::channel::Channel;
use rda_model::id::marker::{ChannelMarker, RoleMarker};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::permissions::Permissions;

use super::Gate;
use crate::error::{Error, Result};
use crate::helpers::positions::{
    ChannelSlot, Placement, PositionError, RoleCeiling, plan_channel_move, plan_role_move,
};

/// A planning failure as an RDA error: a hierarchy refusal is a user
/// error (it explains what to change in the guild); the others are
/// mistakes in the call.
fn position_error(error: PositionError) -> Error {
    match error {
        PositionError::NotBelowBotRole { .. } => {
            Error::user(format!("Cannot move the role: {error}."))
        }
        other => Error::internal(format!("cannot plan the move: {other}")),
    }
}

/// The guild's roles and the bot's place among them, read at once.
#[derive(Clone, Debug)]
struct RoleSnapshot {
    roles: Vec<(RoleId, i64)>,
    /// The bot's roles, or `None` when the bot owns the guild.
    bot_roles: Option<Vec<RoleId>>,
}

/// A role move from [`GuildIdExt::set_role_position`]; await it to send.
///
/// Await it for the entries that were sent (empty when the role already
/// was in place and nothing was sent).
///
/// [`GuildIdExt::set_role_position`]: super::GuildIdExt::set_role_position
#[must_use = "nothing moves until it is awaited"]
pub struct SetRolePosition {
    http: Http,
    gate: Gate,
    guild: GuildId,
    role: RoleId,
    placement: Placement<RoleMarker>,
    reason: Option<String>,
    snapshot: Option<RoleSnapshot>,
}

impl SetRolePosition {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        guild: GuildId,
        role: RoleId,
        placement: Placement<RoleMarker>,
    ) -> Self {
        Self {
            http,
            gate,
            guild,
            role,
            placement,
            reason: None,
            snapshot: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// Reads the roles, the owner and the bot's roles from `cache` now,
    /// instead of fetching them over REST when awaited. When the cache
    /// does not have the guild's structure (neither
    /// [`Ready`](rda_cache::GuildCacheState::Ready) nor
    /// [`Partial`](rda_cache::GuildCacheState::Partial)) or lacks the
    /// bot's member, they are fetched over REST as without this call.
    #[cfg(feature = "cache")]
    pub fn cached(mut self, cache: &rda_cache::Cache) -> Self {
        self.snapshot = cached_roles(cache, self.guild);
        self
    }
}

#[cfg(feature = "cache")]
fn cached_roles(cache: &rda_cache::Cache, guild: GuildId) -> Option<RoleSnapshot> {
    let cached = cache.guild(guild)?;
    if !cached.state().has_structure() {
        return None;
    }
    let structure = cached.structure();
    let bot = cache.current_member(guild)?;
    let roles = structure
        .roles()
        .map(|role| (role.id, role.position))
        .collect();
    let owner = structure.owner_id() == Some(bot.user_id);
    Some(RoleSnapshot {
        roles,
        bot_roles: (!owner).then(|| bot.roles.to_vec()),
    })
}

async fn fetched_roles(http: &Http, guild: GuildId) -> Result<RoleSnapshot> {
    let data = http.api().get_guild(guild).await?;
    let bot: UserId = http.api().get_my_user().await?.id;
    let roles = data
        .roles
        .iter()
        .map(|role| (role.id, role.position))
        .collect();
    let bot_roles = if data.owner_id == bot {
        None
    } else {
        Some(http.api().get_guild_member(guild, bot).await?.roles)
    };
    Ok(RoleSnapshot { roles, bot_roles })
}

impl fmt::Debug for SetRolePosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetRolePosition")
            .field("guild", &self.guild)
            .field("role", &self.role)
            .field("placement", &self.placement)
            .field("reason", &self.reason)
            .field("cached", &self.snapshot.is_some())
            .finish_non_exhaustive()
    }
}

impl IntoFuture for SetRolePosition {
    type Output = Result<Vec<RolePosition>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Reads the order (unless [`cached`]), plans the move
    /// and sends it as one bulk update.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Roles; a user error when a role whose position would
    /// change is not below the bot's highest role (nothing is sent); an
    /// internal error when the role or the role of the placement is not in
    /// the guild, or the placement is `@everyone` or out of range;
    /// otherwise when a request fails.
    ///
    #[cfg_attr(feature = "cache", doc = "[`cached`]: Self::cached")]
    #[cfg_attr(not(feature = "cache"), doc = "[`cached`]: crate#feature-flags")]
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.gate.guild(self.guild, Permissions::MANAGE_ROLES)?;
            let snapshot = match self.snapshot {
                Some(snapshot) => snapshot,
                None => fetched_roles(&self.http, self.guild).await?,
            };
            let ceiling = match &snapshot.bot_roles {
                Some(roles) => RoleCeiling::HighestOf(roles),
                None => RoleCeiling::Unlimited,
            };
            let plan = plan_role_move(
                self.guild,
                snapshot.roles.iter().copied(),
                self.role,
                self.placement,
                ceiling,
            )
            .map_err(position_error)?;
            if plan.is_empty() {
                return Ok(plan);
            }
            let mut request = self
                .http
                .api()
                .bulk_update_guild_roles(self.guild, plan.clone());
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            request.await?;
            Ok(plan)
        })
    }
}

/// A channel move from [`ChannelIdExt::set_position`]; await it to send.
///
/// Await it for the entries that were sent (empty when the channel
/// already was in place and nothing was sent).
///
/// [`ChannelIdExt::set_position`]: super::ChannelIdExt::set_position
#[must_use = "nothing moves until it is awaited"]
pub struct SetChannelPosition {
    http: Http,
    channel: ChannelId,
    placement: Placement<ChannelMarker>,
    reason: Option<String>,
    snapshot: Option<(GuildId, Vec<ChannelSlot>)>,
}

impl SetChannelPosition {
    pub(super) fn new(http: Http, channel: ChannelId, placement: Placement<ChannelMarker>) -> Self {
        Self {
            http,
            channel,
            placement,
            reason: None,
            snapshot: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// Reads the guild's channels from `cache` now, instead of fetching
    /// them over REST when awaited. The cache also has the channels the
    /// bot cannot view (obfuscated), which REST leaves out, so the
    /// neighbours are always right; prefer it when the guild is cached.
    /// When the cache does not know the channel or does not have its
    /// guild's structure (neither `Ready` nor `Partial`), the channels are
    /// fetched over REST.
    #[cfg(feature = "cache")]
    pub fn cached(mut self, cache: &rda_cache::Cache) -> Self {
        self.snapshot = cache.guild_of_channel(self.channel).and_then(|guild| {
            let cached = cache.guild(guild)?;
            cached.state().has_structure().then(|| {
                let structure = cached.structure();
                (guild, structure.channels().map(ChannelSlot::from).collect())
            })
        });
        self
    }
}

async fn fetched_channels(http: &Http, channel: ChannelId) -> Result<(GuildId, Vec<ChannelSlot>)> {
    let Channel::Guild(data) = http.api().get_channel(channel).await? else {
        return Err(Error::internal(format!(
            "channel {channel} is not a guild channel, so it has no position to set"
        )));
    };
    let guild = data.guild_id;
    let slots = http
        .api()
        .list_guild_channels(guild)
        .await?
        .iter()
        .filter_map(|channel| match channel {
            Channel::Guild(channel) => Some(ChannelSlot::from(channel)),
            _ => None,
        })
        .collect();
    Ok((guild, slots))
}

impl fmt::Debug for SetChannelPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SetChannelPosition")
            .field("channel", &self.channel)
            .field("placement", &self.placement)
            .field("reason", &self.reason)
            .field("cached", &self.snapshot.is_some())
            .finish_non_exhaustive()
    }
}

impl IntoFuture for SetChannelPosition {
    type Output = Result<Vec<ChannelPosition>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Reads the order (unless [`cached`]), plans the move
    /// and sends it as one bulk update.
    ///
    /// # Errors
    ///
    /// An internal error when the channel is not a guild channel, when it
    /// or the channel of the placement is not in the guild, when the
    /// channel of the placement is in another category or group, or when
    /// the index is out of range; otherwise when a request fails.
    ///
    #[cfg_attr(feature = "cache", doc = "[`cached`]: Self::cached")]
    #[cfg_attr(not(feature = "cache"), doc = "[`cached`]: crate#feature-flags")]
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let (guild, slots) = match self.snapshot {
                Some(snapshot) => snapshot,
                None => fetched_channels(&self.http, self.channel).await?,
            };
            let plan =
                plan_channel_move(slots, self.channel, self.placement).map_err(position_error)?;
            if plan.is_empty() {
                return Ok(plan);
            }
            let mut request = self
                .http
                .api()
                .bulk_update_guild_channels(guild, plan.clone());
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            request.await?;
            Ok(plan)
        })
    }
}
