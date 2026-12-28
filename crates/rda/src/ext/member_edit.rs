//! The member edit from [`GuildIdExt::edit_member`](super::GuildIdExt::edit_member)
//! and its shortcuts: nickname, roles, voice mute, deafen and channel, and
//! timeout in one request; and adding roles with
//! [`GuildIdExt::add_roles`](super::GuildIdExt::add_roles).

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::api::UpdateGuildMemberRequest;
use rda_http::client::Http;
use rda_model::flags::MemberFlags;
use rda_model::guild::GuildMember;
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::{ChannelAction, MemberAction, RoleAction};
use rda_model::timestamp::Timestamp;

use super::{Gate, TIMEOUT_MAX, checked_nickname};
use crate::error::{Error, Result};

/// When a member's timeout ends: at a point in time, after a duration
/// from when the request is sent, or now (`None` in the builder).
#[derive(Clone, Copy, Debug)]
enum TimeoutEnd {
    At(Timestamp),
    After(Duration),
}

/// A change to a guild member, from
/// [`GuildIdExt::edit_member`](super::GuildIdExt::edit_member) or one of
/// its shortcuts; chain what to change and await it for the updated
/// member. Everything set goes to Discord in one request (Modify Guild
/// Member), so the changes apply together or not at all.
///
/// Each change needs its own permission, which the client's preflight
/// checks before anything is sent:
///
/// | Change | Permission |
/// |---|---|
/// | [`nickname`](Self::nickname), [`clear_nickname`](Self::clear_nickname) | Manage Nicknames, and a highest role above the member's |
/// | [`roles`](Self::roles) | Manage Roles; every role added or removed below the bot's highest role |
/// | [`mute`](Self::mute) | Mute Members |
/// | [`deafen`](Self::deafen) | Deafen Members |
/// | [`move_to`](Self::move_to) | Move Members, and Connect in the new channel |
/// | [`disconnect`](Self::disconnect) | Move Members |
/// | [`timeout`](Self::timeout), [`timeout_until`](Self::timeout_until), [`clear_timeout`](Self::clear_timeout) | Timeout Members |
///
/// The voice changes ([`mute`](Self::mute), [`deafen`](Self::deafen),
/// [`move_to`](Self::move_to)) only work while the member is in a voice
/// channel; Discord refuses them otherwise. The preflight checks the
/// member's current voice channel when the cache has the member's voice
/// state (it keeps every member's only with the voice state cache policy),
/// and otherwise lets Discord decide.
///
/// Lower-level equivalent: [`Api::update_guild_member`](rda_http::client::Api::update_guild_member).
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId, afk: rda::model::id::ChannelId) -> rda::Result {
/// use rda::prelude::*;
///
/// ctx.guild_id()?
///     .edit_member(&ctx, user)
///     .nickname("Sleepy")
///     .mute(true)
///     .move_to(afk)
///     .reason("Away from keyboard")
///     .await?;
/// # Ok(()) }
/// ```
// discord: developers/resources/guild.mdx, "Modify Guild Member" (the
// permission of every field, X-Audit-Log-Reason, MOVE_MEMBERS and
// permission to connect for a move, 400 for mute or deaf outside voice).
#[must_use = "nothing changes until it is awaited"]
pub struct EditMember {
    http: Http,
    gate: Gate,
    guild: GuildId,
    user: UserId,
    /// `Some(None)` removes the nickname.
    nick: Option<Option<String>>,
    roles: Option<Vec<RoleId>>,
    mute: Option<bool>,
    deaf: Option<bool>,
    /// `Some(None)` disconnects.
    channel: Option<Option<ChannelId>>,
    /// `Some(None)` ends the timeout.
    timeout: Option<Option<TimeoutEnd>>,
    flags: Option<MemberFlags>,
    reason: Option<String>,
}

impl EditMember {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, user: UserId) -> Self {
        Self {
            http,
            gate,
            guild,
            user,
            nick: None,
            roles: None,
            mute: None,
            deaf: None,
            channel: None,
            timeout: None,
            flags: None,
            reason: None,
        }
    }

    /// Sets the member's server nickname, 1 to 32 characters; an empty
    /// `nickname` removes it, like [`clear_nickname`](Self::clear_nickname).
    /// For the bot's own nickname, use
    /// [`GuildIdExt::set_my_nickname`](super::GuildIdExt::set_my_nickname).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .edit_member(&ctx, user)
    ///     .nickname("Quiz master")
    ///     .reason("Won the quiz")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn nickname(mut self, nickname: impl Into<String>) -> Self {
        self.nick = Some(Some(nickname.into()));
        self
    }

    /// Removes the member's server nickname, so they show under their
    /// display name again.
    pub fn clear_nickname(mut self) -> Self {
        self.nick = Some(None);
        self
    }

    /// Replaces all of the member's roles with `roles` (without
    /// `@everyone`, which every member has); an empty list takes every
    /// role away. Repeated roles are sent once. Roles managed by an
    /// integration (a bot's own role, the booster role) cannot be given or
    /// taken, but may stay in the list when the member has them.
    ///
    /// To add roles without knowing the current ones, use
    /// [`GuildIdExt::add_roles`](super::GuildIdExt::add_roles).
    pub fn roles(mut self, roles: impl IntoIterator<Item = RoleId>) -> Self {
        let mut list: Vec<RoleId> = Vec::new();
        for role in roles {
            if !list.contains(&role) {
                list.push(role);
            }
        }
        self.roles = Some(list);
        self
    }

    /// Server-mutes the member in voice channels (`true`), or lifts it
    /// (`false`). The member must be in a voice channel.
    pub fn mute(mut self, mute: bool) -> Self {
        self.mute = Some(mute);
        self
    }

    /// Server-deafens the member in voice channels (`true`), or lifts it
    /// (`false`). The member must be in a voice channel.
    pub fn deafen(mut self, deafen: bool) -> Self {
        self.deaf = Some(deafen);
        self
    }

    /// Moves the member to voice or stage channel `channel`. The member
    /// must be in a voice channel already. Replaces an earlier
    /// [`disconnect`](Self::disconnect).
    pub fn move_to(mut self, channel: impl Into<ChannelId>) -> Self {
        self.channel = Some(Some(channel.into()));
        self
    }

    /// Disconnects the member from voice. Replaces an earlier
    /// [`move_to`](Self::move_to).
    pub fn disconnect(mut self) -> Self {
        self.channel = Some(None);
        self
    }

    /// Times the member out for `duration` from when the request is sent
    /// (more than zero, at most 28 days). The owner and administrators
    /// cannot be timed out.
    pub fn timeout(mut self, duration: Duration) -> Self {
        self.timeout = Some(Some(TimeoutEnd::After(duration)));
        self
    }

    /// Times the member out until `until`, at most 28 days from now. The
    /// owner and administrators cannot be timed out.
    pub fn timeout_until(mut self, until: Timestamp) -> Self {
        self.timeout = Some(Some(TimeoutEnd::At(until)));
        self
    }

    /// Ends the member's timeout now.
    pub fn clear_timeout(mut self) -> Self {
        self.timeout = Some(None);
        self
    }

    /// Sets the member's flags. A bot can only change
    /// [`MemberFlags::BYPASSES_VERIFICATION`], which lets the member write
    /// before they meet the server's verification requirements; take the
    /// other flags over from the member:
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, member: rda::model::guild::GuildMember) -> rda::Result {
    /// use rda::model::flags::MemberFlags;
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .edit_member(&ctx, member.user.id)
    ///     .flags(member.flags | MemberFlags::BYPASSES_VERIFICATION)
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Guild Member Flags" (the
    // "Editable" column).
    pub fn flags(mut self, flags: MemberFlags) -> Self {
        self.flags = Some(flags);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// Checks the change, builds the body and sends it.
    pub(super) async fn send(self) -> Result<GuildMember> {
        let Self {
            http,
            gate,
            guild,
            user,
            nick,
            roles,
            mute,
            deaf,
            channel,
            timeout,
            flags,
            reason,
        } = self;
        let mut body = UpdateGuildMemberRequest::new();
        if let Some(flags) = flags {
            // Discord accepts any of several permissions for it, so the
            // preflight leaves the check to Discord.
            body = body.flags(flags);
        }

        if let Some(nick) = &nick {
            body = match checked_nickname(nick.as_deref())? {
                Some(nick) => body.nick(nick),
                None => body.clear_nick(),
            };
            gate.member(guild, user, MemberAction::EditNickname)?;
        }

        if let Some(timeout) = timeout {
            body = match timeout {
                Some(end) => {
                    let until = timeout_end(&http, end)?;
                    gate.member(guild, user, MemberAction::Timeout)?;
                    body.communication_disabled_until(until)
                }
                None => {
                    gate.guild(guild, Permissions::MODERATE_MEMBERS)?;
                    body.clear_communication_disabled_until()
                }
            };
        }

        if let Some(roles) = &roles {
            gate.guild(guild, Permissions::MANAGE_ROLES)?;
            // Only the roles that change need to rank below the bot's; with
            // the member's roles unknown, Discord decides.
            if let Some(current) = gate.member_roles(guild, user) {
                for role in roles.iter().filter(|role| !current.contains(role)) {
                    gate.role(guild, *role, RoleAction::Assign)?;
                }
                for role in current.iter().filter(|role| !roles.contains(role)) {
                    gate.role(guild, *role, RoleAction::Remove)?;
                }
            }
            body = body.roles(roles.iter().copied());
        }

        // The member's voice channel, when the cache has their voice
        // state: voice permissions are checked there.
        let current_voice = gate.voice_channel(guild, user);
        let in_voice = |required: Permissions| match current_voice {
            Some(current) => gate.channel(current, ChannelAction::Require(required)),
            None => Ok(()),
        };
        if let Some(mute) = mute {
            in_voice(Permissions::MUTE_MEMBERS)?;
            body = body.mute(mute);
        }
        if let Some(deaf) = deaf {
            in_voice(Permissions::DEAFEN_MEMBERS)?;
            body = body.deaf(deaf);
        }
        if let Some(channel) = channel {
            in_voice(Permissions::MOVE_MEMBERS)?;
            body = match channel {
                Some(channel) => {
                    gate.channel(
                        channel,
                        ChannelAction::Require(Permissions::MOVE_MEMBERS | Permissions::CONNECT),
                    )?;
                    body.channel_id(channel)
                }
                None => body.clear_channel_id(),
            };
        }

        let mut request = http
            .api()
            .update_guild_member(guild, user, body)
            .idempotent();
        if let Some(reason) = &reason {
            request = request.reason(reason);
        }
        Ok(request.await?)
    }
}

/// The end of a timeout as a timestamp, checked against the 28-day limit
/// with the client's clock.
///
/// # Errors
///
/// A user error for a timeout of zero or one that ends more than 28 days
/// from now.
fn timeout_end(http: &Http, end: TimeoutEnd) -> Result<Timestamp> {
    let now = http.clock().wall().as_unix_millis();
    // At most 28 days in the future, so the milliseconds fit an i64.
    let max = i64::try_from(TIMEOUT_MAX.as_millis()).unwrap_or(i64::MAX);
    let until = match end {
        TimeoutEnd::After(duration) => {
            if duration.is_zero() || duration > TIMEOUT_MAX {
                return Err(Error::user(
                    "A timeout lasts more than zero seconds and at most 28 days.",
                ));
            }
            let millis = i64::try_from(duration.as_millis()).unwrap_or(i64::MAX);
            now.checked_add(millis)
                .and_then(Timestamp::from_unix_millis)
                .ok_or_else(|| Error::internal("the timeout end is out of range"))?
        }
        TimeoutEnd::At(until) => {
            if until.as_unix_millis().saturating_sub(now) > max {
                return Err(Error::user(
                    "A timeout ends at most 28 days from now; choose an earlier end.",
                ));
            }
            until
        }
    };
    Ok(until)
}

impl fmt::Debug for EditMember {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditMember")
            .field("guild", &self.guild)
            .field("user", &self.user)
            .field("nick", &self.nick)
            .field("roles", &self.roles)
            .field("mute", &self.mute)
            .field("deaf", &self.deaf)
            .field("channel", &self.channel)
            .field("timeout", &self.timeout)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditMember {
    type Output = Result<GuildMember>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change; the result is the member as Discord has it
    /// afterwards.
    ///
    /// # Errors
    ///
    /// An internal error when nothing was set to change. A user error,
    /// before anything is sent, for a nickname of more than 32 characters
    /// or a timeout of zero or of more than 28 days; a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// cannot make one of the changes (nothing is sent then); otherwise
    /// when Discord rejects the request, for example a voice change for a
    /// member who is not in a voice channel.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}

/// Roles given to a member, from
/// [`GuildIdExt::add_roles`](super::GuildIdExt::add_roles); await it to
/// send.
///
/// When the cache keeps the member (its member policy decides; by default
/// it keeps only the bot's own membership) and the bot has the privileged
/// `GUILD_MEMBERS` intent, which tells it when a member's roles change, the
/// new role list is computed from the cached roles and sent in one Modify
/// Guild Member request, so the roles are added together or not at all; a
/// member who already has every role costs no request. The bot's own roles
/// need no intent for this. Otherwise each role is added with its own
/// request (Add Guild Member Role), one after the other, which needs no
/// knowledge of the member's roles; a failure then stops at the first
/// role Discord refuses, and the roles before it stay added.
///
/// A role list computed from the cache can miss a role given a moment
/// ago that the cache has not seen yet; the request would then take that
/// role away. Use [`GuildIdExt::add_role`](super::GuildIdExt::add_role)
/// per role where that matters.
///
/// Lower-level equivalent: [`Api::add_guild_member_role`](rda_http::client::Api::add_guild_member_role)
/// or [`Api::update_guild_member`](rda_http::client::Api::update_guild_member).
#[must_use = "no role is given until it is awaited"]
pub struct AddRoles {
    http: Http,
    gate: Gate,
    guild: GuildId,
    user: UserId,
    roles: Vec<RoleId>,
    reason: Option<String>,
}

impl AddRoles {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        guild: GuildId,
        user: UserId,
        roles: impl IntoIterator<Item = RoleId>,
    ) -> Self {
        let mut list: Vec<RoleId> = Vec::new();
        for role in roles {
            if !list.contains(&role) {
                list.push(role);
            }
        }
        Self {
            http,
            gate,
            guild,
            user,
            roles: list,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    async fn send(self) -> Result {
        let Self {
            http,
            gate,
            guild,
            user,
            roles,
            reason,
        } = self;
        if let Some(current) = gate.member_roles(guild, user) {
            // Only the roles the member lacks are given, and checked.
            let missing: Vec<RoleId> = roles
                .iter()
                .filter(|role| !current.contains(role))
                .copied()
                .collect();
            if missing.is_empty() {
                return Ok(());
            }
            for role in &missing {
                gate.role(guild, *role, RoleAction::Assign)?;
            }
            let mut all = current;
            all.extend(missing);
            let body = UpdateGuildMemberRequest::new().roles(all);
            let mut request = http
                .api()
                .update_guild_member(guild, user, body)
                .idempotent();
            if let Some(reason) = &reason {
                request = request.reason(reason);
            }
            request.await?;
            return Ok(());
        }
        for role in &roles {
            gate.role(guild, *role, RoleAction::Assign)?;
        }
        for role in roles {
            let mut request = http.api().add_guild_member_role(guild, user, role);
            if let Some(reason) = &reason {
                request = request.reason(reason);
            }
            request.await?;
        }
        Ok(())
    }
}

impl fmt::Debug for AddRoles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AddRoles")
            .field("guild", &self.guild)
            .field("user", &self.user)
            .field("roles", &self.roles)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for AddRoles {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Gives the roles.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error, with nothing sent, when the
    /// preflight knows the bot cannot give one of the roles (Manage Roles
    /// missing, or a role at or above the bot's highest role); otherwise
    /// when Discord rejects a request. With one request per role, the
    /// roles added before the failing one stay added.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}

/// Roles given and taken in one step, from
/// [`GuildIdExt::change_roles`](super::GuildIdExt::change_roles); await it
/// for the member as they are afterwards.
///
/// The member's current roles are read from Discord, and the new list is
/// sent in one Modify Guild Member request.
#[must_use = "no role changes until it is awaited"]
pub struct ChangeRoles {
    http: Http,
    gate: Gate,
    guild: GuildId,
    user: UserId,
    add: Vec<RoleId>,
    remove: Vec<RoleId>,
    reason: Option<String>,
}

impl ChangeRoles {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        guild: GuildId,
        user: UserId,
        add: impl IntoIterator<Item = RoleId>,
        remove: impl IntoIterator<Item = RoleId>,
    ) -> Self {
        Self {
            http,
            gate,
            guild,
            user,
            add: add.into_iter().collect(),
            remove: remove.into_iter().collect(),
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    async fn send(self) -> Result<GuildMember> {
        let api = self.http.api();
        let member = api.get_guild_member(self.guild, self.user).await?;
        let mut roles = member.roles.clone();
        roles.retain(|role| !self.remove.contains(role) || self.add.contains(role));
        for role in &self.add {
            if !roles.contains(role) {
                roles.push(*role);
            }
        }
        let (old, new) = (&member.roles, &roles);
        let given = new.iter().filter(|role| !old.contains(role));
        let taken = old.iter().filter(|role| !new.contains(role));
        let changed: Vec<RoleId> = given.chain(taken).copied().collect();
        if changed.is_empty() {
            return Ok(member);
        }
        for role in changed {
            self.gate.role(self.guild, role, RoleAction::Assign)?;
        }
        let body = UpdateGuildMemberRequest::new().roles(roles);
        let mut request = api
            .update_guild_member(self.guild, self.user, body)
            .idempotent();
        if let Some(reason) = &self.reason {
            request = request.reason(reason);
        }
        Ok(request.await?)
    }
}

impl fmt::Debug for ChangeRoles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChangeRoles")
            .field("guild", &self.guild)
            .field("user", &self.user)
            .field("add", &self.add)
            .field("remove", &self.remove)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for ChangeRoles {
    type Output = Result<GuildMember>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Changes the roles.
    ///
    /// # Errors
    ///
    /// When the user is not a member; a `MissingPermissions` user error when
    /// the preflight knows the bot cannot give or take one of the roles;
    /// otherwise when Discord rejects a request. Nothing changed then.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}

/// Several roles taken from a member, from
/// [`GuildIdExt::remove_roles`](super::GuildIdExt::remove_roles); await it
/// to take them.
///
/// It works like [`AddRoles`]: when the bot has the member's current roles
/// in its cache, one request sends the roles that stay; otherwise one
/// request per role (Remove Guild Member Role), one after the other. The
/// same note about a role given a moment ago applies.
#[must_use = "no role is taken until it is awaited"]
pub struct RemoveRoles {
    http: Http,
    gate: Gate,
    guild: GuildId,
    user: UserId,
    roles: Vec<RoleId>,
    reason: Option<String>,
}

impl RemoveRoles {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        guild: GuildId,
        user: UserId,
        roles: impl IntoIterator<Item = RoleId>,
    ) -> Self {
        let mut list: Vec<RoleId> = Vec::new();
        for role in roles {
            if !list.contains(&role) {
                list.push(role);
            }
        }
        Self {
            http,
            gate,
            guild,
            user,
            roles: list,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    async fn send(self) -> Result {
        let Self {
            http,
            gate,
            guild,
            user,
            mut roles,
            reason,
        } = self;
        let current = gate.member_roles(guild, user);
        if let Some(current) = &current {
            roles.retain(|role| current.contains(role));
        }
        if roles.is_empty() {
            return Ok(());
        }
        for role in &roles {
            gate.role(guild, *role, RoleAction::Assign)?;
        }
        if let Some(current) = current {
            let left = current.into_iter().filter(|role| !roles.contains(role));
            let body = UpdateGuildMemberRequest::new().roles(left);
            let mut request = http
                .api()
                .update_guild_member(guild, user, body)
                .idempotent();
            if let Some(reason) = &reason {
                request = request.reason(reason);
            }
            request.await?;
            return Ok(());
        }
        for role in roles {
            let mut request = http.api().delete_guild_member_role(guild, user, role);
            if let Some(reason) = &reason {
                request = request.reason(reason);
            }
            request.await?;
        }
        Ok(())
    }
}

impl fmt::Debug for RemoveRoles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoveRoles")
            .field("guild", &self.guild)
            .field("user", &self.user)
            .field("roles", &self.roles)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for RemoveRoles {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Takes the roles.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error, with nothing sent, when the
    /// preflight knows the bot cannot take one of the roles; otherwise when
    /// Discord rejects a request. With one request per role, the roles
    /// taken before the failing one stay taken.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}
