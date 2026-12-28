//! Actions on messages, voice members and invites that take a reason:
//! deleting and pinning messages, moving members, turning invites off.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::UpdateGuildRequest;
use rda_http::client::Http;
use rda_http::error::codes;
use rda_model::guild::GuildFeature;
use rda_model::id::{ChannelId, GuildId, MessageId, UserId};
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;

use super::{
    BULK_DELETE_MAX, BulkOutcome, EditMember, Gate, MessageRef, PIN, bulk_delete_cutoff, channels,
};
use crate::error::{Error, Result};

/// The deletion of a message, from
/// [`MessageExt::delete`](super::MessageExt::delete); await it to delete the
/// message.
#[must_use = "nothing is deleted until it is awaited"]
pub struct DeleteMessage {
    http: Http,
    gate: Gate,
    message: MessageRef,
    reason: Option<String>,
}

impl DeleteMessage {
    pub(super) fn new(http: Http, gate: Gate, message: MessageRef) -> Self {
        Self {
            http,
            gate,
            message,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    /// Discord logs only the deletion of other users' messages.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for DeleteMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteMessage")
            .field("message", &self.message)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for DeleteMessage {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Deletes the message.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows that the
    /// message is somebody else's and the bot lacks Manage Messages; otherwise
    /// when Discord rejects it.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let message = &self.message;
            if let Some(author) = message.author_id {
                let required = Permissions::MANAGE_MESSAGES;
                self.gate
                    .others_message(message.channel_id, author, required)?;
            }
            let mut request = self
                .http
                .api()
                .delete_message(message.channel_id, message.id);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// Pinning or unpinning a message, from
/// [`MessageExt::pin`](super::MessageExt::pin) and
/// [`unpin`](super::MessageExt::unpin); await it to do so.
#[must_use = "nothing changes until it is awaited"]
pub struct PinMessage {
    http: Http,
    gate: Gate,
    message: MessageRef,
    pin: bool,
    reason: Option<String>,
}

impl PinMessage {
    pub(super) fn new(http: Http, gate: Gate, message: MessageRef, pin: bool) -> Self {
        Self {
            http,
            gate,
            message,
            pin,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for PinMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PinMessage")
            .field("message", &self.message)
            .field("pin", &self.pin)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for PinMessage {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Pins or unpins the message.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Pin Messages; otherwise when Discord rejects it, for example
    /// because the channel already has the most pins Discord allows.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let (channel, message) = (self.message.channel_id, self.message.id);
            self.gate.channel(channel, PIN)?;
            let api = self.http.api();
            let reason = self.reason.as_deref();
            if self.pin {
                let mut request = api.create_pin(channel, message);
                if let Some(reason) = reason {
                    request = request.reason(reason);
                }
                request.await?;
            } else {
                let mut request = api.delete_pin(channel, message);
                if let Some(reason) = reason {
                    request = request.reason(reason);
                }
                request.await?;
            }
            Ok(())
        })
    }
}

/// The deletion of several messages, from
/// [`ChannelIdExt::bulk_delete`](super::ChannelIdExt::bulk_delete); await it to
/// delete them, or call [`outcome`](Self::outcome) to learn also what a
/// deletion that failed halfway has deleted.
#[must_use = "nothing is deleted until it is awaited"]
pub struct BulkDelete {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    messages: Vec<MessageId>,
    reason: Option<String>,
}

impl BulkDelete {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        channel: ChannelId,
        messages: Vec<MessageId>,
    ) -> Self {
        Self {
            http,
            gate,
            channel,
            messages,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl BulkDelete {
    /// Deletes the messages like awaiting the builder does, and returns
    /// those that were deleted and those that were not, both in the order in
    /// which they are deleted: first those older than two weeks, then the
    /// others.
    ///
    /// Many messages, and old ones, take several requests. When a later one
    /// fails, awaiting the builder gives only the error; this tells what is
    /// gone already. The deletion stops at the failure: the messages that are
    /// left count as [`failed`](BulkOutcome::failed), and the error is
    /// logged. A message that somebody deleted already is in neither list, as
    /// far as Discord tells.
    ///
    /// # Errors
    ///
    /// Those of awaiting the [`BulkDelete`], when nothing was deleted before
    /// the failure.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, spam: Vec<rda::model::id::MessageId>) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let deleted = ctx.channel_id().bulk_delete(&ctx, spam).outcome().await?;
    /// println!("{} deleted, {} left", deleted.ok.len(), deleted.failed.len());
    /// # Ok(()) }
    /// ```
    pub fn outcome(self) -> BoxFuture<'static, Result<BulkOutcome<MessageId>>> {
        Box::pin(async move {
            let channel = self.channel;
            let (outcome, error) = self.sweep().await?;
            match error {
                Some(error) if outcome.ok.is_empty() => Err(error),
                Some(error) => {
                    // An error would hide what is deleted already.
                    tracing::warn!(%channel, left = outcome.failed.len(), %error, "a bulk delete stopped before every message was deleted");
                    Ok(outcome)
                }
                None => Ok(outcome),
            }
        })
    }

    /// Deletes the messages up to the first failure, which comes with what
    /// was done before it.
    async fn sweep(self) -> Result<(BulkOutcome<MessageId>, Option<Error>)> {
        let (http, channel) = (&self.http, self.channel);
        let reason = self.reason.as_deref();
        // A single message may be the bot's own, which needs no
        // permission; a bulk delete always needs Manage Messages.
        if self.messages.len() > 1 {
            let required = ChannelAction::Require(Permissions::MANAGE_MESSAGES);
            self.gate.channel(channel, required)?;
        }
        // A bulk delete refuses messages older than two weeks; those are
        // deleted one at a time instead.
        let cutoff = bulk_delete_cutoff(http);
        let (recent, old): (Vec<MessageId>, Vec<MessageId>) = self
            .messages
            .into_iter()
            .partition(|id| id.created_at().as_unix_millis() > cutoff);
        let mut outcome = BulkOutcome::default();
        let mut batches = old.chunks(1).chain(recent.chunks(BULK_DELETE_MAX));
        while let Some(batch) = batches.next() {
            match channels::delete_batch(http, channel, batch, reason).await {
                Ok(true) => outcome.ok.extend_from_slice(batch),
                Ok(false) => {}
                Err(error) => {
                    outcome.failed.extend_from_slice(batch);
                    outcome.failed.extend(batches.flatten());
                    return Ok((outcome, Some(error)));
                }
            }
        }
        Ok((outcome, None))
    }
}

impl fmt::Debug for BulkDelete {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BulkDelete")
            .field("channel", &self.channel)
            .field("messages", &self.messages)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for BulkDelete {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Deletes the messages.
    ///
    /// # Errors
    ///
    /// When Discord rejects a request (batches before it stay deleted), or a
    /// `MissingPermissions` user error from the preflight. A message that
    /// somebody deleted already is no error.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            match self.sweep().await? {
                (_, Some(error)) => Err(error),
                (_, None) => Ok(()),
            }
        })
    }
}

/// Moving several members to another voice channel, from
/// [`GuildIdExt::move_members`](super::GuildIdExt::move_members); await it to
/// move them, or call [`outcome`](Self::outcome) to learn also who was not
/// moved.
#[must_use = "nobody is moved until it is awaited"]
pub struct MoveMembers {
    http: Http,
    gate: Gate,
    guild: GuildId,
    users: Vec<UserId>,
    channel: ChannelId,
    reason: Option<String>,
}

impl MoveMembers {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        guild: GuildId,
        users: Vec<UserId>,
        channel: ChannelId,
    ) -> Self {
        Self {
            http,
            gate,
            guild,
            users,
            channel,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl MoveMembers {
    /// Moves the members like awaiting the builder does, and returns who was
    /// moved and who was not, both in the order given.
    ///
    /// Those who are in no voice channel or not in the server count as
    /// [`failed`](BulkOutcome::failed). When a request fails for another
    /// reason, awaiting the builder gives only the error; this tells who was
    /// moved already. It stops at the failure: everybody who is left counts
    /// as failed, and the error is logged.
    ///
    /// # Errors
    ///
    /// Those of awaiting the [`MoveMembers`], when nobody was moved before
    /// the failure.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, team: Vec<rda::model::id::UserId>, stage: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let moved = ctx.guild_id()?.move_members(&ctx, team, stage).outcome().await?;
    /// for user in &moved.failed {
    ///     println!("{user} is not on the stage");
    /// }
    /// # Ok(()) }
    /// ```
    pub fn outcome(self) -> BoxFuture<'static, Result<BulkOutcome<UserId>>> {
        Box::pin(async move {
            let guild = self.guild;
            let (outcome, error) = self.move_all().await;
            match error {
                Some(error) if outcome.ok.is_empty() => Err(error),
                Some(error) => {
                    // An error would hide who was moved already.
                    tracing::warn!(%guild, failed = outcome.failed.len(), %error, "moving members stopped before everybody was moved");
                    Ok(outcome)
                }
                None => Ok(outcome),
            }
        })
    }

    /// Moves the members up to the first failure that is not about a single
    /// one, which comes with what was done before it.
    async fn move_all(self) -> (BulkOutcome<UserId>, Option<Error>) {
        let mut outcome = BulkOutcome::default();
        let mut users = self.users.into_iter();
        while let Some(user) = users.next() {
            let mut request =
                EditMember::new(self.http.clone(), self.gate.clone(), self.guild, user)
                    .move_to(self.channel);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            match request.await {
                Ok(_) => outcome.ok.push(user),
                Err(error) => {
                    outcome.failed.push(user);
                    // Only these are about the user; a 404 of the channel or
                    // the guild fails for everybody.
                    if !matches!(
                        error.discord_code(),
                        Some(
                            codes::TARGET_NOT_IN_VOICE
                                | codes::UNKNOWN_MEMBER
                                | codes::UNKNOWN_USER
                        )
                    ) {
                        outcome.failed.extend(users);
                        return (outcome, Some(error));
                    }
                }
            }
        }
        (outcome, None)
    }
}

impl fmt::Debug for MoveMembers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MoveMembers")
            .field("guild", &self.guild)
            .field("users", &self.users)
            .field("channel", &self.channel)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for MoveMembers {
    type Output = Result<Vec<UserId>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Moves the members, one after the other, and returns those who were
    /// moved.
    ///
    /// # Errors
    ///
    /// The first failure that is not about a single member, such as a missing
    /// permission; who was moved before stays moved.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            match self.move_all().await {
                (_, Some(error)) => Err(error),
                (outcome, None) => Ok(outcome.ok),
            }
        })
    }
}

/// Turning the invites of a guild off or on, from
/// [`GuildIdExt::disable_invites`](super::GuildIdExt::disable_invites) and
/// [`enable_invites`](super::GuildIdExt::enable_invites); await it to do so.
#[must_use = "nothing changes until it is awaited"]
pub struct SwitchInvites {
    http: Http,
    guild: GuildId,
    enabled: bool,
    reason: Option<String>,
}

impl SwitchInvites {
    pub(super) fn new(http: Http, guild: GuildId, enabled: bool) -> Self {
        Self {
            http,
            guild,
            enabled,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for SwitchInvites {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SwitchInvites")
            .field("guild", &self.guild)
            .field("enabled", &self.enabled)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for SwitchInvites {
    type Output = Result<bool>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Turns the invites off or on. Returns whether anything changed.
    ///
    /// # Errors
    ///
    /// When reading or changing the guild fails, for example without the
    /// Manage Guild permission.
    // discord: developers/resources/guild.mdx, "Mutable Guild Features"
    // (`INVITES_DISABLED`: MANAGE_GUILD).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let api = self.http.api();
            let mut features = api.get_guild(self.guild).await?.features;
            let enabled = !features.contains(&GuildFeature::InvitesDisabled);
            if enabled == self.enabled {
                return Ok(false);
            }
            features.retain(|feature| *feature != GuildFeature::InvitesDisabled);
            if !self.enabled {
                features.push(GuildFeature::InvitesDisabled);
            }
            let body = UpdateGuildRequest::new().features(features);
            let mut request = api.update_guild(self.guild, body).idempotent();
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            request.await?;
            Ok(true)
        })
    }
}
