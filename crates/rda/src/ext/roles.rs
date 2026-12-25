//! Role builders from [`GuildIdExt`](super::GuildIdExt): creating,
//! editing and deleting a guild's roles.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{CreateRoleRequest, RoleColors, UpdateRoleRequestPartial};
use rda_http::client::Http;
use rda_model::color::Color;
use rda_model::guild::GuildRole;
use rda_model::id::{GuildId, RoleId};
use rda_model::limits;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::RoleAction;

use super::Gate;
use super::image::{NO_LIMIT, data_uri};
use crate::error::{Error, Result};

// discord: discord-api-spec openapi.json, `CreateRoleRequest` and
// `UpdateRoleRequestPartial`: `name` is 1 to 100 characters.
const NAME_MAX: usize = limits::ROLE_NAME;

/// Fails with a user error for a role name that is empty or longer than
/// 100 characters.
fn check_name(name: &str) -> Result {
    if name.is_empty() || name.chars().count() > NAME_MAX {
        return Err(Error::user(
            "A role name has 1 to 100 characters; choose another one.",
        ));
    }
    Ok(())
}

/// The colors of a role with one color: the others are cleared, or an edit
/// of a gradient role would keep them.
fn solid(color: Color) -> RoleColors {
    RoleColors::new()
        .primary_color(color.into())
        .clear_secondary_color()
        .clear_tertiary_color()
}

/// The settings shared by [`CreateRole`] and [`EditRole`].
#[derive(Clone, Debug, Default)]
struct Settings {
    permissions: Option<Permissions>,
    colors: Option<RoleColors>,
    icon: Option<Vec<u8>>,
    hoist: Option<bool>,
    mentionable: Option<bool>,
    unicode_emoji: Option<String>,
}

/// A new role, from
/// [`GuildIdExt::create_role`](super::GuildIdExt::create_role); await it
/// for the role. Discord puts a new role at the bottom, just above
/// `@everyone`; move it with
/// [`GuildIdExt::set_role_position`](super::GuildIdExt::set_role_position).
#[must_use = "no role is created until it is awaited"]
pub struct CreateRole {
    http: Http,
    gate: Gate,
    guild: GuildId,
    name: String,
    settings: Settings,
    reason: Option<String>,
}

impl CreateRole {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, name: String) -> Self {
        Self {
            http,
            gate,
            guild,
            name,
            settings: Settings::default(),
            reason: None,
        }
    }

    /// The role's permissions. Without it the role gets the permissions of
    /// `@everyone`. The bot can only grant permissions it has itself.
    pub fn permissions(mut self, permissions: Permissions) -> Self {
        self.settings.permissions = Some(permissions);
        self
    }

    /// The role's color, shown on its members' names. Without it the role
    /// has no color.
    pub fn color(mut self, color: impl Into<Color>) -> Self {
        self.settings.colors = Some(RoleColors::new().primary_color(color.into().into()));
        self
    }

    /// Colors the role's names with a gradient from `from` to `to`. Needs
    /// the guild's `ENHANCED_ROLE_COLORS` feature. Replaces an earlier
    /// [`color`](Self::color).
    // discord: developers/topics/permissions.mdx, "Role Colors Object".
    pub fn gradient(mut self, from: impl Into<Color>, to: impl Into<Color>) -> Self {
        self.settings.colors = Some(
            RoleColors::new()
                .primary_color(from.into().into())
                .secondary_color(to.into().into())
                .clear_tertiary_color(),
        );
        self
    }

    /// Gives the role's names Discord's holographic style, whose three
    /// colors are fixed. Needs the guild's `ENHANCED_ROLE_COLORS` feature.
    /// Replaces an earlier [`color`](Self::color).
    // discord: same section: these are the only values taken together with
    // a `tertiary_color`.
    pub fn holographic(mut self) -> Self {
        self.settings.colors = Some(
            RoleColors::new()
                .primary_color(11_127_295)
                .secondary_color(16_759_788)
                .tertiary_color(16_761_760),
        );
        self
    }

    /// An image shown next to the role's members: a PNG, JPEG or WebP
    /// file. Needs the guild's `ROLE_ICONS` feature (boost level
    /// 2). A role shows an icon or a
    /// [standard emoji](Self::unicode_emoji), not both.
    pub fn icon(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.settings.icon = Some(image.into());
        self
    }

    /// Whether the role's members are listed apart in the member list.
    pub fn hoist(mut self, hoist: bool) -> Self {
        self.settings.hoist = Some(hoist);
        self
    }

    /// Whether everyone can mention the role.
    pub fn mentionable(mut self, mentionable: bool) -> Self {
        self.settings.mentionable = Some(mentionable);
        self
    }

    /// A standard emoji (such as `"⭐"`) shown next to the role's members.
    /// Needs the guild's `ROLE_ICONS` feature (boost level 2).
    pub fn unicode_emoji(mut self, emoji: impl Into<String>) -> Self {
        self.settings.unicode_emoji = Some(emoji.into());
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for CreateRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateRole")
            .field("guild", &self.guild)
            .field("name", &self.name)
            .field("settings", &self.settings)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateRole {
    type Output = Result<GuildRole>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Creates the role.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name that is empty or
    /// longer than 100 characters; a `MissingPermissions` user error when
    /// the preflight knows the bot lacks Manage Roles or one of the
    /// [permissions](CreateRole::permissions) the role would grant;
    /// otherwise when Discord rejects it, for example at the guild's role
    /// limit or for an emoji without the `ROLE_ICONS` feature.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            check_name(&self.name)?;
            let Settings {
                permissions,
                colors,
                icon,
                hoist,
                mentionable,
                unicode_emoji,
            } = self.settings;
            // discord: developers/resources/guild.mdx, "Create Guild Role"
            // (MANAGE_ROLES); developers/topics/permissions.mdx,
            // "Permission Hierarchy" (only permissions the bot has).
            let granted = permissions.unwrap_or_else(Permissions::empty);
            self.gate
                .guild(self.guild, Permissions::MANAGE_ROLES | granted)?;
            let mut body = CreateRoleRequest::new().name(self.name);
            if let Some(permissions) = permissions {
                body = body.permissions(permissions);
            }
            if let Some(colors) = colors {
                body = body.colors(colors);
            }
            if let Some(icon) = icon {
                body = body.icon(data_uri(&icon, NO_LIMIT, "role icon")?);
            }
            if let Some(hoist) = hoist {
                body = body.hoist(hoist);
            }
            if let Some(mentionable) = mentionable {
                body = body.mentionable(mentionable);
            }
            if let Some(emoji) = unicode_emoji {
                body = body.unicode_emoji(emoji);
            }
            let mut request = self.http.api().create_guild_role(self.guild, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A change to a role, from
/// [`GuildIdExt::edit_role`](super::GuildIdExt::edit_role); await it for
/// the role as it is afterwards. Only what is set changes.
#[must_use = "nothing changes until it is awaited"]
pub struct EditRole {
    http: Http,
    gate: Gate,
    guild: GuildId,
    role: RoleId,
    name: Option<String>,
    settings: Settings,
    clear_unicode_emoji: bool,
    clear_icon: bool,
    reason: Option<String>,
}

impl EditRole {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, role: RoleId) -> Self {
        Self {
            http,
            gate,
            guild,
            role,
            name: None,
            settings: Settings::default(),
            clear_unicode_emoji: false,
            clear_icon: false,
            reason: None,
        }
    }

    /// Renames the role (1 to 100 characters).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Replaces the role's permissions. The bot can only grant permissions
    /// it has itself.
    pub fn permissions(mut self, permissions: Permissions) -> Self {
        self.settings.permissions = Some(permissions);
        self
    }

    /// The role's color; [`Color::BLACK`] (0) removes it.
    pub fn color(mut self, color: impl Into<Color>) -> Self {
        self.settings.colors = Some(solid(color.into()));
        self
    }

    /// Colors the role's names with a gradient from `from` to `to`. Needs
    /// the guild's `ENHANCED_ROLE_COLORS` feature. Replaces an earlier
    /// [`color`](Self::color).
    // discord: developers/topics/permissions.mdx, "Role Colors Object".
    pub fn gradient(mut self, from: impl Into<Color>, to: impl Into<Color>) -> Self {
        self.settings.colors = Some(
            RoleColors::new()
                .primary_color(from.into().into())
                .secondary_color(to.into().into())
                .clear_tertiary_color(),
        );
        self
    }

    /// Gives the role's names Discord's holographic style, whose three
    /// colors are fixed. Needs the guild's `ENHANCED_ROLE_COLORS` feature.
    /// Replaces an earlier [`color`](Self::color).
    // discord: same section: these are the only values taken together with
    // a `tertiary_color`.
    pub fn holographic(mut self) -> Self {
        self.settings.colors = Some(
            RoleColors::new()
                .primary_color(11_127_295)
                .secondary_color(16_759_788)
                .tertiary_color(16_761_760),
        );
        self
    }

    /// An image shown next to the role's members: a PNG, JPEG or WebP
    /// file. Needs the guild's `ROLE_ICONS` feature (boost level
    /// 2). A role shows an icon or a
    /// [standard emoji](Self::unicode_emoji), not both.
    pub fn icon(mut self, image: impl Into<Vec<u8>>) -> Self {
        self.settings.icon = Some(image.into());
        self.clear_icon = false;
        self
    }

    /// Removes the role's icon image. Overrides an earlier
    /// [`icon`](Self::icon).
    pub fn clear_icon(mut self) -> Self {
        self.settings.icon = None;
        self.clear_icon = true;
        self
    }

    /// Whether the role's members are listed apart in the member list.
    pub fn hoist(mut self, hoist: bool) -> Self {
        self.settings.hoist = Some(hoist);
        self
    }

    /// Whether everyone can mention the role.
    pub fn mentionable(mut self, mentionable: bool) -> Self {
        self.settings.mentionable = Some(mentionable);
        self
    }

    /// A standard emoji (such as `"⭐"`) shown next to the role's members.
    /// Needs the guild's `ROLE_ICONS` feature. Overrides an earlier
    /// [`clear_unicode_emoji`](Self::clear_unicode_emoji).
    pub fn unicode_emoji(mut self, emoji: impl Into<String>) -> Self {
        self.settings.unicode_emoji = Some(emoji.into());
        self.clear_unicode_emoji = false;
        self
    }

    /// Removes the role's standard emoji. Overrides an earlier
    /// [`unicode_emoji`](Self::unicode_emoji).
    // discord: developers/resources/guild.mdx, "Modify Guild Role": all
    // parameters are nullable.
    pub fn clear_unicode_emoji(mut self) -> Self {
        self.settings.unicode_emoji = None;
        self.clear_unicode_emoji = true;
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditRole")
            .field("guild", &self.guild)
            .field("role", &self.role)
            .field("name", &self.name)
            .field("settings", &self.settings)
            .field("clear_unicode_emoji", &self.clear_unicode_emoji)
            .field("clear_icon", &self.clear_icon)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditRole {
    type Output = Result<GuildRole>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name that is empty or
    /// longer than 100 characters; a `MissingPermissions` user error when
    /// the preflight knows the bot lacks Manage Roles, ranks at or below
    /// the role, or lacks one of the [permissions](EditRole::permissions)
    /// it would grant; otherwise when Discord rejects it.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = UpdateRoleRequestPartial::new();
            if let Some(name) = self.name {
                check_name(&name)?;
                body = body.name(name);
            }
            let Settings {
                permissions,
                colors,
                icon,
                hoist,
                mentionable,
                unicode_emoji,
            } = self.settings;
            // discord: developers/resources/guild.mdx, "Modify Guild Role"
            // (MANAGE_ROLES); developers/topics/permissions.mdx,
            // "Permission Hierarchy" (roles below the bot's highest role,
            // only permissions the bot has).
            self.gate.role(self.guild, self.role, RoleAction::Edit)?;
            if let Some(permissions) = permissions {
                self.gate.guild(self.guild, permissions)?;
                body = body.permissions(permissions);
            }
            if let Some(colors) = colors {
                body = body.colors(colors);
            }
            if let Some(icon) = icon {
                body = body.icon(data_uri(&icon, NO_LIMIT, "role icon")?);
            }
            if let Some(hoist) = hoist {
                body = body.hoist(hoist);
            }
            if let Some(mentionable) = mentionable {
                body = body.mentionable(mentionable);
            }
            if let Some(emoji) = unicode_emoji {
                body = body.unicode_emoji(emoji);
            }
            if self.clear_icon {
                body = body.clear_icon();
            }
            if self.clear_unicode_emoji {
                body = body.clear_unicode_emoji();
            }
            let mut request = self
                .http
                .api()
                .update_guild_role(self.guild, self.role, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A role deletion, from
/// [`GuildIdExt::delete_role`](super::GuildIdExt::delete_role); await it
/// to delete.
#[must_use = "nothing is deleted until it is awaited"]
pub struct DeleteRole {
    http: Http,
    gate: Gate,
    guild: GuildId,
    role: RoleId,
    reason: Option<String>,
}

impl DeleteRole {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, role: RoleId) -> Self {
        Self {
            http,
            gate,
            guild,
            role,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for DeleteRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteRole")
            .field("guild", &self.guild)
            .field("role", &self.role)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for DeleteRole {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Deletes the role.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for the `@everyone` role; a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Roles or ranks at or below the role; otherwise when
    /// Discord rejects it, for example for a role managed by an
    /// integration.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.role == self.guild.everyone_role() {
                return Err(Error::user("The @everyone role cannot be deleted."));
            }
            // discord: developers/resources/guild.mdx, "Delete Guild Role"
            // (MANAGE_ROLES, X-Audit-Log-Reason).
            self.gate.role(self.guild, self.role, RoleAction::Delete)?;
            let mut request = self.http.api().delete_guild_role(self.guild, self.role);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            request.await?;
            Ok(())
        })
    }
}
