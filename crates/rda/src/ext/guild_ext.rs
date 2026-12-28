//! Methods on guild IDs.

use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::error::codes;
use rda_http::paginate::{GuildBans, ScheduledEventUsers};
use rda_model::automod::AutoModerationRule;
use rda_model::channel::{Channel, Threads};
use rda_model::guild::{
    Emoji, GuildBan, GuildChannel, GuildJoinRequest, GuildMember, GuildPreview, GuildRole,
    GuildSticker, GuildTemplate, GuildWelcomeScreen, GuildWithCounts, Integration, SoundboardSound,
    VanityUrl, WidgetSettings,
};
use rda_model::id::{
    AutoModerationRuleId, ChannelId, EmojiId, GuildId, IntegrationId, JoinRequestId, RoleId,
    ScheduledEventExceptionId, ScheduledEventId, SoundboardSoundId, StickerId, UserId,
};
use rda_model::invite::Invite;
use rda_model::permissions::Permissions;
use rda_model::timestamp::Timestamp;
use rda_model::voice::VoiceRegion;
use rda_model::webhook::Webhook;

use super::add_member::AddMember;
use super::audit_log::AuditLog;
use super::automod::{AutoModTrigger, CreateAutoModRule, DeleteAutoModRule, EditAutoModRule};
use super::channels::CreateChannel;
use super::emojis::{CreateEmoji, DeleteEmoji, EditEmoji};
use super::guild_edit::EditGuild;
use super::guild_info::{self, DeleteIntegration, EditWidget};
use super::incidents::EditIncidentActions;
use super::invites::DeleteInvite;
use super::join_requests::{self, FetchJoinRequests, RejectJoinRequest};
use super::member_edit::{AddRoles, ChangeRoles, EditMember, RemoveRoles};
use super::members::{Prune, SearchMembers};
use super::message_actions::{MoveMembers, SwitchInvites};
use super::message_search::SearchMessages;
use super::occurrences::{self, EditOccurrence, Occurrence};
use super::onboarding::{EditOnboarding, EditWelcomeScreen};
use super::profile::EditGuildProfile;
use super::roles::{CreateRole, DeleteRole, EditRole};
use super::scheduled_events::{
    CreateScheduledEvent, EditScheduledEvent, EventLocation, FetchScheduledEvent,
    FetchScheduledEvents,
};
use super::soundboard::{CreateSoundboardSound, DeleteSoundboardSound, EditSoundboardSound};
use super::stickers::{CreateSticker, DeleteSticker, EditSticker};
use super::templates::{self, CreateTemplate, EditTemplate};
use super::{Act, AsHttp, Ban, BulkBan, Gate, Moderation, stage};
use crate::error::Result;
use crate::helpers::positions::SetRolePosition;

/// Methods on [`GuildId`].
///
/// Only RDA implements this trait.
pub trait GuildIdExt: crate::sealed::Sealed {
    /// Bans `users` from the guild with Discord's bulk endpoint, 200 at a
    /// time. Repeated IDs are dropped. Needs the Ban Members and Manage
    /// Guild permissions. Set how much of their recent messages to delete
    /// and an audit log reason on the returned [`BulkBan`], then await it.
    ///
    /// Users Discord could not ban, including those already banned, are
    /// listed in [`BulkOutcome::failed`] rather than failing the call.
    ///
    /// With the client's permission preflight on, a bot known to lack
    /// either permission gets a `MissingPermissions` user error and
    /// nothing is sent. The role hierarchy is not checked per user:
    /// Discord lists users above the bot in `failed`.
    ///
    /// Banning more than 3 users and more than 20% of the guild's members
    /// needs [`BulkBan::confirm`].
    ///
    /// [`BulkOutcome::failed`]: super::BulkOutcome::failed
    fn bulk_ban(self, via: &impl AsHttp, users: impl IntoIterator<Item = UserId>) -> BulkBan;

    /// Bans `user` from the guild, member or not. Needs the Ban Members
    /// permission and, for a member, a highest role above theirs. Set how
    /// much of their recent messages to delete and an audit log reason on
    /// the returned [`Ban`], then await it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId) -> rda::Result {
    /// use std::time::Duration;
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .ban(&ctx, user)
    ///     .delete_messages(Duration::from_secs(24 * 60 * 60))
    ///     .reason("Spam")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    fn ban(self, via: &impl AsHttp, user: impl Into<UserId>) -> Ban;

    /// Lifts `user`'s ban, so they can join again with an invite. Needs
    /// the Ban Members permission. Set an audit log reason on the returned
    /// [`Moderation`], then await it.
    fn unban(self, via: &impl AsHttp, user: impl Into<UserId>) -> Moderation;

    /// Kicks member `user` from the guild; they can join again with an
    /// invite. Needs the Kick Members permission and a highest role above
    /// theirs. Set an audit log reason on the returned [`Moderation`],
    /// then await it.
    fn kick(self, via: &impl AsHttp, user: impl Into<UserId>) -> Moderation;

    /// Times member `user` out for `duration` (more than zero, at most 28
    /// days): they cannot send messages, react or speak until it ends.
    /// Needs the Timeout Members permission (shown as Timeout Members);
    /// the owner and administrators cannot be timed out. A new timeout
    /// replaces a running one.
    fn timeout(self, via: &impl AsHttp, user: impl Into<UserId>, duration: Duration) -> Moderation;

    /// Ends member `user`'s timeout now. Needs the Timeout Members
    /// permission.
    fn remove_timeout(self, via: &impl AsHttp, user: impl Into<UserId>) -> Moderation;

    /// Gives member `user` the role `role`. Needs the Manage Roles
    /// permission, and the role must be below the bot's highest role.
    /// Roles managed by an integration (a bot's own role, the booster
    /// role) and `@everyone` cannot be given. Giving a role the member
    /// already has changes nothing. Set an audit log reason on the
    /// returned [`Moderation`], then await it.
    ///
    /// With the client's permission preflight on, a bot known to lack the
    /// permission or to rank too low gets a `MissingPermissions` user
    /// error and nothing is sent.
    ///
    /// Low-level equivalent: [`Api::add_guild_member_role`](rda_http::client::Api::add_guild_member_role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, verified: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .add_role(&ctx, ctx.user_id(), verified)
    ///     .reason("Passed verification")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Add Guild Member Role"
    // (MANAGE_ROLES, X-Audit-Log-Reason); developers/topics/permissions.mdx,
    // "Permission Hierarchy".
    fn add_role(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        role: impl Into<RoleId>,
    ) -> Moderation;

    /// Takes the role `role` from member `user`. Needs the Manage Roles
    /// permission, and the role must be below the bot's highest role.
    /// Removing a role the member does not have changes nothing. Set an
    /// audit log reason on the returned [`Moderation`], then await it.
    ///
    /// With the client's permission preflight on, a bot known to lack the
    /// permission or to rank too low gets a `MissingPermissions` user
    /// error and nothing is sent.
    ///
    /// Low-level equivalent: [`Api::delete_guild_member_role`](rda_http::client::Api::delete_guild_member_role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, muted: rda::model::id::RoleId, user: rda::model::id::UserId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.remove_role(&ctx, user, muted).reason("Unmuted").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Remove Guild Member Role"
    // (MANAGE_ROLES, X-Audit-Log-Reason).
    fn remove_role(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        role: impl Into<RoleId>,
    ) -> Moderation;

    /// Sets member `user`'s server nickname to `nick` (1 to 32
    /// characters), or removes it with `None` (an empty `nick` also
    /// removes it), so the member shows under their display name again.
    /// Needs the Manage Nicknames permission and a highest role above
    /// theirs; nobody can rename the server owner. Set an audit log reason
    /// on the returned [`Moderation`], then await it.
    ///
    /// For the bot's own nickname, use
    /// [`set_my_nickname`](Self::set_my_nickname), which needs only the
    /// Change Nickname permission. When the client's permission preflight
    /// knows the bot's user ID, `set_nickname` with the bot as `user`
    /// does the same.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let guild = ctx.guild_id()?;
    /// guild.set_nickname(&ctx, user, Some("Moderated name")).reason("Offensive name").await?;
    /// guild.set_nickname(&ctx, user, None).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild Member" (nick:
    // MANAGE_NICKNAMES); developers/resources/user.mdx, "Usernames and
    // Nicknames" (1 to 32 characters).
    fn set_nickname(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        nick: Option<&str>,
    ) -> Moderation;

    /// Sets the bot's own nickname in the guild to `nick` (1 to 32
    /// characters), or removes it with `None` (or an empty `nick`). Needs
    /// the Change Nickname permission. Set an audit log reason on the
    /// returned [`Moderation`], then await it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.set_my_nickname(&ctx, Some("Helper")).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Current Member"
    // (nick: CHANGE_NICKNAME, X-Audit-Log-Reason).
    fn set_my_nickname(self, via: &impl AsHttp, nick: Option<&str>) -> Moderation;

    /// Changes member `user` in one request: chain the nickname, roles,
    /// voice mute, deafen and channel, and timeout to change on the
    /// returned [`EditMember`], add an audit log reason, then await it
    /// for the updated member. Its docs list the permission each change
    /// needs; with the client's permission preflight on, a change the bot
    /// is known to be unable to make fails with a `MissingPermissions`
    /// user error and nothing is sent.
    ///
    /// For a single change, the shortcuts read better:
    /// [`set_nickname`](Self::set_nickname), [`timeout`](Self::timeout),
    /// [`add_role`](Self::add_role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId, member: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let updated = ctx
    ///     .guild_id()?
    ///     .edit_member(&ctx, user)
    ///     .roles([member])
    ///     .clear_nickname()
    ///     .clear_timeout()
    ///     .reason("Appeal accepted")
    ///     .await?;
    /// ctx.reply(format!("They have {} roles now.", updated.roles.len())).await?;
    /// # Ok(()) }
    /// ```
    fn edit_member(self, via: &impl AsHttp, user: impl Into<UserId>) -> EditMember;

    /// Lists the guild's active threads, public and private, newest
    /// first, with the bot's thread membership for each thread it has
    /// joined ([`Threads::members`]). One request; archived threads are
    /// listed per channel with
    /// [`Http::public_archived_threads`](rda_http::client::Http::public_archived_threads).
    ///
    /// Lower-level equivalent: [`Api::list_guild_active_threads`](rda_http::client::Api::list_guild_active_threads).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let active = ctx.guild_id()?.fetch_active_threads(&ctx).await?;
    /// ctx.reply(format!("{} threads are active.", active.threads.len())).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not
    /// in the guild.
    // discord: developers/resources/guild.mdx, "List Active Guild Threads".
    fn fetch_active_threads(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Threads>>;

    /// Moves member `user` to voice or stage channel `channel`; they must
    /// be in a voice channel already. Needs the Move Members permission
    /// and Connect in `channel` (with preflight, checked in both the
    /// member's cached voice channel and `channel`). A shortcut for
    /// [`edit_member`](Self::edit_member)`(..).move_to(channel)`; chain an
    /// audit log reason, then await it for the updated member.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId, stage: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.move_member(&ctx, user, stage).reason("Event starts").await?;
    /// # Ok(()) }
    /// ```
    fn move_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        channel: impl Into<ChannelId>,
    ) -> EditMember;

    /// Disconnects member `user` from voice. Needs the Move Members
    /// permission. A shortcut for
    /// [`edit_member`](Self::edit_member)`(..).disconnect()`.
    fn disconnect_member(self, via: &impl AsHttp, user: impl Into<UserId>) -> EditMember;

    /// Server-mutes member `user` in voice (`true`) or lifts it
    /// (`false`); they must be in a voice channel. Needs the Mute Members
    /// permission. A shortcut for
    /// [`edit_member`](Self::edit_member)`(..).mute(mute)`.
    fn server_mute(self, via: &impl AsHttp, user: impl Into<UserId>, mute: bool) -> EditMember;

    /// Server-deafens member `user` in voice (`true`) or lifts it
    /// (`false`); they must be in a voice channel. Needs the Deafen
    /// Members permission. A shortcut for
    /// [`edit_member`](Self::edit_member)`(..).deafen(deafen)`.
    fn server_deafen(self, via: &impl AsHttp, user: impl Into<UserId>, deafen: bool) -> EditMember;

    /// Replaces all of member `user`'s roles with `roles`, in one
    /// request. Needs the Manage Roles permission, and every role added
    /// or removed must be below the bot's highest role. A shortcut for
    /// [`edit_member`](Self::edit_member)`(..).roles(roles)`; to add
    /// roles instead, use [`add_roles`](Self::add_roles).
    fn set_roles(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        roles: impl IntoIterator<Item = RoleId>,
    ) -> EditMember;

    /// Gives member `user` the roles `roles`, keeping the ones they have.
    /// Needs the Manage Roles permission, and every role must be below
    /// the bot's highest role. This is one request when the cache has the
    /// member and the bot has the `GUILD_MEMBERS` intent; otherwise one per
    /// role (see [`AddRoles`]). Chain an audit log reason, then await it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, verified: rda::model::id::RoleId, member: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .add_roles(&ctx, ctx.user_id(), [verified, member])
    ///     .reason("Passed verification")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Add Guild Member Role" and
    // "Modify Guild Member" (roles: MANAGE_ROLES).
    fn add_roles(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        roles: impl IntoIterator<Item = RoleId>,
    ) -> AddRoles;

    /// Adds `user` to the guild with the access token of their login, for a
    /// website with "log in and join our server". Set roles or a nickname on
    /// the returned [`AddMember`], then await it for the new member, or
    /// `None` when the user is in the guild already.
    ///
    /// The user must have granted the `guilds.join` scope to the bot's own
    /// application, and the bot must be in the guild with the Create Invite
    /// permission.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(http: rda::http::client::Http, grant: rda::http::oauth::TokenGrant, guild: rda::model::id::GuildId, user: rda::model::id::UserId, verified: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let joined = guild
    ///     .add_member(&http, user, grant.access_token())
    ///     .roles([verified])
    ///     .await?;
    /// if joined.is_none() {
    ///     // They were here before the login.
    ///     guild.add_roles(&http, user, [verified]).await?;
    /// }
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Add Guild Member".
    fn add_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        token: &rda_http::oauth::AccessToken,
    ) -> AddMember
    where
        Self: Sized + Into<GuildId>,
    {
        let user = user.into();
        let http = via.as_http().clone();
        AddMember::new(http, Gate::of(via), self.into(), user, token.clone())
    }

    /// Takes the roles `roles` from member `user`, keeping the others.
    /// Works like [`add_roles`](Self::add_roles), in one request or one per
    /// role; the same permissions are needed. Chain an audit log reason, then
    /// await it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, muted: rda::model::id::RoleId, new: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.remove_roles(&ctx, ctx.user_id(), [muted, new]).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Remove Guild Member Role"
    // and "Modify Guild Member" (roles: MANAGE_ROLES).
    fn remove_roles(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        roles: impl IntoIterator<Item = RoleId>,
    ) -> RemoveRoles
    where
        Self: Sized + Into<GuildId>,
    {
        let user = user.into();
        RemoveRoles::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            user,
            roles,
        )
    }

    /// Makes the bot leave the guild. It needs a new invite to come back,
    /// and its guild commands there stay registered until removed.
    ///
    /// # Errors
    ///
    /// When Discord rejects the request; a bot cannot leave a guild it
    /// owns.
    fn leave(self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Changes member `user`'s roles in one step: gives them `add` and takes
    /// `remove`, keeping the others. They never have both or neither, as they
    /// would between [`add_roles`](Self::add_roles) and
    /// [`remove_roles`](Self::remove_roles). A role in both lists is given.
    ///
    /// Reads the member's roles from Discord first, not from the cache, then
    /// sends the change in one request (none when nothing changes). Needs
    /// the Manage Roles permission, and every role that changes must be below
    /// the bot's highest role. Chain an audit log reason, then await it for
    /// the member.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, red: rda::model::id::RoleId, blue: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .change_roles(&ctx, ctx.user_id(), [blue], [red])
    ///     .reason("Picked another color")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    fn change_roles(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        add: impl IntoIterator<Item = RoleId>,
        remove: impl IntoIterator<Item = RoleId>,
    ) -> ChangeRoles
    where
        Self: Sized + Into<GuildId>,
    {
        let user = user.into();
        let http = via.as_http().clone();
        ChangeRoles::new(http, Gate::of(via), self.into(), user, add, remove)
    }

    /// Moves `users` to voice or stage channel `channel`, one after the
    /// other: everybody back from the breakout rooms, or a whole team at
    /// once. Returns those who were moved; who left voice meanwhile is
    /// passed over. Needs the Move Members permission and Connect in
    /// `channel`.
    ///
    /// Who is in a channel is in the cache: `GuildCache::voice_channel_states`.
    ///
    /// # Errors
    ///
    /// The first other failure, such as a missing permission; who was moved
    /// before stays moved. [`MoveMembers::outcome`] tells who that is.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, team: Vec<rda::model::id::UserId>, stage: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let moved = ctx.guild_id()?.move_members(&ctx, team, stage).await?;
    /// ctx.reply(format!("Moved {} people.", moved.len())).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild Member"
    // (`channel_id`: MOVE_MEMBERS).
    fn move_members(
        self,
        via: &impl AsHttp,
        users: impl IntoIterator<Item = UserId>,
        channel: impl Into<ChannelId>,
    ) -> MoveMembers
    where
        Self: Sized + Into<GuildId>,
    {
        let users = users.into_iter().collect();
        MoveMembers::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            users,
            channel.into(),
        )
    }

    /// Fetches the guild from Discord, past the cache: for a value that must
    /// be current, or what the cache does not keep, such as the approximate
    /// number of members who are online.
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not in
    /// the guild.
    // discord: developers/resources/guild.mdx, "Get Guild".
    fn fetch(self, via: &impl AsHttp) -> BoxFuture<'static, Result<GuildWithCounts>>
    where
        Self: Sized + Into<GuildId>,
    {
        let http = via.as_http().clone();
        let guild = self.into();
        Box::pin(async move { Ok(http.api().get_guild(guild).with_counts(true).await?) })
    }

    /// Fetches the guild's channels from Discord, past the cache, in no
    /// particular order. Threads are not among them; see
    /// [`fetch_active_threads`](Self::fetch_active_threads).
    ///
    /// With the feature `cache`, the guild's cached structure has the
    /// channels without a request, also sorted as the client shows them.
    ///
    /// Low-level equivalent: [`Api::list_guild_channels`](rda_http::client::Api::list_guild_channels).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not in
    /// the guild.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let channels = ctx.guild_id()?.fetch_channels(&ctx).await?;
    /// let voice = channels.iter().filter(|channel| channel.kind.is_voice_based());
    /// ctx.reply(format!("{} voice channels", voice.count())).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Get Guild Channels" ("Does
    // not include threads").
    fn fetch_channels(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<GuildChannel>>>
    where
        Self: Sized + Into<GuildId>,
    {
        let (http, guild) = (via.as_http().clone(), self.into());
        Box::pin(async move {
            let found = http.api().list_guild_channels(guild).await?;
            let channels = found.into_iter().filter_map(|channel| match channel {
                Channel::Guild(channel) => Some(channel),
                _ => None,
            });
            Ok(channels.collect())
        })
    }

    /// Fetches the guild's roles from Discord, past the cache, `@everyone`
    /// among them. Their order is not the one the client shows; that is by
    /// `position`.
    ///
    /// Low-level equivalent: [`Api::list_guild_roles`](rda_http::client::Api::list_guild_roles).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not in
    /// the guild.
    // discord: developers/resources/guild.mdx, "Get Guild Roles".
    fn fetch_roles(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<GuildRole>>>
    where
        Self: Sized + Into<GuildId>,
    {
        let (http, guild) = (via.as_http().clone(), self.into());
        Box::pin(async move { Ok(http.api().list_guild_roles(guild).await?) })
    }

    /// Fetches one role from Discord, past the cache.
    ///
    /// Low-level equivalent: [`Api::get_guild_role`](rda_http::client::Api::get_guild_role).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request: `404` (error code 10011) for a role
    /// the guild does not have.
    // discord: developers/resources/guild.mdx, "Get Guild Role".
    fn fetch_role(
        self,
        via: &impl AsHttp,
        role: impl Into<RoleId>,
    ) -> BoxFuture<'static, Result<GuildRole>>
    where
        Self: Sized + Into<GuildId>,
    {
        let (http, guild, role) = (via.as_http().clone(), self.into(), role.into());
        Box::pin(async move { Ok(http.api().get_guild_role(guild, role).await?) })
    }

    /// Fetches member `user` from Discord, past the cache: whether they are
    /// (still) in the guild, and their roles as they are now. `None` when
    /// they are not a member.
    ///
    /// `Resolver::member` (feature `cache`) asks the cache
    /// first, which is faster where a slightly old answer will do.
    ///
    /// # Errors
    ///
    /// When Discord rejects the request for another reason, for example when
    /// the bot is not in the guild.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, winner: rda::model::id::UserId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// if ctx.guild_id()?.fetch_member(&ctx, winner).await?.is_none() {
    ///     ctx.reply("The winner left, drawing again.").await?;
    /// }
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Get Guild Member".
    fn fetch_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result<Option<GuildMember>>>
    where
        Self: Sized + Into<GuildId>,
    {
        let user = user.into();
        let http = via.as_http().clone();
        let guild = self.into();
        Box::pin(async move {
            match http.api().get_guild_member(guild, user).await {
                Ok(member) => Ok(Some(member)),
                // discord: developers/topics/opcodes-and-status-codes.mdx,
                // 10007 "Unknown member" and 10013 "Unknown user".
                Err(error)
                    if matches!(
                        error.code(),
                        Some(codes::UNKNOWN_MEMBER | codes::UNKNOWN_USER)
                    ) =>
                {
                    Ok(None)
                }
                Err(error) => Err(error.into()),
            }
        })
    }

    /// Turns the guild's invites off, so that nobody can join with one, until
    /// [`enable_invites`](Self::enable_invites). Needs the Manage Guild
    /// permission. [`EditIncidentActions::pause_invites`] does so for a while
    /// only.
    ///
    /// Await it; it returns whether anything changed. Reads the guild first, as
    /// Discord takes its features only as a whole list.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.disable_invites(&ctx).reason("Raid").await?;
    /// # Ok(()) }
    /// ```
    fn disable_invites(self, via: &impl AsHttp) -> SwitchInvites
    where
        Self: Sized + Into<GuildId>,
    {
        SwitchInvites::new(via.as_http().clone(), self.into(), false)
    }

    /// Turns the guild's invites on again after
    /// [`disable_invites`](Self::disable_invites). Needs the Manage Guild
    /// permission. Await it; it returns whether anything changed.
    fn enable_invites(self, via: &impl AsHttp) -> SwitchInvites
    where
        Self: Sized + Into<GuildId>,
    {
        SwitchInvites::new(via.as_http().clone(), self.into(), true)
    }

    /// Fetches the guild's owner as a member, with two requests: the guild
    /// (for its owner's ID), then the member.
    ///
    /// # Errors
    ///
    /// When either request fails, for example when the bot is not in the
    /// guild.
    fn fetch_owner(self, via: &impl AsHttp) -> BoxFuture<'static, Result<GuildMember>>;

    /// Fetches the bot's own member in the guild: its roles, nickname and
    /// timeout. Asks Discord for the bot's user ID first.
    ///
    /// # Errors
    ///
    /// When either request fails, for example when the bot is not in the
    /// guild.
    fn fetch_me(self, via: &impl AsHttp) -> BoxFuture<'static, Result<GuildMember>>;

    /// Prunes the guild: removes the members who have not been seen for a
    /// number of days (7 unless set with [`Prune::days`]) and have no
    /// roles (see [`Prune::include_roles`]). Await the returned [`Prune`]
    /// to prune, or turn it into a [`dry_run`](Prune::dry_run) that only
    /// counts. Needs the Manage Guild and Kick Members permissions, or
    /// Administrator in a guild with the `PRUNE_REQUIRES_ADMIN` feature.
    ///
    /// For large guilds, Discord advises
    /// [`compute_prune_count(false)`](Prune::compute_prune_count).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, member_role: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let guild = ctx.guild_id()?;
    /// let count = guild.prune(&ctx).days(14).include_roles([member_role]).dry_run().await?;
    /// guild.prune(&ctx).days(14).include_roles([member_role]).reason("Cleanup").await?;
    /// # Ok(()) }
    /// ```
    fn prune(self, via: &impl AsHttp) -> Prune;

    /// Searches the guild's members whose username or nickname starts with
    /// `query` (1 to 100 characters): up to 25 members, or up to a
    /// [`limit`](SearchMembers::limit) of 1 to 1000.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let members = ctx.guild_id()?.search_members(&ctx, "alex").limit(25).await?;
    /// # Ok(()) }
    /// ```
    fn search_members(self, via: &impl AsHttp, query: impl Into<String>) -> SearchMembers;

    /// Searches the guild's messages, newest first: set what to look for on
    /// the returned [`SearchMessages`] (text, authors, channels, "has an
    /// image"), then await it for up to 25 messages and the total count.
    /// Needs the Read Message History permission.
    ///
    /// The first search in a server makes Discord build an index. The
    /// search waits for it, up to 30 seconds
    /// ([`index_wait`](SearchMessages::index_wait)), so
    /// [defer](crate::interaction::ctx::Ctx::defer) a command before
    /// searching.
    ///
    /// Without the Message Content intent enabled for the application,
    /// Discord restricts what a search returns.
    ///
    /// Low-level equivalent: [`Api::search_guild_messages`](rda_http::client::Api::search_guild_messages).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::model::message::SearchHasOption;
    /// use rda::prelude::*;
    ///
    /// ctx.defer().await?;
    /// let found = ctx
    ///     .guild_id()?
    ///     .search_messages(&ctx)
    ///     .content("release")
    ///     .has([SearchHasOption::Link])
    ///     .limit(5)
    ///     .await?;
    /// ctx.reply(format!("{} messages match", found.total)).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/message.mdx, "Search Guild Messages".
    // The default body is there for the reason given at `create_sticker`.
    fn search_messages(self, via: &impl AsHttp) -> SearchMessages
    where
        Self: Sized + Into<GuildId>,
    {
        SearchMessages::new(via.as_http().clone(), self.into())
    }

    /// Changes the guild's settings, such as its name, icon and system
    /// channel: set them on the returned [`EditGuild`], then await it. Needs
    /// the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::update_guild`](rda_http::client::Api::update_guild).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, welcome: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .edit(&ctx)
    ///     .name("Crab Club")
    ///     .icon(std::fs::read("icon.png")?)
    ///     .system_channel(welcome)
    ///     .reason("New season")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild".
    fn edit(self, via: &impl AsHttp) -> EditGuild
    where
        Self: Sized + Into<GuildId>,
    {
        EditGuild::new(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Changes how the bot itself looks in the guild: its nickname, avatar,
    /// banner and "about me" text. Set them on the returned
    /// [`EditGuildProfile`], then await it. For every guild at once, use
    /// [`edit_profile`].
    ///
    /// Low-level equivalent: [`Api::update_my_guild_member`](rda_http::client::Api::update_my_guild_member).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .edit_my_profile(&ctx)
    ///     .nickname("Helper")
    ///     .bio("Use /help to start")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    /// [`edit_profile`]: super::edit_profile
    // discord: developers/resources/guild.mdx, "Modify Current Member".
    fn edit_my_profile(self, via: &impl AsHttp) -> EditGuildProfile
    where
        Self: Sized + Into<GuildId>,
    {
        EditGuildProfile::new(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Looks up the ban of `user`: who is banned and why, or `None` when
    /// they are not banned. Needs the Ban Members or View Audit Log
    /// permission. To read all bans, use [`bans`](Self::bans).
    ///
    /// Low-level equivalent: [`Api::get_guild_ban`](rda_http::client::Api::get_guild_ban).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example for missing
    /// permissions.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, user: rda::model::id::UserId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let text = match ctx.guild_id()?.fetch_ban(&ctx, user).await? {
    ///     Some(ban) => format!("Banned: {}", ban.reason.as_deref().unwrap_or("no reason given")),
    ///     None => "Not banned.".to_owned(),
    /// };
    /// ctx.reply(text).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Get Guild Ban".
    fn fetch_ban(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result<Option<GuildBan>>>
    where
        Self: Sized + Into<GuildId>,
    {
        let user = user.into();
        let http = via.as_http().clone();
        let guild = self.into();
        Box::pin(async move {
            match http.api().get_guild_ban(guild, user).await {
                Ok(ban) => Ok(Some(ban)),
                Err(error) if error.code() == Some(codes::UNKNOWN_BAN) => Ok(None),
                Err(error) => Err(error.into()),
            }
        })
    }

    /// Fetches the guild's stickers. Each sticker's
    /// [`user`](GuildSticker::user), who uploaded it, is filled in only when
    /// the bot has the Create Expressions or Manage Expressions permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_stickers`](rda_http::client::Api::list_guild_stickers).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not
    /// in the guild.
    // discord: developers/resources/sticker.mdx, "List Guild Stickers".
    fn fetch_stickers(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<GuildSticker>>>
    where
        Self: Sized + Into<GuildId>,
    {
        let http = via.as_http().clone();
        let guild = self.into();
        Box::pin(async move { Ok(http.api().list_guild_stickers(guild).await?) })
    }

    /// Changes the name, tags or description of the sticker `sticker`: set
    /// them on the returned [`EditSticker`], then await it. Needs Manage
    /// Expressions, or Create Expressions for a sticker the bot uploaded.
    ///
    /// Low-level equivalent: [`Api::update_guild_sticker`](rda_http::client::Api::update_guild_sticker).
    // discord: developers/resources/sticker.mdx, "Modify Guild Sticker".
    fn edit_sticker(self, via: &impl AsHttp, sticker: StickerId) -> EditSticker
    where
        Self: Sized + Into<GuildId>,
    {
        EditSticker::new(via.as_http().clone(), self.into(), sticker)
    }

    /// Deletes the sticker `sticker`. Set an audit log reason on the
    /// returned [`DeleteSticker`], then await it. Needs Manage Expressions,
    /// or Create Expressions for a sticker the bot uploaded.
    ///
    /// Low-level equivalent: [`Api::delete_guild_sticker`](rda_http::client::Api::delete_guild_sticker).
    // discord: developers/resources/sticker.mdx, "Delete Guild Sticker".
    fn delete_sticker(self, via: &impl AsHttp, sticker: StickerId) -> DeleteSticker
    where
        Self: Sized + Into<GuildId>,
    {
        DeleteSticker::new(via.as_http().clone(), self.into(), sticker)
    }

    /// Fetches the guild's templates, with their usage counts. A template
    /// is a copy of the guild's settings, roles and channels that others
    /// create a guild from. Needs the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_templates`](rda_http::client::Api::list_guild_templates).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the client's permission
    /// preflight knows the bot lacks Manage Guild; otherwise when Discord
    /// rejects the request.
    // discord: developers/resources/guild-template.mdx, "Get Guild Templates".
    fn fetch_templates(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<GuildTemplate>>>
    where
        Self: Sized + Into<GuildId>,
    {
        templates::list(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Makes a template called `name` (1 to 100 characters) from the guild
    /// as it is now. Set a description on the returned [`CreateTemplate`],
    /// then await it for the template. Needs the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::create_guild_template`](rda_http::client::Api::create_guild_template).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let template = ctx
    ///     .guild_id()?
    ///     .create_template(&ctx, "Study group")
    ///     .description("Channels and roles for a course")
    ///     .await?;
    /// ctx.reply(format!("https://discord.new/{}", template.code)).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild-template.mdx, "Create Guild Template".
    fn create_template(self, via: &impl AsHttp, name: impl Into<String>) -> CreateTemplate
    where
        Self: Sized + Into<GuildId>,
    {
        CreateTemplate::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            name.into(),
        )
    }

    /// Changes the name or description of the guild's template `template`,
    /// given as its code or link (`https://discord.new/abc`): set them on
    /// the returned [`EditTemplate`], then await it. Needs the Manage Guild
    /// permission.
    ///
    /// Low-level equivalent: [`Api::update_guild_template`](rda_http::client::Api::update_guild_template).
    // discord: developers/resources/guild-template.mdx, "Modify Guild Template".
    fn edit_template(self, via: &impl AsHttp, template: impl Into<String>) -> EditTemplate
    where
        Self: Sized + Into<GuildId>,
    {
        EditTemplate::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            template.into(),
        )
    }

    /// Updates the guild's template `template`, given as its code or link,
    /// to the guild as it is now. A template does not follow its guild by
    /// itself; [`is_dirty`](GuildTemplate::is_dirty) tells that they
    /// differ. Needs the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::sync_guild_template`](rda_http::client::Api::sync_guild_template).
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, when `template` is neither a
    /// code nor a link, and a `MissingPermissions` one when the preflight
    /// knows the bot lacks Manage Guild; otherwise when Discord rejects the
    /// request.
    // discord: developers/resources/guild-template.mdx, "Sync Guild Template".
    fn sync_template(
        self,
        via: &impl AsHttp,
        template: impl Into<String>,
    ) -> BoxFuture<'static, Result<GuildTemplate>>
    where
        Self: Sized + Into<GuildId>,
    {
        templates::sync(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            template.into(),
        )
    }

    /// Deletes the guild's template `template`, given as its code or link,
    /// and returns it. Guilds made from it stay as they are. Needs the
    /// Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::delete_guild_template`](rda_http::client::Api::delete_guild_template).
    ///
    /// # Errors
    ///
    /// The same as [`sync_template`](Self::sync_template).
    // discord: developers/resources/guild-template.mdx, "Delete Guild Template".
    fn delete_template(
        self,
        via: &impl AsHttp,
        template: impl Into<String>,
    ) -> BoxFuture<'static, Result<GuildTemplate>>
    where
        Self: Sized + Into<GuildId>,
    {
        templates::delete(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            template.into(),
        )
    }

    /// Reads the guild's audit log, newest entry first, a page at a time
    /// as the returned [`AuditLog`] is read. Narrow it by
    /// [`user`](AuditLog::user), [`target`](AuditLog::target) and
    /// [`action`](AuditLog::action) type and bound it with
    /// [`before`](AuditLog::before), [`after`](AuditLog::after) and
    /// [`limit`](AuditLog::limit). Needs the View Audit Log permission.
    fn audit_log(self, via: &impl AsHttp) -> AuditLog;

    /// Moves `role` above or below another role, to an index or by an
    /// offset, counted top first as the Discord client lists roles (see
    /// [`Placement`](crate::helpers::positions::Placement)). Needs the
    /// Manage Roles permission, and the bot can only sort roles below its
    /// own highest role. Set an audit log reason on the returned
    /// [`SetRolePosition`], then await it.
    ///
    /// The roles, the owner and the bot's roles are fetched over REST
    /// (three requests), or read from the cache with
    /// [`SetRolePosition::cached`]. Only the roles whose position has to
    /// change are sent, in one bulk update; nothing is sent when the role
    /// is already in place. A move that would change a role at or above
    /// the bot's highest role is refused before anything is sent (unless
    /// the bot owns the guild).
    ///
    /// Low-level equivalent: [`Api::bulk_update_guild_roles`](rda_http::client::Api::bulk_update_guild_roles).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, moderator: rda::model::id::RoleId, helper: rda::model::id::RoleId) -> rda::Result {
    /// use rda::helpers::positions::Placement;
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .set_role_position(&ctx, moderator, Placement::Above(helper))
    ///     .reason("Moderators rank above helpers")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    #[cfg_attr(
        not(feature = "cache"),
        doc = "[`SetRolePosition::cached`]: crate#feature-flags"
    )]
    fn set_role_position(
        self,
        via: &impl AsHttp,
        role: impl Into<RoleId>,
        placement: crate::helpers::positions::Placement<rda_model::id::marker::RoleMarker>,
    ) -> SetRolePosition;

    /// Creates a channel named `name` (1 to 100 characters) in the guild:
    /// a text channel unless another kind is set on the returned
    /// [`CreateChannel`] ([`voice`](CreateChannel::voice),
    /// [`category`](CreateChannel::category),
    /// [`forum`](CreateChannel::forum), ...), with its category, topic,
    /// permission overwrites and an audit log reason, then await it for
    /// the channel. Needs the Manage Channels permission.
    ///
    /// Discord lowercases text channel names and replaces spaces with
    /// dashes.
    ///
    /// Low-level equivalent: [`Api::create_guild_channel`](rda_http::client::Api::create_guild_channel).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, staff: rda::model::id::RoleId, support: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let guild = ctx.guild_id()?;
    /// let channel = guild
    ///     .create_channel(&ctx, "staff-room")
    ///     .parent(support)
    ///     .topic("Staff only")
    ///     .overwrite(guild.everyone_role(), |p| p.deny(Permissions::VIEW_CHANNEL))
    ///     .overwrite(staff, |p| p.allow(Permissions::VIEW_CHANNEL))
    ///     .reason("Staff channel")
    ///     .await?;
    /// # let _ = channel;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Create Guild Channel".
    fn create_channel(self, via: &impl AsHttp, name: impl Into<String>) -> CreateChannel;

    /// Creates a role named `name` (1 to 100 characters) in the guild.
    /// Set its permissions, color, whether it is hoisted or mentionable,
    /// its emoji and an audit log reason on the returned [`CreateRole`],
    /// then await it for the role. Needs the Manage Roles permission, and
    /// the bot can only grant permissions it has itself.
    ///
    /// Discord puts the new role at the bottom, just above `@everyone`;
    /// move it with [`set_role_position`](Self::set_role_position).
    ///
    /// With the client's permission preflight on, a bot known to lack
    /// Manage Roles or a permission the role would grant gets a
    /// `MissingPermissions` user error and nothing is sent.
    ///
    /// Low-level equivalent: [`Api::create_guild_role`](rda_http::client::Api::create_guild_role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let role = ctx
    ///     .guild_id()?
    ///     .create_role(&ctx, "Helper")
    ///     .permissions(Permissions::MANAGE_MESSAGES)
    ///     .color(Color::GREEN)
    ///     .hoist(true)
    ///     .reason("New helper team")
    ///     .await?;
    /// # let _ = role;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Create Guild Role".
    fn create_role(self, via: &impl AsHttp, name: impl Into<String>) -> CreateRole;

    /// Changes the role `role`: set what changes (name, permissions,
    /// color, ...) and an audit log reason on the returned [`EditRole`],
    /// then await it for the role as it is afterwards. Needs the Manage
    /// Roles permission; the bot can only edit roles below its own highest
    /// role and grant permissions it has itself. To move the role, use
    /// [`set_role_position`](Self::set_role_position).
    ///
    /// With the client's permission preflight on, a bot known to lack the
    /// permission or to rank too low gets a `MissingPermissions` user
    /// error and nothing is sent.
    ///
    /// Low-level equivalent: [`Api::update_guild_role`](rda_http::client::Api::update_guild_role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, helper: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .edit_role(&ctx, helper)
    ///     .name("Moderator")
    ///     .mentionable(true)
    ///     .reason("Helpers became moderators")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild Role".
    fn edit_role(self, via: &impl AsHttp, role: impl Into<RoleId>) -> EditRole;

    /// Deletes the role `role`; its members lose it. Needs the Manage
    /// Roles permission, and the role must be below the bot's highest
    /// role. `@everyone` and roles managed by an integration cannot be
    /// deleted. Set an audit log reason on the returned [`DeleteRole`],
    /// then await it.
    ///
    /// With the client's permission preflight on, a bot known to lack the
    /// permission or to rank too low gets a `MissingPermissions` user
    /// error and nothing is sent.
    ///
    /// Low-level equivalent: [`Api::delete_guild_role`](rda_http::client::Api::delete_guild_role).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, old: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.delete_role(&ctx, old).reason("No longer used").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Delete Guild Role".
    fn delete_role(self, via: &impl AsHttp, role: impl Into<RoleId>) -> DeleteRole;

    /// Fetches the guild's custom emojis. Each emoji's
    /// [`user`](Emoji::user), who uploaded it, is filled in only when the
    /// bot has the Create Expressions or Manage Expressions permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_emojis`](rda_http::client::Api::list_guild_emojis).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not
    /// in the guild.
    // discord: developers/resources/emoji.mdx, "List Guild Emojis".
    fn fetch_emojis(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Emoji>>>;

    /// Uploads `image`, the bytes of a PNG, JPEG, GIF, WebP or AVIF file
    /// of at most 256 KiB (128x128 pixels shows best; a GIF makes an
    /// animated emoji), as a custom emoji named `name` (2 to 32
    /// characters, the text between the colons in `:name:`). Limit it to
    /// some roles and set an audit log reason on the returned
    /// [`CreateEmoji`], then await it for the emoji. Needs the Create
    /// Expressions permission.
    ///
    /// The image's type is read from its first bytes, so the file name
    /// does not matter. Emoji routes have a per-guild rate limit of their
    /// own, stricter than the usual one.
    ///
    /// Low-level equivalent: [`Api::create_guild_emoji`](rda_http::client::Api::create_guild_emoji).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let image = std::fs::read("assets/party.png")?;
    /// let emoji = ctx
    ///     .guild_id()?
    ///     .create_emoji(&ctx, "party", image)
    ///     .reason("Event emoji")
    ///     .await?;
    /// ctx.reply(format!("Added <:{}:{}>", emoji.name, emoji.id)).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/emoji.mdx, "Create Guild Emoji"
    // (CREATE_GUILD_EXPRESSIONS, 256 KiB, X-Audit-Log-Reason) and "Emoji
    // Object" (a per-guild rate limit for emoji routes).
    fn create_emoji(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        image: impl Into<Vec<u8>>,
    ) -> CreateEmoji;

    /// Uploads `file` as a sticker named `name` (2 to 30 characters). The
    /// file is a PNG, APNG or GIF of at most 512 KiB, 320x320 pixels and 5
    /// seconds; verified and partnered servers can also upload Lottie JSON
    /// files. Add a description and an audit log reason on the returned
    /// [`CreateSticker`], then await it for the sticker. Needs the Create
    /// Expressions permission.
    ///
    /// `tags` is what Discord suggests the sticker for while someone
    /// types: the name of a Unicode emoji, such as `wave`.
    ///
    /// Low-level equivalent: [`Api::create_guild_sticker`](rda_http::client::Api::create_guild_sticker).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let file = std::fs::read("assets/hello.png")?;
    /// let sticker = ctx
    ///     .guild_id()?
    ///     .create_sticker(&ctx, "hello", "wave", file)
    ///     .description("A waving crab")
    ///     .await?;
    /// ctx.reply(format!("Added the sticker {}", sticker.name)).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/sticker.mdx, "Create Guild Sticker".
    fn create_sticker(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        tags: impl Into<String>,
        file: impl Into<Vec<u8>>,
    ) -> CreateSticker
    where
        Self: Sized + Into<GuildId>,
    {
        CreateSticker::new(
            via.as_http().clone(),
            self.into(),
            name.into(),
            tags.into(),
            file.into(),
        )
    }

    /// Changes the custom emoji `emoji`: rename it or change which roles
    /// can use it on the returned [`EditEmoji`], with an audit log reason,
    /// then await it for the emoji as it is afterwards. The image cannot
    /// be changed. Needs the Manage Expressions permission, or Create
    /// Expressions for an emoji the bot uploaded itself.
    ///
    /// Low-level equivalent: [`Api::update_guild_emoji`](rda_http::client::Api::update_guild_emoji).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, emoji: rda::model::id::EmojiId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.edit_emoji(&ctx, emoji).name("celebrate").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/emoji.mdx, "Modify Guild Emoji".
    fn edit_emoji(self, via: &impl AsHttp, emoji: EmojiId) -> EditEmoji;

    /// Deletes the custom emoji `emoji`. Needs the Manage Expressions
    /// permission, or Create Expressions for an emoji the bot uploaded
    /// itself. Set an audit log reason on the returned [`DeleteEmoji`],
    /// then await it.
    ///
    /// Low-level equivalent: [`Api::delete_guild_emoji`](rda_http::client::Api::delete_guild_emoji).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, emoji: rda::model::id::EmojiId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.delete_emoji(&ctx, emoji).reason("Event over").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/emoji.mdx, "Delete Guild Emoji".
    fn delete_emoji(self, via: &impl AsHttp, emoji: EmojiId) -> DeleteEmoji;

    /// The guild's bans, in ascending order of the banned user's ID, as a
    /// lazy [`GuildBans`] pager: start it [`after`](GuildBans::after) a
    /// user, bound it with [`limit`](GuildBans::limit), then read it with
    /// `next` or `collect`. Pages hold up to 1000 bans. Needs the Ban
    /// Members permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_bans`](rda_http::client::Api::list_guild_bans).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let mut bans = ctx.guild_id()?.bans(&ctx);
    /// while let Some(ban) = bans.next().await {
    ///     let ban = ban?;
    ///     println!("{}: {:?}", ban.user.username, ban.reason);
    /// }
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Get Guild Bans".
    fn bans(self, via: &impl AsHttp) -> GuildBans;

    /// Fetches the guild's invites, with their uses and creators. Needs
    /// the Manage Guild permission; with only View Audit Log, Discord
    /// leaves out the invites' metadata (uses, limits, creation time).
    ///
    /// Low-level equivalent: [`Api::list_guild_invites`](rda_http::client::Api::list_guild_invites).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example for missing
    /// permissions.
    // discord: developers/resources/guild.mdx, "Get Guild Invites"
    // (MANAGE_GUILD or VIEW_AUDIT_LOG; metadata with MANAGE_GUILD).
    fn fetch_invites(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Invite>>>;

    /// Deletes the invite `invite`, given as its code (`abc`) or link
    /// (`https://discord.gg/abc`), so it no longer works. Set an audit log
    /// reason on the returned [`DeleteInvite`], then await it for the
    /// deleted invite. Needs the Manage Guild permission, or Manage
    /// Channels in the invite's channel.
    ///
    /// The invite is identified by its code alone: Discord does not check
    /// that it belongs to this guild.
    ///
    /// Low-level equivalent: [`Api::delete_invite`](rda_http::client::Api::delete_invite).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .delete_invite(&ctx, "https://discord.gg/abc")
    ///     .reason("Leaked invite")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/invite.mdx, "Delete Invite".
    fn delete_invite(self, via: &impl AsHttp, invite: impl Into<String>) -> DeleteInvite;

    /// Fetches the webhooks of all the guild's channels. Needs the Manage
    /// Webhooks permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_webhooks`](rda_http::client::Api::list_guild_webhooks).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the client's permission
    /// preflight knows the bot lacks Manage Webhooks; otherwise when
    /// Discord rejects the request.
    // discord: developers/resources/webhook.mdx, "Get Guild Webhooks".
    fn fetch_webhooks(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Webhook>>>;

    /// The guild's scheduled events. Ask for each event's subscriber count
    /// with [`with_user_count`](FetchScheduledEvents::with_user_count) on
    /// the returned [`FetchScheduledEvents`], then await it.
    ///
    /// Low-level equivalent: [`Api::list_guild_scheduled_events`](rda_http::client::Api::list_guild_scheduled_events).
    // discord: developers/resources/guild-scheduled-event.mdx, "List
    // Scheduled Events for Guild".
    fn fetch_scheduled_events(self, via: &impl AsHttp) -> FetchScheduledEvents;

    /// The scheduled event `event`. Ask for its subscriber count with
    /// [`with_user_count`](FetchScheduledEvent::with_user_count) on the
    /// returned [`FetchScheduledEvent`], then await it.
    ///
    /// Low-level equivalent: [`Api::get_guild_scheduled_event`](rda_http::client::Api::get_guild_scheduled_event).
    // discord: developers/resources/guild-scheduled-event.mdx, "Get Guild
    // Scheduled Event".
    fn fetch_scheduled_event(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> FetchScheduledEvent;

    /// Schedules an event named `name` (1 to 100 characters) starting at
    /// `start`, in a stage or voice channel or at an
    /// [external](EventLocation::External) place. Set an end time,
    /// description, cover image, recurrence and audit log reason on the
    /// returned [`CreateScheduledEvent`], then await it for the event.
    ///
    /// An external event needs an [`end_time`](CreateScheduledEvent::end_time).
    /// Creating the event needs Create Events, plus Manage Channels, Mute
    /// Members and Move Members in a stage channel, or View Channel and
    /// Connect in a voice channel; with the permission preflight on, these
    /// are checked first. A guild can have at most 100 events that are
    /// scheduled or active.
    ///
    /// Low-level equivalent: [`Api::create_guild_scheduled_event`](rda_http::client::Api::create_guild_scheduled_event).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, start: rda::model::timestamp::Timestamp,
    /// # end: rda::model::timestamp::Timestamp) -> rda::Result {
    /// use rda::ext::EventLocation;
    /// use rda::prelude::*;
    ///
    /// let event = ctx
    ///     .guild_id()?
    ///     .create_scheduled_event(&ctx, "Meetup", start, EventLocation::external("Town hall"))
    ///     .end_time(end)
    ///     .description("Snacks provided")
    ///     .await?;
    /// # let _ = event;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild-scheduled-event.mdx, "Create
    // Guild Scheduled Event" (100 SCHEDULED or ACTIVE events,
    // X-Audit-Log-Reason) and "Guild Scheduled Event Permissions
    // Requirements".
    fn create_scheduled_event(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        start: Timestamp,
        location: EventLocation,
    ) -> CreateScheduledEvent;

    /// Changes the scheduled event `event`: its name, description, times,
    /// location or cover image, or its status. Set the changes and an
    /// audit log reason on the returned [`EditScheduledEvent`], then await
    /// it for the event as it is afterwards.
    ///
    /// The status moves one way: a scheduled event can be
    /// [started](EditScheduledEvent::start) or
    /// [canceled](EditScheduledEvent::cancel), an active one
    /// [completed](EditScheduledEvent::complete); a completed or canceled
    /// event cannot change status again. Discord also changes it by
    /// itself: an external event starts and ends at its planned times, a
    /// channel event ends some minutes after everyone left the channel,
    /// and an event that never started is canceled some hours after its
    /// start time.
    ///
    /// Needs Manage Events, or Create Events for an event the bot
    /// created, plus the channel permissions of
    /// [`create_scheduled_event`](Self::create_scheduled_event) for an
    /// event in a channel. The preflight checks these for an event the
    /// cache has; it counts Create Events as enough unless the cache knows
    /// that someone else created the event.
    ///
    /// Low-level equivalent: [`Api::update_guild_scheduled_event`](rda_http::client::Api::update_guild_scheduled_event).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, event: rda::model::id::ScheduledEventId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.edit_scheduled_event(&ctx, event).start().await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild-scheduled-event.mdx, "Modify
    // Guild Scheduled Event", "Valid Guild Scheduled Event Status
    // Transitions" and "Guild Scheduled Event Status Update Automation".
    fn edit_scheduled_event(self, via: &impl AsHttp, event: ScheduledEventId)
    -> EditScheduledEvent;

    /// Deletes the scheduled event `event`. Needs Manage Events, or Create
    /// Events for an event the bot created, plus the channel permissions
    /// of [`create_scheduled_event`](Self::create_scheduled_event) for an
    /// event in a channel, preflighted like
    /// [`edit_scheduled_event`](Self::edit_scheduled_event).
    ///
    /// Low-level equivalent: [`Api::delete_guild_scheduled_event`](rda_http::client::Api::delete_guild_scheduled_event).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks these permissions; otherwise when Discord rejects the
    /// request, for example for an unknown event.
    // discord: developers/resources/guild-scheduled-event.mdx, "Delete
    // Guild Scheduled Event".
    fn delete_scheduled_event(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> BoxFuture<'static, Result>;

    /// The users subscribed to the scheduled event `event`, in ascending
    /// order of user ID, as a lazy [`ScheduledEventUsers`] pager: add
    /// their member objects with
    /// [`with_member`](ScheduledEventUsers::with_member), bound it with
    /// [`limit`](ScheduledEventUsers::limit), then read it with `next` or
    /// `collect`. Pages hold up to 100 users.
    ///
    /// Low-level equivalent: [`Api::list_guild_scheduled_event_users`](rda_http::client::Api::list_guild_scheduled_event_users).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, event: rda::model::id::ScheduledEventId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let users = ctx.guild_id()?.scheduled_event_users(&ctx, event).collect().await?;
    /// ctx.reply(format!("{} people are interested", users.len())).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild-scheduled-event.mdx, "Get Guild
    // Scheduled Event Users".
    fn scheduled_event_users(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> ScheduledEventUsers;

    /// Fetches the guild's auto moderation rules. Needs the Manage Guild
    /// permission.
    ///
    /// Low-level equivalent: [`Api::list_auto_moderation_rules`](rda_http::client::Api::list_auto_moderation_rules).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the client's permission
    /// preflight knows the bot lacks Manage Guild; otherwise when Discord
    /// rejects the request.
    // discord: developers/resources/auto-moderation.mdx, "List Auto
    // Moderation Rules for Guild" (MANAGE_GUILD).
    fn fetch_automod_rules(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<Vec<AutoModerationRule>>>;

    /// Fetches the auto moderation rule `rule`. Needs the Manage Guild
    /// permission.
    ///
    /// Low-level equivalent: [`Api::get_auto_moderation_rule`](rda_http::client::Api::get_auto_moderation_rule).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the client's permission
    /// preflight knows the bot lacks Manage Guild; otherwise when Discord
    /// rejects the request, for example for an unknown rule.
    // discord: developers/resources/auto-moderation.mdx, "Get Auto
    // Moderation Rule" (MANAGE_GUILD).
    fn fetch_automod_rule(
        self,
        via: &impl AsHttp,
        rule: AutoModerationRuleId,
    ) -> BoxFuture<'static, Result<AutoModerationRule>>;

    /// Creates an auto moderation rule named `name` (1 to 100 characters)
    /// that checks messages for `trigger`: keywords, spam, Discord's
    /// preset word lists or mention spam. Add 1 to 5
    /// [actions](CreateAutoModRule::action), turn it
    /// [on](CreateAutoModRule::enabled) (Discord creates rules disabled),
    /// exempt roles and channels and set an audit log reason on the
    /// returned [`CreateAutoModRule`], then await it for the rule.
    ///
    /// Needs the Manage Guild permission, and Timeout Members for a
    /// [timeout](super::AutoModAction::Timeout) action; with the permission
    /// preflight on, they are checked first. A guild can have up to 6
    /// keyword rules and one rule of each other kind.
    ///
    /// Low-level equivalent: [`Api::create_auto_moderation_rule`](rda_http::client::Api::create_auto_moderation_rule).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, log: rda::model::id::ChannelId) -> rda::Result {
    /// use std::time::Duration;
    ///
    /// use rda::ext::{AutoModAction, AutoModTrigger};
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .create_automod_rule(&ctx, "No invites", AutoModTrigger::keywords(["discord.gg/*"]))
    ///     .action(AutoModAction::block_with("Invites are not allowed here."))
    ///     .action(AutoModAction::alert(log))
    ///     .action(AutoModAction::timeout(Duration::from_secs(600)))
    ///     .enabled(true)
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/auto-moderation.mdx, "Create Auto
    // Moderation Rule" (MANAGE_GUILD, X-Audit-Log-Reason) and "Trigger
    // Types" (rules per guild).
    fn create_automod_rule(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        trigger: AutoModTrigger,
    ) -> CreateAutoModRule;

    /// Changes the auto moderation rule `rule`: its name, trigger
    /// settings, actions, exempt roles and channels, or whether it is on.
    /// Set the changes and an audit log reason on the returned
    /// [`EditAutoModRule`], then await it for the rule as it is
    /// afterwards. The kind of trigger cannot change. Needs the Manage
    /// Guild permission (checked by the preflight).
    ///
    /// Low-level equivalent: [`Api::update_auto_moderation_rule`](rda_http::client::Api::update_auto_moderation_rule).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, rule: rda::model::id::AutoModerationRuleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.edit_automod_rule(&ctx, rule).enabled(false).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/auto-moderation.mdx, "Modify Auto
    // Moderation Rule".
    fn edit_automod_rule(self, via: &impl AsHttp, rule: AutoModerationRuleId) -> EditAutoModRule;

    /// Deletes the auto moderation rule `rule`. Set an audit log reason on
    /// the returned [`DeleteAutoModRule`], then await it. Needs the Manage
    /// Guild permission (checked by the preflight).
    ///
    /// Low-level equivalent: [`Api::delete_auto_moderation_rule`](rda_http::client::Api::delete_auto_moderation_rule).
    // discord: developers/resources/auto-moderation.mdx, "Delete Auto
    // Moderation Rule".
    fn delete_automod_rule(
        self,
        via: &impl AsHttp,
        rule: AutoModerationRuleId,
    ) -> DeleteAutoModRule;

    /// Fetches the guild's soundboard sounds. Each sound's
    /// [`user`](SoundboardSound::user), who uploaded it, is filled in only
    /// when the bot has the Create Expressions or Manage Expressions
    /// permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_soundboard_sounds`](rda_http::client::Api::list_guild_soundboard_sounds).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example when the bot is not
    /// in the guild.
    // discord: developers/resources/soundboard.mdx, "List Guild Soundboard
    // Sounds".
    fn fetch_soundboard_sounds(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<Vec<SoundboardSound>>>;

    /// Fetches the guild soundboard sound `sound`.
    ///
    /// Low-level equivalent: [`Api::get_guild_soundboard_sound`](rda_http::client::Api::get_guild_soundboard_sound).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example for an unknown sound.
    // discord: developers/resources/soundboard.mdx, "Get Guild Soundboard
    // Sound".
    fn fetch_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> BoxFuture<'static, Result<SoundboardSound>>;

    /// Uploads `sound`, the bytes of an MP3 or Ogg file of at most 512 KiB
    /// and 5.2 seconds, as a soundboard sound named `name` (2 to 32
    /// characters). Set its volume, an emoji and an audit log reason on
    /// the returned [`CreateSoundboardSound`], then await it for the
    /// sound. Needs the Create Expressions permission (checked by the
    /// preflight).
    ///
    /// The file type is read from its first bytes; the length is checked
    /// by Discord.
    ///
    /// Low-level equivalent: [`Api::create_guild_soundboard_sound`](rda_http::client::Api::create_guild_soundboard_sound).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let file = std::fs::read("assets/fanfare.mp3")?;
    /// let sound = ctx
    ///     .guild_id()?
    ///     .create_soundboard_sound(&ctx, "fanfare", file)
    ///     .volume(0.8)
    ///     .emoji("🎺")
    ///     .await?;
    /// # let _ = sound;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/soundboard.mdx, "Create Guild
    // Soundboard Sound" (CREATE_GUILD_EXPRESSIONS, 512kb, 5.2 seconds,
    // X-Audit-Log-Reason).
    fn create_soundboard_sound(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        sound: impl Into<Vec<u8>>,
    ) -> CreateSoundboardSound;

    /// Changes the soundboard sound `sound`: its name, volume or emoji.
    /// Set the changes and an audit log reason on the returned
    /// [`EditSoundboardSound`], then await it for the sound as it is
    /// afterwards. Needs the Manage Expressions permission, or Create
    /// Expressions for a sound the bot uploaded itself. The preflight
    /// counts Create Expressions as enough unless the cached sound shows
    /// that someone else uploaded it.
    ///
    /// Low-level equivalent: [`Api::update_guild_soundboard_sound`](rda_http::client::Api::update_guild_soundboard_sound).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, sound: rda::model::id::SoundboardSoundId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?.edit_soundboard_sound(&ctx, sound).volume(0.5).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/soundboard.mdx, "Modify Guild
    // Soundboard Sound".
    fn edit_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> EditSoundboardSound;

    /// Deletes the soundboard sound `sound`. Set an audit log reason on
    /// the returned [`DeleteSoundboardSound`], then await it. Needs the
    /// Manage Expressions permission, or Create Expressions for a sound
    /// the bot uploaded itself, preflighted like
    /// [`edit_soundboard_sound`](Self::edit_soundboard_sound).
    ///
    /// Low-level equivalent: [`Api::delete_guild_soundboard_sound`](rda_http::client::Api::delete_guild_soundboard_sound).
    // discord: developers/resources/soundboard.mdx, "Delete Guild
    // Soundboard Sound".
    fn delete_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> DeleteSoundboardSound;

    /// Fetches the guild's onboarding: its prompts, default channels,
    /// mode and whether it is on.
    ///
    /// Low-level equivalent: [`Api::get_guild_onboarding`](rda_http::client::Api::get_guild_onboarding).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Onboarding".
    fn fetch_onboarding(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<rda_model::guild::GuildOnboarding>>;

    /// Changes the guild's onboarding: turn it on or off, set its mode,
    /// default channels and prompts on the returned [`EditOnboarding`],
    /// then await it for the onboarding as it is afterwards. Prompts are
    /// replaced as a whole: fetch them first and pass the ones to keep
    /// through [`PromptDraft::from`]. Needs the Manage Guild and Manage
    /// Roles permissions (checked by the preflight).
    ///
    /// Low-level equivalent: [`Api::update_guild_onboarding`](rda_http::client::Api::update_guild_onboarding).
    ///
    /// # Examples
    ///
    /// Adding a prompt and keeping the existing ones:
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, gaming: rda::model::id::ChannelId,
    /// # gamer: rda::model::id::RoleId) -> rda::Result {
    /// use rda::ext::{PromptDraft, PromptOptionDraft};
    /// use rda::prelude::*;
    ///
    /// let guild = ctx.guild_id()?;
    /// let current = guild.fetch_onboarding(&ctx).await?;
    /// let mut prompts: Vec<PromptDraft> = current.prompts.iter().map(PromptDraft::from).collect();
    /// prompts.push(
    ///     PromptDraft::new("What do you play?").option(
    ///         PromptOptionDraft::new("Games").emoji("🎮").channels([gaming]).roles([gamer]),
    ///     ),
    /// );
    /// guild.edit_onboarding(&ctx).prompts(prompts).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// [`PromptDraft::from`]: super::PromptDraft::from
    // discord: developers/resources/guild.mdx, "Modify Guild Onboarding".
    fn edit_onboarding(self, via: &impl AsHttp) -> EditOnboarding;

    /// Fetches the guild's welcome screen. When it is off, this needs the
    /// Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::get_guild_welcome_screen`](rda_http::client::Api::get_guild_welcome_screen).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Welcome Screen".
    fn fetch_welcome_screen(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<GuildWelcomeScreen>>;

    /// Changes the guild's welcome screen, shown to new members of a
    /// Community guild: turn it on or off, set its description and up to
    /// 5 [channels](super::WelcomeChannel) on the returned [`EditWelcomeScreen`],
    /// then await it for the welcome screen as it is afterwards. Needs the
    /// Manage Guild permission (checked by the preflight).
    ///
    /// Low-level equivalent: [`Api::update_guild_welcome_screen`](rda_http::client::Api::update_guild_welcome_screen).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, rules: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::ext::WelcomeChannel;
    /// use rda::prelude::*;
    ///
    /// ctx.guild_id()?
    ///     .edit_welcome_screen(&ctx)
    ///     .enabled(true)
    ///     .description("A place for Rust bots")
    ///     .channels([WelcomeChannel::new(rules, "Read the rules").emoji("📜")])
    ///     .await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild Welcome
    // Screen".
    fn edit_welcome_screen(self, via: &impl AsHttp) -> EditWelcomeScreen;

    /// Fetches requests to join the guild, those waiting for a decision
    /// unless you choose another
    /// [`status`](FetchJoinRequests::status). Await the returned
    /// [`FetchJoinRequests`] for a page of them.
    ///
    /// Guilds have such requests when people must apply to join. Discord
    /// does not document which permission the bot needs.
    ///
    /// Low-level equivalent: [`Api::list_guild_join_requests`](rda_http::client::Api::list_guild_join_requests).
    // discord: discord-api-spec openapi.json, `get_guild_join_requests`.
    fn fetch_join_requests(self, via: &impl AsHttp) -> FetchJoinRequests
    where
        Self: Sized + Into<GuildId>,
    {
        FetchJoinRequests::new(via.as_http().clone(), self.into())
    }

    /// Approves the join request `request`, which lets the applicant in.
    ///
    /// Low-level equivalent: [`Api::update_guild_join_request`](rda_http::client::Api::update_guild_join_request).
    ///
    /// # Errors
    ///
    /// When Discord rejects it.
    // discord: discord-api-spec openapi.json, `action_guild_join_request`.
    fn approve_join_request(
        self,
        via: &impl AsHttp,
        request: JoinRequestId,
    ) -> BoxFuture<'static, Result<GuildJoinRequest>>
    where
        Self: Sized + Into<GuildId>,
    {
        join_requests::approve(via.as_http().clone(), self.into(), request)
    }

    /// Rejects the join request `request`. Say why on the returned
    /// [`RejectJoinRequest`], then await it.
    ///
    /// Low-level equivalent: [`Api::update_guild_join_request`](rda_http::client::Api::update_guild_join_request).
    // discord: discord-api-spec openapi.json, `action_guild_join_request`.
    fn reject_join_request(self, via: &impl AsHttp, request: JoinRequestId) -> RejectJoinRequest
    where
        Self: Sized + Into<GuildId>,
    {
        RejectJoinRequest::new(via.as_http().clone(), self.into(), request)
    }

    /// Moves or cancels one occurrence of a recurring event and leaves the
    /// others as they are. Name the occurrence by the time it would start,
    /// or by the exception an earlier change returned; then set what
    /// changes on the returned [`EditOccurrence`] and await it.
    ///
    /// Low-level equivalents: [`Api::create_guild_scheduled_event_exception`](rda_http::client::Api::create_guild_scheduled_event_exception)
    /// and [`Api::update_guild_scheduled_event_exception`](rda_http::client::Api::update_guild_scheduled_event_exception).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, event: rda::model::id::ScheduledEventId, next: rda::model::timestamp::Timestamp) -> rda::Result {
    /// use rda::ext::GuildIdExt as _;
    ///
    /// let guild = ctx.guild_id()?;
    /// let change = guild.edit_event_occurrence(&ctx, event, next).cancel().await?;
    /// // It takes place after all.
    /// guild.edit_event_occurrence(&ctx, event, &change).canceled(false).await?;
    /// # Ok(()) }
    /// ```
    // discord: discord-api-spec openapi.json,
    // `create_guild_scheduled_event_exception`.
    fn edit_event_occurrence(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
        occurrence: impl Into<Occurrence>,
    ) -> EditOccurrence
    where
        Self: Sized + Into<GuildId>,
    {
        EditOccurrence::new(via.as_http().clone(), self.into(), event, occurrence.into())
    }

    /// Undoes every change to one occurrence of a recurring event.
    /// `exception` is the ID an earlier change returned as
    /// `event_exception_id`.
    ///
    /// Low-level equivalent: [`Api::delete_guild_scheduled_event_exception`](rda_http::client::Api::delete_guild_scheduled_event_exception).
    ///
    /// # Errors
    ///
    /// When Discord rejects it.
    // discord: discord-api-spec openapi.json,
    // `delete_guild_scheduled_event_exception`.
    fn restore_event_occurrence(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
        exception: ScheduledEventExceptionId,
    ) -> BoxFuture<'static, Result>
    where
        Self: Sized + Into<GuildId>,
    {
        occurrences::restore(via.as_http().clone(), self.into(), event, exception)
    }

    /// Counts the members of each role, without `@everyone`. It needs no
    /// permission and no intent.
    ///
    /// Low-level equivalent: [`Api::get_guild_role_member_counts`](rda_http::client::Api::get_guild_role_member_counts).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Role Member Counts".
    fn fetch_role_member_counts(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<std::collections::HashMap<RoleId, u64>>>
    where
        Self: Sized + Into<GuildId>,
    {
        guild_info::role_member_counts(via.as_http().clone(), self.into())
    }

    /// Fetches the guild's vanity invite (`discord.gg/your-name`) and how
    /// often it was used; its code is `None` when the guild has not set
    /// one. Only for guilds with the feature. Needs the Manage Guild
    /// permission.
    ///
    /// Low-level equivalent: [`Api::get_guild_vanity_url`](rda_http::client::Api::get_guild_vanity_url).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Guild; otherwise when Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Vanity URL".
    fn fetch_vanity_url(self, via: &impl AsHttp) -> BoxFuture<'static, Result<VanityUrl>>
    where
        Self: Sized + Into<GuildId>,
    {
        guild_info::vanity_url(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Fetches whether the guild has a widget for websites and the channel
    /// it invites to. Needs the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::get_guild_widget_settings`](rda_http::client::Api::get_guild_widget_settings).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Guild; otherwise when Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Widget Settings".
    fn fetch_widget(self, via: &impl AsHttp) -> BoxFuture<'static, Result<WidgetSettings>>
    where
        Self: Sized + Into<GuildId>,
    {
        guild_info::widget(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Changes the guild's widget. Set what changes on the returned
    /// [`EditWidget`], then await it. Needs the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::update_guild_widget_settings`](rda_http::client::Api::update_guild_widget_settings).
    // discord: developers/resources/guild.mdx, "Modify Guild Widget".
    fn edit_widget(self, via: &impl AsHttp) -> EditWidget
    where
        Self: Sized + Into<GuildId>,
    {
        EditWidget::new(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Fetches the guild's integrations, such as its bots; Discord returns
    /// at most 50. Needs the Manage Guild permission.
    ///
    /// Low-level equivalent: [`Api::list_guild_integrations`](rda_http::client::Api::list_guild_integrations).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Guild; otherwise when Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Integrations".
    fn fetch_integrations(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Integration>>>
    where
        Self: Sized + Into<GuildId>,
    {
        guild_info::integrations(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Removes an integration from the guild. **This also deletes its
    /// webhooks and kicks its bot.** Set an audit log reason on the
    /// returned [`DeleteIntegration`], then await it. Needs the Manage
    /// Guild permission.
    ///
    /// Low-level equivalent: [`Api::delete_guild_integration`](rda_http::client::Api::delete_guild_integration).
    // discord: developers/resources/guild.mdx, "Delete Guild Integration".
    fn delete_integration(self, via: &impl AsHttp, integration: IntegrationId) -> DeleteIntegration
    where
        Self: Sized + Into<GuildId>,
    {
        DeleteIntegration::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            integration,
        )
    }

    /// Pauses invites, direct messages between members, or both, during a
    /// raid; or ends a pause early. What you do not name stays as it is.
    /// Choose on the returned
    /// [`EditIncidentActions`], then await it. Needs the Manage Guild
    /// permission.
    ///
    /// [`Guild::invites_paused`](rda_model::guild::Guild::invites_paused) and
    /// [`Guild::dms_paused`](rda_model::guild::Guild::dms_paused) tell what is
    /// paused now.
    ///
    /// Low-level equivalent: [`Api::update_guild_incident_actions`](rda_http::client::Api::update_guild_incident_actions).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let guild = ctx.guild_id()?;
    /// guild
    ///     .edit_incident_actions(&ctx)
    ///     .pause_invites(hours(1))
    ///     .pause_dms(hours(1))
    ///     .await?;
    /// // The raid is over:
    /// guild.edit_incident_actions(&ctx).resume_invites().resume_dms().await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Modify Guild Incident
    // Actions" (MANAGE_GUILD).
    fn edit_incident_actions(self, via: &impl AsHttp) -> EditIncidentActions
    where
        Self: Sized + Into<GuildId>,
    {
        EditIncidentActions::new(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Makes `user` a speaker on the stage they are in (`true`), or moves
    /// them back to the audience (`false`). A person made a speaker is
    /// invited and still has to accept; a bot speaks at once. Needs the Mute
    /// Members permission in the stage channel.
    ///
    /// Low-level equivalent: [`Api::update_voice_state`](rda_http::client::Api::update_voice_state).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example because the user is in
    /// no stage channel or the bot lacks Mute Members there.
    // discord: developers/resources/voice.mdx, "Modify User Voice State".
    fn set_stage_speaker(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        speaker: bool,
    ) -> BoxFuture<'static, Result>
    where
        Self: Sized + Into<GuildId>,
    {
        let user = user.into();
        stage::set_speaker(via.as_http().clone(), self.into(), user, speaker)
    }

    /// Makes the bot a speaker on the stage it is in (`true`), or moves it
    /// back to the audience (`false`). A bot that joins a stage is in the
    /// audience and cannot be heard until then. Becoming a speaker needs the
    /// Mute Members permission in the stage channel; without it, use
    /// [`request_to_speak`](Self::request_to_speak).
    ///
    /// Low-level equivalent: [`Api::update_my_voice_state`](rda_http::client::Api::update_my_voice_state).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example because the bot is in
    /// no stage channel or lacks Mute Members there.
    // discord: developers/resources/voice.mdx, "Modify Current User Voice
    // State".
    fn set_my_stage_speaker(self, via: &impl AsHttp, speaker: bool) -> BoxFuture<'static, Result>
    where
        Self: Sized + Into<GuildId>,
    {
        stage::set_my_speaker(via.as_http().clone(), self.into(), speaker)
    }

    /// Raises the bot's hand on the stage it is in, so that a moderator can
    /// let it speak (`true`), or lowers it again (`false`). Raising it needs
    /// the Request to Speak permission in the stage channel.
    ///
    /// Low-level equivalent: [`Api::update_my_voice_state`](rda_http::client::Api::update_my_voice_state).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example because the bot is in
    /// no stage channel or lacks Request to Speak there.
    // discord: developers/resources/voice.mdx, "Modify Current User Voice
    // State".
    fn request_to_speak(self, via: &impl AsHttp, request: bool) -> BoxFuture<'static, Result>
    where
        Self: Sized + Into<GuildId>,
    {
        stage::request_to_speak(via.as_http().clone(), self.into(), request)
    }

    /// Fetches what everybody can see of the guild: its name, images,
    /// emojis, stickers and approximate member counts. The bot need not be
    /// in the guild if it is listed in Server Discovery.
    ///
    /// Low-level equivalent: [`Api::get_guild_preview`](rda_http::client::Api::get_guild_preview).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example because the guild is
    /// neither one of the bot's nor discoverable.
    // discord: developers/resources/guild.mdx, "Get Guild Preview".
    fn fetch_preview(self, via: &impl AsHttp) -> BoxFuture<'static, Result<GuildPreview>>
    where
        Self: Sized + Into<GuildId>,
    {
        guild_info::preview(via.as_http().clone(), self.into())
    }

    /// Fetches the voice regions the guild can choose for a voice channel
    /// (`rtc_region`), including those only it has.
    ///
    /// Low-level equivalent: [`Api::list_guild_voice_regions`](rda_http::client::Api::list_guild_voice_regions).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request.
    // discord: developers/resources/guild.mdx, "Get Guild Voice Regions".
    fn fetch_voice_regions(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<VoiceRegion>>>
    where
        Self: Sized + Into<GuildId>,
    {
        guild_info::voice_regions(via.as_http().clone(), self.into())
    }
}

impl GuildIdExt for GuildId {
    fn bulk_ban(self, via: &impl AsHttp, users: impl IntoIterator<Item = UserId>) -> BulkBan {
        let mut seen = std::collections::HashSet::new();
        let users = users.into_iter().filter(|id| seen.insert(*id)).collect();
        BulkBan::new(via, self, users)
    }

    fn ban(self, via: &impl AsHttp, user: impl Into<UserId>) -> Ban {
        Ban::new(via, self, user.into())
    }

    fn unban(self, via: &impl AsHttp, user: impl Into<UserId>) -> Moderation {
        let user = user.into();
        Moderation::new(via, self, Act::Unban(user))
    }

    fn kick(self, via: &impl AsHttp, user: impl Into<UserId>) -> Moderation {
        let user = user.into();
        Moderation::new(via, self, Act::Kick(user))
    }

    fn timeout(self, via: &impl AsHttp, user: impl Into<UserId>, duration: Duration) -> Moderation {
        let user = user.into();
        Moderation::new(via, self, Act::Timeout(user, Some(duration)))
    }

    fn remove_timeout(self, via: &impl AsHttp, user: impl Into<UserId>) -> Moderation {
        let user = user.into();
        Moderation::new(via, self, Act::Timeout(user, None))
    }

    fn add_role(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        role: impl Into<RoleId>,
    ) -> Moderation {
        let (user, role) = (user.into(), role.into());
        Moderation::new(via, self, Act::AddRole(user, role))
    }

    fn remove_role(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        role: impl Into<RoleId>,
    ) -> Moderation {
        let (user, role) = (user.into(), role.into());
        Moderation::new(via, self, Act::RemoveRole(user, role))
    }

    fn set_nickname(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        nick: Option<&str>,
    ) -> Moderation {
        let user = user.into();
        let nick = nick.map(str::to_owned);
        let mut moderation = Moderation::new(via, self, Act::Nickname(user, None));
        // The bot's own nickname has its own endpoint and permission.
        moderation.act = if moderation.gate.is_current_user(user) {
            Act::MyNickname(nick)
        } else {
            Act::Nickname(user, nick)
        };
        moderation
    }

    fn set_my_nickname(self, via: &impl AsHttp, nick: Option<&str>) -> Moderation {
        Moderation::new(via, self, Act::MyNickname(nick.map(str::to_owned)))
    }

    fn fetch_active_threads(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Threads>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().list_guild_active_threads(self).await?) })
    }

    fn edit_member(self, via: &impl AsHttp, user: impl Into<UserId>) -> EditMember {
        let user = user.into();
        EditMember::new(via.as_http().clone(), Gate::of(via), self, user)
    }

    fn move_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        channel: impl Into<ChannelId>,
    ) -> EditMember {
        let (user, channel) = (user.into(), channel.into());
        self.edit_member(via, user).move_to(channel)
    }

    fn disconnect_member(self, via: &impl AsHttp, user: impl Into<UserId>) -> EditMember {
        let user = user.into();
        self.edit_member(via, user).disconnect()
    }

    fn server_mute(self, via: &impl AsHttp, user: impl Into<UserId>, mute: bool) -> EditMember {
        let user = user.into();
        self.edit_member(via, user).mute(mute)
    }

    fn server_deafen(self, via: &impl AsHttp, user: impl Into<UserId>, deafen: bool) -> EditMember {
        let user = user.into();
        self.edit_member(via, user).deafen(deafen)
    }

    fn set_roles(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        roles: impl IntoIterator<Item = RoleId>,
    ) -> EditMember {
        let user = user.into();
        self.edit_member(via, user).roles(roles)
    }

    fn add_roles(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
        roles: impl IntoIterator<Item = RoleId>,
    ) -> AddRoles {
        let user = user.into();
        AddRoles::new(via.as_http().clone(), Gate::of(via), self, user, roles)
    }

    // discord: developers/resources/user.mdx, "Leave Guild"
    fn leave(self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        Box::pin(async move {
            http.api().leave_guild(self).await?;
            Ok(())
        })
    }

    fn fetch_owner(self, via: &impl AsHttp) -> BoxFuture<'static, Result<GuildMember>> {
        let http = via.as_http().clone();
        Box::pin(async move {
            let owner = http.api().get_guild(self).await?.owner_id;
            Ok(http.api().get_guild_member(self, owner).await?)
        })
    }

    fn fetch_me(self, via: &impl AsHttp) -> BoxFuture<'static, Result<GuildMember>> {
        let http = via.as_http().clone();
        Box::pin(async move {
            let bot = http.api().get_my_user().await?.id;
            Ok(http.api().get_guild_member(self, bot).await?)
        })
    }

    fn prune(self, via: &impl AsHttp) -> Prune {
        Prune::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn search_members(self, via: &impl AsHttp, query: impl Into<String>) -> SearchMembers {
        SearchMembers::new(via.as_http().clone(), self, query.into())
    }

    fn audit_log(self, via: &impl AsHttp) -> AuditLog {
        AuditLog::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn set_role_position(
        self,
        via: &impl AsHttp,
        role: impl Into<RoleId>,
        placement: crate::helpers::positions::Placement<rda_model::id::marker::RoleMarker>,
    ) -> SetRolePosition {
        SetRolePosition::new(
            via.as_http().clone(),
            Gate::of(via),
            self,
            role.into(),
            placement,
        )
    }

    fn create_channel(self, via: &impl AsHttp, name: impl Into<String>) -> CreateChannel {
        CreateChannel::new(via.as_http().clone(), Gate::of(via), self, name.into())
    }

    fn create_role(self, via: &impl AsHttp, name: impl Into<String>) -> CreateRole {
        CreateRole::new(via.as_http().clone(), Gate::of(via), self, name.into())
    }

    fn edit_role(self, via: &impl AsHttp, role: impl Into<RoleId>) -> EditRole {
        EditRole::new(via.as_http().clone(), Gate::of(via), self, role.into())
    }

    fn delete_role(self, via: &impl AsHttp, role: impl Into<RoleId>) -> DeleteRole {
        DeleteRole::new(via.as_http().clone(), Gate::of(via), self, role.into())
    }

    fn fetch_emojis(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Emoji>>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().list_guild_emojis(self).await?) })
    }

    fn create_emoji(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        image: impl Into<Vec<u8>>,
    ) -> CreateEmoji {
        CreateEmoji::new(via.as_http().clone(), self, name.into(), image.into())
    }

    fn edit_emoji(self, via: &impl AsHttp, emoji: EmojiId) -> EditEmoji {
        EditEmoji::new(via.as_http().clone(), self, emoji)
    }

    fn delete_emoji(self, via: &impl AsHttp, emoji: EmojiId) -> DeleteEmoji {
        DeleteEmoji::new(via.as_http().clone(), self, emoji)
    }

    fn bans(self, via: &impl AsHttp) -> GuildBans {
        via.as_http().guild_bans(self)
    }

    fn fetch_invites(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Invite>>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().list_guild_invites(self).await?) })
    }

    fn delete_invite(self, via: &impl AsHttp, invite: impl Into<String>) -> DeleteInvite {
        DeleteInvite::new(via.as_http().clone(), invite.into())
    }

    fn fetch_webhooks(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Webhook>>> {
        let (http, gate) = (via.as_http().clone(), Gate::of(via));
        Box::pin(async move {
            // discord: developers/resources/webhook.mdx, "Get Guild
            // Webhooks" (MANAGE_WEBHOOKS).
            gate.guild(self, Permissions::MANAGE_WEBHOOKS)?;
            Ok(http.api().list_guild_webhooks(self).await?)
        })
    }

    fn fetch_scheduled_events(self, via: &impl AsHttp) -> FetchScheduledEvents {
        FetchScheduledEvents::new(via.as_http().clone(), self)
    }

    fn fetch_scheduled_event(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> FetchScheduledEvent {
        FetchScheduledEvent::new(via.as_http().clone(), self, event)
    }

    fn create_scheduled_event(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        start: Timestamp,
        location: EventLocation,
    ) -> CreateScheduledEvent {
        CreateScheduledEvent::new(
            via.as_http().clone(),
            Gate::of(via),
            self,
            name.into(),
            start,
            location,
        )
    }

    fn edit_scheduled_event(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> EditScheduledEvent {
        EditScheduledEvent::new(via.as_http().clone(), Gate::of(via), self, event)
    }

    fn delete_scheduled_event(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        let gate = Gate::of(via);
        Box::pin(async move {
            gate.edit_event(self, event)?;
            http.api().delete_guild_scheduled_event(self, event).await?;
            Ok(())
        })
    }

    fn scheduled_event_users(
        self,
        via: &impl AsHttp,
        event: ScheduledEventId,
    ) -> ScheduledEventUsers {
        via.as_http().scheduled_event_users(self, event)
    }

    fn fetch_automod_rules(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<Vec<AutoModerationRule>>> {
        let (http, gate) = (via.as_http().clone(), Gate::of(via));
        Box::pin(async move {
            gate.guild(self, Permissions::MANAGE_GUILD)?;
            Ok(http.api().list_auto_moderation_rules(self).await?)
        })
    }

    fn fetch_automod_rule(
        self,
        via: &impl AsHttp,
        rule: AutoModerationRuleId,
    ) -> BoxFuture<'static, Result<AutoModerationRule>> {
        let (http, gate) = (via.as_http().clone(), Gate::of(via));
        Box::pin(async move {
            gate.guild(self, Permissions::MANAGE_GUILD)?;
            Ok(http.api().get_auto_moderation_rule(self, rule).await?)
        })
    }

    fn create_automod_rule(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        trigger: AutoModTrigger,
    ) -> CreateAutoModRule {
        CreateAutoModRule::new(
            via.as_http().clone(),
            Gate::of(via),
            self,
            name.into(),
            trigger,
        )
    }

    fn edit_automod_rule(self, via: &impl AsHttp, rule: AutoModerationRuleId) -> EditAutoModRule {
        EditAutoModRule::new(via.as_http().clone(), Gate::of(via), self, rule)
    }

    fn delete_automod_rule(
        self,
        via: &impl AsHttp,
        rule: AutoModerationRuleId,
    ) -> DeleteAutoModRule {
        DeleteAutoModRule::new(via.as_http().clone(), Gate::of(via), self, rule)
    }

    fn fetch_soundboard_sounds(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<Vec<SoundboardSound>>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().list_guild_soundboard_sounds(self).await?.items) })
    }

    fn fetch_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> BoxFuture<'static, Result<SoundboardSound>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_guild_soundboard_sound(self, sound).await?) })
    }

    fn create_soundboard_sound(
        self,
        via: &impl AsHttp,
        name: impl Into<String>,
        sound: impl Into<Vec<u8>>,
    ) -> CreateSoundboardSound {
        CreateSoundboardSound::new(
            via.as_http().clone(),
            Gate::of(via),
            self,
            name.into(),
            sound.into(),
        )
    }

    fn edit_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> EditSoundboardSound {
        EditSoundboardSound::new(via.as_http().clone(), Gate::of(via), self, sound)
    }

    fn delete_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> DeleteSoundboardSound {
        DeleteSoundboardSound::new(via.as_http().clone(), Gate::of(via), self, sound)
    }

    fn fetch_onboarding(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<rda_model::guild::GuildOnboarding>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_guild_onboarding(self).await?) })
    }

    fn edit_onboarding(self, via: &impl AsHttp) -> EditOnboarding {
        EditOnboarding::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn fetch_welcome_screen(
        self,
        via: &impl AsHttp,
    ) -> BoxFuture<'static, Result<GuildWelcomeScreen>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_guild_welcome_screen(self).await?) })
    }

    fn edit_welcome_screen(self, via: &impl AsHttp) -> EditWelcomeScreen {
        EditWelcomeScreen::new(via.as_http().clone(), Gate::of(via), self)
    }
}
