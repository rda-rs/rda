//! Reordering a guild's roles and channels in bulk.
//!
//! Discord moves roles and channels with one `PATCH` that takes a JSON
//! array of `{id, position}` entries. The array body is outside what the
//! endpoint generator emits, so the two endpoints are written here:
//! [`Api::bulk_update_guild_roles`](crate::client::Api::bulk_update_guild_roles) and
//! [`Api::bulk_update_guild_channels`](crate::client::Api::bulk_update_guild_channels), with their entry types
//! [`RolePosition`] and [`ChannelPosition`].
//!
//! These are the raw endpoints: they send exactly the entries given. To
//! move one role or channel above or below another and let RDA work out
//! the smallest set of entries (with the bot's role hierarchy checked),
//! use the position helpers of the `rda` crate.

use std::fmt;

use rda_model::guild::GuildRole;
use rda_model::id::{ChannelId, GuildId, RoleId};

use crate::client::Api;
use crate::request::{Request, join};
use crate::route::{Major, Method, Route, RouteKind};

/// One entry of [`Api::bulk_update_guild_roles`]: a role and the
/// position it should get.
///
/// Positions count up from the bottom: `@everyone` is at 0 and the role
/// with the greatest position is the highest. Roles with the same position
/// are ordered by ID, the lower ID ranking higher.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[must_use]
pub struct RolePosition {
    id: RoleId,
    position: Option<i64>,
}

impl RolePosition {
    /// An entry that moves role `id` to `position` (0 or more).
    pub const fn new(id: RoleId, position: i64) -> Self {
        Self {
            id,
            position: Some(position),
        }
    }

    /// The role this entry moves.
    pub const fn id(&self) -> RoleId {
        self.id
    }

    /// The position the role gets, if the entry sets one.
    pub const fn position(&self) -> Option<i64> {
        self.position
    }
}

impl fmt::Debug for RolePosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RolePosition")
            .field("id", &self.id)
            .field("position", &self.position)
            .finish()
    }
}

// discord: developers/resources/guild.mdx, "Modify Guild Role Positions"
// (JSON params: id, position?)
impl serde_core::Serialize for RolePosition {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde_core::ser::SerializeMap as _;
        let mut state = serializer.serialize_map(None)?;
        state.serialize_entry("id", &self.id)?;
        if let Some(position) = self.position {
            state.serialize_entry("position", &position)?;
        }
        state.end()
    }
}

/// One entry of [`Api::bulk_update_guild_channels`]: a channel, the
/// position it should get and, optionally, a new parent category.
///
/// Positions count down from the top of the channel list: a lower position
/// is shown higher. Channels with the same position are ordered by ID, the
/// lower ID first. Positions only order channels of the same kind of group
/// within the same parent (categories among categories; text-like and
/// voice-like channels within a category).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[must_use]
pub struct ChannelPosition {
    id: ChannelId,
    position: Option<i64>,
    parent_id: Option<Option<ChannelId>>,
    lock_permissions: Option<bool>,
}

impl ChannelPosition {
    /// An entry for channel `id` that changes nothing yet; set the
    /// position and parent with the setters.
    pub const fn new(id: ChannelId) -> Self {
        Self {
            id,
            position: None,
            parent_id: None,
            lock_permissions: None,
        }
    }

    /// Moves the channel to `position` (0 or more).
    pub const fn position(mut self, position: i64) -> Self {
        self.position = Some(position);
        self
    }

    /// Moves the channel into category `parent`, or out of any category
    /// with `None`.
    ///
    /// Discord accepts at most one entry per request that changes the
    /// parent; a second one fails the whole request with error 40009.
    /// Moving a channel to another parent needs Manage Channels on the
    /// channel and on the destination, and the bot must be able to view the
    /// channel.
    pub const fn parent(mut self, parent: Option<ChannelId>) -> Self {
        self.parent_id = Some(parent);
        self
    }

    /// When the entry moves the channel to a new parent, also copies the
    /// parent's permission overwrites to the channel (needs Manage Roles).
    pub const fn lock_permissions(self) -> Self {
        self.lock_permissions_if(true)
    }

    /// Copies the parent's overwrites, as
    /// [`lock_permissions`](Self::lock_permissions), if `condition` is true;
    /// leaves the channel its own (the default) if it is false.
    pub const fn lock_permissions_if(mut self, condition: bool) -> Self {
        self.lock_permissions = Some(condition);
        self
    }

    /// The channel this entry moves.
    pub const fn id(&self) -> ChannelId {
        self.id
    }

    /// The position the channel gets, if the entry sets one.
    pub const fn new_position(&self) -> Option<i64> {
        self.position
    }

    /// The parent the channel moves to, if the entry sets one (`Some(None)`
    /// moves it out of its category).
    pub const fn new_parent(&self) -> Option<Option<ChannelId>> {
        self.parent_id
    }
}

impl fmt::Debug for ChannelPosition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelPosition")
            .field("id", &self.id)
            .field("position", &self.position)
            .field("parent_id", &self.parent_id)
            .field("lock_permissions", &self.lock_permissions)
            .finish()
    }
}

// discord: developers/resources/guild.mdx, "Modify Guild Channel Positions"
// (JSON params: id, position?, lock_permissions?, parent_id?)
impl serde_core::Serialize for ChannelPosition {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde_core::ser::SerializeMap as _;
        let mut state = serializer.serialize_map(None)?;
        state.serialize_entry("id", &self.id)?;
        if let Some(position) = self.position {
            state.serialize_entry("position", &position)?;
        }
        if let Some(lock) = self.lock_permissions {
            state.serialize_entry("lock_permissions", &lock)?;
        }
        if let Some(parent) = &self.parent_id {
            state.serialize_entry("parent_id", parent)?;
        }
        state.end()
    }
}

impl<'a> Api<'a> {
    /// `PATCH /guilds/{guild_id}/roles` (`bulk_update_guild_roles`): moves
    /// the guild's roles to the positions in `positions`, in one request,
    /// and returns all of the guild's roles as they are afterwards.
    ///
    /// Needs the Manage Roles permission, and the bot can only move roles
    /// below its own highest role. Discord sends a `GUILD_ROLE_UPDATE` for
    /// each role that moved. Supports an audit log
    /// [`reason`](Request::reason).
    ///
    /// # Errors
    ///
    /// Awaiting the request fails when Discord rejects it, for example with
    /// a 403 when a role is not below the bot's highest role.
    pub fn bulk_update_guild_roles(
        self,
        guild_id: GuildId,
        positions: Vec<RolePosition>,
    ) -> Request<'a, Vec<GuildRole>> {
        // discord: developers/resources/guild.mdx, "Modify Guild Role
        // Positions" (returns the guild's roles)
        Request::new(
            self.http,
            Route::new(
                Method::Patch,
                "/guilds/{guild_id}/roles",
                Major::Guild(guild_id.get()),
                RouteKind::Standard,
                join(&[&"/guilds/", &guild_id.get(), &"/roles"]),
            ),
        )
        .json(&positions)
    }

    /// `PATCH /guilds/{guild_id}/channels` (`bulk_update_guild_channels`):
    /// moves the guild's channels to the positions (and parents) in
    /// `positions`, in one request. Only the channels that change need an
    /// entry.
    ///
    /// Needs the Manage Channels permission; an entry that moves a channel
    /// to another parent has stricter rules (see
    /// [`ChannelPosition::parent`]). Discord sends a `CHANNEL_UPDATE` for
    /// each channel that moved. Supports an audit log
    /// [`reason`](Request::reason).
    ///
    /// # Errors
    ///
    /// Awaiting the request fails when Discord rejects it, for example
    /// with error 40009 when more than one entry changes its parent.
    pub fn bulk_update_guild_channels(
        self,
        guild_id: GuildId,
        positions: Vec<ChannelPosition>,
    ) -> Request<'a, ()> {
        // discord: developers/resources/guild.mdx, "Modify Guild Channel
        // Positions" (204 empty response)
        Request::new(
            self.http,
            Route::new(
                Method::Patch,
                "/guilds/{guild_id}/channels",
                Major::Guild(guild_id.get()),
                RouteKind::Standard,
                join(&[&"/guilds/", &guild_id.get(), &"/channels"]),
            ),
        )
        .json(&positions)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(id: u64) -> RoleId {
        RoleId::new(id).unwrap()
    }

    fn channel(id: u64) -> ChannelId {
        ChannelId::new(id).unwrap()
    }

    #[test]
    fn role_entries_serialize_as_id_and_position() {
        let body = vec![RolePosition::new(role(5), 3)];
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            r#"[{"id":"5","position":3}]"#
        );
    }

    #[test]
    fn channel_entries_send_only_what_they_set() {
        let body = vec![
            ChannelPosition::new(channel(7)).position(2),
            ChannelPosition::new(channel(8))
                .parent(None)
                .lock_permissions(),
            ChannelPosition::new(channel(9)).parent(Some(channel(1))),
        ];
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            concat!(
                r#"[{"id":"7","position":2},"#,
                r#"{"id":"8","lock_permissions":true,"parent_id":null},"#,
                r#"{"id":"9","parent_id":"1"}]"#
            )
        );
    }
}
