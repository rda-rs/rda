//! The requests that ban, kick, time out and rename members.

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::api::{BanUserFromGuildRequest, BulkBanUsersFromGuildRequest};
use rda_http::client::Http;
use rda_model::id::{GuildId, RoleId, UserId};
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::{MemberAction, RoleAction};

use super::member_edit::EditMember;
use super::{AsHttp, Gate, whole_seconds};
use crate::error::{Error, Result};

// discord: developers/resources/guild.mdx, "Modify Guild Member":
// communication_disabled_until is at most 28 days in the future.
pub(super) const TIMEOUT_MAX: Duration = Duration::from_secs(28 * 24 * 60 * 60);

/// A ban from [`GuildIdExt::ban`]; await it to send.
#[must_use = "nobody is banned until it is awaited"]
pub struct Ban {
    http: Http,
    gate: Gate,
    guild: GuildId,
    user: UserId,
    delete_messages: Duration,
    reason: Option<String>,
}

impl Ban {
    pub(super) fn new(via: &impl AsHttp, guild: GuildId, user: UserId) -> Self {
        Self {
            http: via.as_http().clone(),
            gate: Gate::of(via),
            guild,
            user,
            delete_messages: Duration::ZERO,
            reason: None,
        }
    }

    /// Also deletes the messages the user sent in the last `period`, at
    /// most 7 days (whole seconds; the default deletes none).
    pub fn delete_messages(mut self, period: Duration) -> Self {
        self.delete_messages = period;
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for Ban {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ban")
            .field("guild", &self.guild)
            .field("user", &self.user)
            .field("delete_messages", &self.delete_messages)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for Ban {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the ban.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, when the message deletion
    /// period is longer than 7 days; a `MissingPermissions` user
    /// error when the preflight knows the bot cannot ban the user;
    /// otherwise when Discord rejects the request.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.delete_messages > DELETE_MESSAGES_MAX {
                return Err(Error::user(DELETE_MESSAGES_TOO_LONG));
            }
            self.gate.member(self.guild, self.user, MemberAction::Ban)?;
            let mut body = BanUserFromGuildRequest::new();
            let seconds = whole_seconds(self.delete_messages);
            if seconds > 0 {
                body = body.delete_message_seconds(seconds);
            }
            let mut request = self
                .http
                .api()
                .ban_user_from_guild(self.guild, self.user, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            request.await?;
            Ok(())
        })
    }
}

/// What a [`Moderation`] does.
#[derive(Clone, Debug)]
pub(super) enum Act {
    Unban(UserId),
    Kick(UserId),
    /// A timeout of this length, or `None` to end one.
    Timeout(UserId, Option<Duration>),
    AddRole(UserId, RoleId),
    RemoveRole(UserId, RoleId),
    /// A member's new nickname, or `None` to remove it.
    Nickname(UserId, Option<String>),
    /// The bot's own new nickname, or `None` to remove it.
    MyNickname(Option<String>),
}

/// The most characters a nickname can have.
// discord: developers/resources/user.mdx, "Usernames and Nicknames".
const NICKNAME_MAX: usize = rda_model::limits::NICKNAME;

/// An unban, a kick, a timeout change, a role change or a nickname change
/// from [`GuildIdExt`]; await it to send.
#[must_use = "nothing happens until it is awaited"]
pub struct Moderation {
    http: Http,
    pub(super) gate: Gate,
    guild: GuildId,
    pub(super) act: Act,
    reason: Option<String>,
}

impl Moderation {
    pub(super) fn new(via: &impl AsHttp, guild: GuildId, act: Act) -> Self {
        Self {
            http: via.as_http().clone(),
            gate: Gate::of(via),
            guild,
            act,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for Moderation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Moderation")
            .field("guild", &self.guild)
            .field("act", &self.act)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for Moderation {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the request.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a timeout of zero or of
    /// more than 28 days, or a nickname of more than 32 characters (so a
    /// value the user typed can be passed through); a `MissingPermissions`
    /// user error when the preflight knows the bot cannot do it; otherwise
    /// when Discord rejects the request.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Self {
                http,
                gate,
                guild,
                act,
                reason,
            } = self;
            let reason = reason.as_deref();
            match act {
                // discord: developers/resources/guild.mdx, "Remove Guild
                // Ban": needs BAN_MEMBERS.
                Act::Unban(user) => {
                    gate.guild(guild, Permissions::BAN_MEMBERS)?;
                    let mut request = http.api().unban_user_from_guild(guild, user);
                    if let Some(reason) = reason {
                        request = request.reason(reason);
                    }
                    request.await?;
                }
                Act::Kick(user) => {
                    gate.member(guild, user, MemberAction::Kick)?;
                    let mut request = http.api().delete_guild_member(guild, user);
                    if let Some(reason) = reason {
                        request = request.reason(reason);
                    }
                    request.await?;
                }
                Act::AddRole(user, role) => {
                    gate.role(guild, role, RoleAction::Assign)?;
                    let mut request = http.api().add_guild_member_role(guild, user, role);
                    if let Some(reason) = reason {
                        request = request.reason(reason);
                    }
                    request.await?;
                }
                Act::RemoveRole(user, role) => {
                    gate.role(guild, role, RoleAction::Remove)?;
                    let mut request = http.api().delete_guild_member_role(guild, user, role);
                    if let Some(reason) = reason {
                        request = request.reason(reason);
                    }
                    request.await?;
                }
                // A nickname or timeout is a member edit of one field.
                Act::Nickname(user, nick) => {
                    let edit = EditMember::new(http, gate, guild, user);
                    let edit = match nick {
                        Some(nick) => edit.nickname(nick),
                        None => edit.clear_nickname(),
                    };
                    with_reason(edit, reason).send().await?;
                }
                Act::Timeout(user, duration) => {
                    let edit = EditMember::new(http, gate, guild, user);
                    let edit = match duration {
                        Some(duration) => edit.timeout(duration),
                        None => edit.clear_timeout(),
                    };
                    with_reason(edit, reason).send().await?;
                }
                Act::MyNickname(nick) => {
                    let nick = checked_nickname(nick.as_deref())?;
                    gate.guild(guild, Permissions::CHANGE_NICKNAME)?;
                    let body = rda_http::api::UpdateMyGuildMemberRequest::new();
                    let body = match nick {
                        Some(nick) => body.nick(nick),
                        None => body.clear_nick(),
                    };
                    let mut request = http.api().update_my_guild_member(guild, body).idempotent();
                    if let Some(reason) = reason {
                        request = request.reason(reason);
                    }
                    request.await?;
                }
            }
            Ok(())
        })
    }
}

/// The nickname to send: `None` (removing it) for `None` or an empty
/// text.
///
/// # Errors
///
/// A user error for a nickname of more than 32 characters.
pub(super) fn checked_nickname(nick: Option<&str>) -> Result<Option<&str>> {
    match nick.filter(|nick| !nick.is_empty()) {
        Some(nick) if nick.chars().count() > NICKNAME_MAX => Err(Error::user(
            "A nickname has at most 32 characters; choose a shorter one.",
        )),
        nick => Ok(nick),
    }
}

/// `edit` with the audit log reason `reason`, if any.
fn with_reason(edit: EditMember, reason: Option<&str>) -> EditMember {
    match reason {
        Some(reason) => edit.reason(reason),
        None => edit,
    }
}

/// A destructive bulk action needs confirmation when it affects more than
/// this many members...
const MASS_MIN: u64 = 3;

/// ...and more than one in this many of the guild's members (20%).
const MASS_SHARE: u64 = 5;

/// Fails with a user error when removing `affected` members of `guild` is
/// a mass action: more than 3 and more than 20% of its approximate member
/// count, which costs one request. `what` names the action in the error.
pub(super) async fn guard_mass_action(
    http: &Http,
    guild: GuildId,
    affected: u64,
    what: &str,
) -> Result {
    if affected <= MASS_MIN {
        return Ok(());
    }
    let total = http
        .api()
        .get_guild(guild)
        .with_counts(true)
        .await?
        .approximate_member_count;
    let total = total
        .and_then(|total| u64::try_from(total).ok())
        .unwrap_or(0);
    if affected.saturating_mul(MASS_SHARE) > total {
        return Err(Error::user(format!(
            "This {what} would affect {affected} of about {total} members, more than 20%. \
             Nothing was done; confirm it to go ahead."
        )));
    }
    Ok(())
}

// discord: developers/resources/guild.mdx, "Bulk Guild Ban": up to 200
// users, messages deleted for 0 to 604800 seconds, error 500000 when none
// could be banned.
const BULK_BAN_MAX: usize = rda_model::limits::BULK_BAN_USERS;

const DELETE_MESSAGES_MAX: Duration = Duration::from_secs(604_800);

/// What the user reads when a ban should delete more than that.
const DELETE_MESSAGES_TOO_LONG: &str = "A ban deletes messages of at most the last 7 days.";

/// What a bulk operation did: the items it handled and those it could
/// not. Returned by [`GuildIdExt::bulk_ban`], [`Purge::outcome`],
/// [`BulkDelete::outcome`] and [`MoveMembers::outcome`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BulkOutcome<T> {
    /// The items the operation succeeded for.
    pub ok: Vec<T>,
    /// The items it failed for.
    pub failed: Vec<T>,
}

impl<T> Default for BulkOutcome<T> {
    fn default() -> Self {
        Self {
            ok: Vec::new(),
            failed: Vec::new(),
        }
    }
}

/// A bulk ban from [`GuildIdExt::bulk_ban`]; await it to send.
#[must_use = "nobody is banned until it is awaited"]
pub struct BulkBan {
    http: Http,
    gate: Gate,
    guild: GuildId,
    users: Vec<UserId>,
    delete_messages: Duration,
    reason: Option<String>,
    confirmed: bool,
}

impl BulkBan {
    /// `users` has nobody twice.
    pub(super) fn new(via: &impl AsHttp, guild: GuildId, users: Vec<UserId>) -> Self {
        Self {
            http: via.as_http().clone(),
            gate: Gate::of(via),
            guild,
            users,
            delete_messages: Duration::ZERO,
            reason: None,
            confirmed: false,
        }
    }

    /// Confirms a mass ban. Without it, banning more than 3 users and more
    /// than 20% of the guild's approximate member count fails with a user
    /// error and bans nobody, so a bug or a mistyped list cannot empty the
    /// guild. Checking costs one extra request (the member count) when
    /// more than 3 users are banned. Call it once a moderator has
    /// confirmed, for example with a button.
    pub fn confirm(self) -> Self {
        self.confirm_if(true)
    }

    /// Confirms the ban like [`confirm`](Self::confirm) if `condition` is
    /// true and keeps the size check if it is false. Use it with the
    /// moderator's answer, such as whether the confirm button was pressed.
    pub fn confirm_if(mut self, condition: bool) -> Self {
        self.confirmed = condition;
        self
    }

    /// Also deletes the messages the users sent in the last `period`, at
    /// most 7 days (whole seconds; the default deletes none).
    pub fn delete_messages(mut self, period: Duration) -> Self {
        self.delete_messages = period;
        self
    }

    /// The reason shown in the guild's audit log, 1 to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for BulkBan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BulkBan")
            .field("guild", &self.guild)
            .field("users", &self.users.len())
            .field("delete_messages", &self.delete_messages)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for BulkBan {
    type Output = Result<BulkOutcome<UserId>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the bans, one request per 200 users.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, when the message deletion
    /// period is longer than 7 days, and, before any ban, for an unconfirmed mass ban (see [`BulkBan::confirm`]); otherwise
    /// when Discord rejects the first request (for example for missing
    /// permissions). When a later one fails, earlier batches are banned
    /// already: the outcome then names them, the users that are left count
    /// as failed, and the error is logged.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if self.delete_messages > DELETE_MESSAGES_MAX {
                return Err(Error::user(DELETE_MESSAGES_TOO_LONG));
            }
            // discord: developers/resources/guild.mdx, "Bulk Guild Ban":
            // needs both Ban Members and Manage Guild.
            self.gate.guild(
                self.guild,
                Permissions::BAN_MEMBERS | Permissions::MANAGE_GUILD,
            )?;
            if !self.confirmed {
                let affected = u64::try_from(self.users.len()).unwrap_or(u64::MAX);
                guard_mass_action(&self.http, self.guild, affected, "ban").await?;
            }
            let seconds = whole_seconds(self.delete_messages);
            let mut outcome = BulkOutcome::default();
            for (sent, batch) in self.users.chunks(BULK_BAN_MAX).enumerate() {
                let mut body = BulkBanUsersFromGuildRequest::new(batch.iter().copied());
                if seconds > 0 {
                    body = body.delete_message_seconds(seconds);
                }
                let mut request = self.http.api().bulk_ban_users_from_guild(self.guild, body);
                if let Some(reason) = &self.reason {
                    request = request.reason(reason);
                }
                match request.await {
                    Ok(result) => {
                        outcome.ok.extend(result.banned_users);
                        outcome.failed.extend(result.failed_users);
                    }
                    // Discord answers with this error when it banned no one.
                    Err(error)
                        if error.code() == Some(rda_http::error::codes::FAILED_TO_BAN_USERS) =>
                    {
                        outcome.failed.extend_from_slice(batch);
                    }
                    // An error would hide who is banned already.
                    Err(error) if !outcome.ok.is_empty() => {
                        let left = &self.users[sent * BULK_BAN_MAX..];
                        tracing::warn!(guild = %self.guild, left = left.len(), %error, "a bulk ban stopped before everyone was banned");
                        outcome.failed.extend_from_slice(left);
                        break;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Ok(outcome)
        })
    }
}
