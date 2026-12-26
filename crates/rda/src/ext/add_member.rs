//! Adding a user to a guild after a login, from
//! [`GuildIdExt::add_member`](super::GuildIdExt::add_member).

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::BotAddGuildMemberRequest;
use rda_http::client::Http;
use rda_http::oauth::AccessToken;
use rda_model::guild::GuildMember;
use rda_model::id::{GuildId, RoleId, UserId};
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::RoleAction;

use super::{Gate, checked_nickname};
use crate::error::Result;

/// A user to add to a guild, from
/// [`GuildIdExt::add_member`](super::GuildIdExt::add_member); await it for
/// the new member, or `None` when the user was in the guild already.
///
/// Lower-level equivalent: [`Api::add_guild_member`](rda_http::client::Api::add_guild_member).
#[must_use = "nobody is added until it is awaited"]
pub struct AddMember {
    http: Http,
    gate: Gate,
    guild: GuildId,
    user: UserId,
    token: AccessToken,
    nick: Option<String>,
    roles: Vec<RoleId>,
    mute: Option<bool>,
    deaf: Option<bool>,
}

impl AddMember {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        guild: GuildId,
        user: UserId,
        token: AccessToken,
    ) -> Self {
        Self {
            http,
            gate,
            guild,
            user,
            token,
            nick: None,
            roles: Vec::new(),
            mute: None,
            deaf: None,
        }
    }

    /// The nickname the user joins with, up to 32 characters. Needs the
    /// Manage Nicknames permission.
    pub fn nickname(mut self, nickname: impl Into<String>) -> Self {
        self.nick = Some(nickname.into());
        self
    }

    /// The roles the user joins with, instead of adding them afterwards.
    /// Needs the Manage Roles permission, and every role must be below the
    /// bot's highest one. A second call replaces the first list.
    pub fn roles(mut self, roles: impl IntoIterator<Item = RoleId>) -> Self {
        self.roles = roles.into_iter().collect();
        self
    }

    /// Whether the user joins muted in voice channels. Needs the Mute
    /// Members permission.
    pub fn mute(mut self, mute: bool) -> Self {
        self.mute = Some(mute);
        self
    }

    /// Whether the user joins deafened in voice channels. Needs the Deafen
    /// Members permission.
    pub fn deafen(mut self, deaf: bool) -> Self {
        self.deaf = Some(deaf);
        self
    }

    // discord: developers/resources/guild.mdx, "Add Guild Member": the
    // bot's CREATE_INSTANT_INVITE, and a permission for each field.
    async fn send(self) -> Result<Option<GuildMember>> {
        let mut required = Permissions::CREATE_INSTANT_INVITE;
        let mut body = BotAddGuildMemberRequest::new(self.token.expose_secret());
        if let Some(nick) = checked_nickname(self.nick.as_deref())? {
            required |= Permissions::MANAGE_NICKNAMES;
            body = body.nick(nick);
        }
        if let Some(mute) = self.mute {
            required |= Permissions::MUTE_MEMBERS;
            body = body.mute(mute);
        }
        if let Some(deaf) = self.deaf {
            required |= Permissions::DEAFEN_MEMBERS;
            body = body.deaf(deaf);
        }
        self.gate.guild(self.guild, required)?;
        if !self.roles.is_empty() {
            for role in &self.roles {
                self.gate.role(self.guild, *role, RoleAction::Assign)?;
            }
            body = body.roles(self.roles);
        }
        // Discord answers without a body when the user is a member already.
        let api = self.http.api();
        let request = api.add_guild_member(self.guild, self.user, body);
        Ok(request.optional().await?)
    }
}

impl fmt::Debug for AddMember {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AddMember")
            .field("guild", &self.guild)
            .field("user", &self.user)
            .field("token", &self.token)
            .field("nick", &self.nick)
            .field("roles", &self.roles)
            .field("mute", &self.mute)
            .field("deaf", &self.deaf)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for AddMember {
    type Output = Result<Option<GuildMember>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Adds the user. `None` when they are a member already: nothing changes
    /// then, so give the roles with
    /// [`add_roles`](super::GuildIdExt::add_roles) in that case.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a nickname of more than 32
    /// characters; a `MissingPermissions` user error when the preflight knows
    /// what the bot may not do; otherwise when Discord refuses, for example
    /// because the token has expired or lacks the `guilds.join` scope, the
    /// user is banned, or is in as many servers as Discord allows.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}
