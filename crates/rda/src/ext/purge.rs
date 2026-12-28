//! Deleting many messages of a channel.

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_http::api::BulkDeleteMessagesRequest;
use rda_http::client::Http;
use rda_model::id::{ChannelId, MessageId};
use rda_model::message::Message;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;

use super::{BULK_DELETE_MAX, BulkOutcome, Gate, bulk_delete_cutoff};
use crate::error::{Error, Result};

/// Which messages [`Purge::only`] deletes.
trait Filter: MaybeSend + MaybeSync {
    fn takes(&self, message: &Message) -> bool;
}

impl<F: Fn(&Message) -> bool + MaybeSend + MaybeSync> Filter for F {
    fn takes(&self, message: &Message) -> bool {
        self(message)
    }
}

/// How many messages a purge with a filter reads unless told otherwise.
const PURGE_SCAN: usize = 1000;

/// Deletes recent messages of a channel, from
/// [`ChannelIdExt::purge`](crate::ext::ChannelIdExt::purge); await it for how
/// many were deleted, call [`messages`](Self::messages) for the messages
/// themselves, or [`outcome`](Self::outcome) to learn also what a purge that
/// failed halfway has deleted.
///
/// # Examples
///
/// Up to 50 of the last messages with a link:
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
/// use rda::prelude::*;
///
/// let deleted = channel
///     .purge(&ctx, 50)
///     .only(|message| message.content.contains("https://"))
///     .reason("Links are not allowed here")
///     .await?;
/// # let _ = deleted;
/// # Ok(()) }
/// ```
#[must_use = "nothing is deleted until it is awaited"]
pub struct Purge {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    count: usize,
    filter: Option<Box<dyn Filter>>,
    before: Option<MessageId>,
    after: Option<MessageId>,
    newer_than: Option<Duration>,
    scan: Option<usize>,
    reason: Option<String>,
}

impl Purge {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId, count: usize) -> Self {
        Self {
            http,
            gate,
            channel,
            count,
            filter: None,
            before: None,
            after: None,
            newer_than: None,
            scan: None,
            reason: None,
        }
    }

    /// Deletes only the messages `filter` returns true for, such as those of
    /// one user or those with a file. The count is then how many of *them*
    /// to delete, and the messages between them stay.
    ///
    /// At most 1000 messages are looked at for it, or as many as
    /// [`scan`](Self::scan) says, so a filter that matches nothing does not
    /// read the whole channel. A second call replaces the first filter.
    ///
    /// The text, embeds, files and components of messages of others are
    /// empty here when the bot does not have the Message Content intent.
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId, user: rda::model::id::UserId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// channel.purge(&ctx, 20).only(move |message| message.author.id == user).await?;
    /// # Ok(()) }
    /// ```
    pub fn only(
        mut self,
        filter: impl Fn(&Message) -> bool + MaybeSend + MaybeSync + 'static,
    ) -> Self {
        self.filter = Some(Box::new(filter));
        self
    }

    /// Starts with the messages sent before `message`, which itself stays,
    /// instead of the newest.
    pub fn before(mut self, message: MessageId) -> Self {
        self.before = Some(message);
        self
    }

    /// Stops at `message`: only newer ones are deleted, and it stays. With a
    /// high count, this deletes "everything after this message".
    pub fn after(mut self, message: MessageId) -> Self {
        self.after = Some(message);
        self
    }

    /// Deletes only messages sent within `age` before now, for "everything
    /// of the last hour". Two weeks is the most Discord allows, so a longer
    /// time changes nothing.
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// channel.purge(&ctx, 1000).newer_than(hours(1)).await?;
    /// # Ok(()) }
    /// ```
    pub fn newer_than(mut self, age: Duration) -> Self {
        self.newer_than = Some(age);
        self
    }

    /// How many messages to look at, at most. A request reads up to 100.
    /// Without it, 1000 with a filter, and no limit without one.
    pub fn scan(mut self, messages: usize) -> Self {
        self.scan = Some(messages);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// Deletes the messages like awaiting the builder does, and returns
    /// them, newest first: to log what was deleted, or to count per author.
    ///
    /// # Errors
    ///
    /// Those of awaiting the [`Purge`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// for message in channel.purge(&ctx, 50).messages().await? {
    ///     println!("{}: {}", message.author.username, message.content);
    /// }
    /// # Ok(()) }
    /// ```
    pub fn messages(self) -> BoxFuture<'static, Result<Vec<Message>>> {
        Box::pin(self.run())
    }

    /// Deletes the messages like awaiting the builder does, and returns
    /// those that were deleted and those that were not, both newest first.
    ///
    /// A purge of more than 100 messages takes several requests. When a later
    /// one fails, awaiting the builder or [`messages`](Self::messages) gives
    /// only the error; this tells what is gone already. The purge stops at
    /// the failure: the messages that are left count as
    /// [`failed`](BulkOutcome::failed), and the error is logged. A message
    /// somebody else deleted meanwhile is in neither list, as far as Discord
    /// tells.
    ///
    /// # Errors
    ///
    /// Those of awaiting the [`Purge`], when nothing was deleted before the
    /// failure.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let purged = channel.purge(&ctx, 500).outcome().await?;
    /// let mut text = format!("Deleted {} messages.", purged.ok.len());
    /// if !purged.failed.is_empty() {
    ///     text += &format!(" {} are left, try again later.", purged.failed.len());
    /// }
    /// ctx.reply(text).ephemeral().await?;
    /// # Ok(()) }
    /// ```
    pub fn outcome(self) -> BoxFuture<'static, Result<BulkOutcome<Message>>> {
        Box::pin(async move {
            let channel = self.channel;
            let (outcome, error) = self.sweep().await?;
            match error {
                Some(error) if outcome.ok.is_empty() => Err(error),
                Some(error) => {
                    // An error would hide what is deleted already.
                    tracing::warn!(%channel, left = outcome.failed.len(), %error, "a purge stopped before every message was deleted");
                    Ok(outcome)
                }
                None => Ok(outcome),
            }
        })
    }

    /// The messages that would be deleted, newest first, without deleting
    /// any: to ask "Delete 340 messages?" first, or to say why there are
    /// none. Delete them afterwards with
    /// [`bulk_delete`](crate::ext::ChannelIdExt::bulk_delete), which
    /// takes no message that arrived in between.
    ///
    /// # Errors
    ///
    /// As awaiting the [`Purge`], when the messages cannot be read.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let found = channel.purge(&ctx, 500).only(|message| !message.pinned).preview().await?;
    /// if ctx.confirm(format!("Delete {} messages?", found.len())).danger().await? {
    ///     channel.bulk_delete(&ctx, found.iter().map(|message| message.id)).await?;
    /// }
    /// # Ok(()) }
    /// ```
    pub fn preview(self) -> BoxFuture<'static, Result<Vec<Message>>> {
        Box::pin(async move {
            if self.count == 0 {
                return Ok(Vec::new());
            }
            self.check()?;
            self.find().await
        })
    }

    /// Whether the bot may delete messages in the channel, as far as the
    /// preflight knows.
    fn check(&self) -> Result {
        // discord: developers/resources/message.mdx, "Get Channel Messages"
        // (READ_MESSAGE_HISTORY) and "Bulk Delete Messages"
        // (MANAGE_MESSAGES).
        let required = Permissions::MANAGE_MESSAGES | Permissions::READ_MESSAGE_HISTORY;
        self.gate
            .channel(self.channel, ChannelAction::Require(required))
    }

    /// The messages to delete, newest first.
    async fn find(&self) -> Result<Vec<Message>> {
        let mut cutoff = bulk_delete_cutoff(&self.http);
        if let Some(age) = self.newer_than {
            let age = i64::try_from(age.as_millis()).unwrap_or(i64::MAX);
            let now = self.http.clock().wall().as_unix_millis();
            cutoff = cutoff.max(now.saturating_sub(age));
        }
        // Without a filter nearly every message read is deleted.
        let page = match self.filter {
            Some(_) => BULK_DELETE_MAX,
            None => self.count.min(BULK_DELETE_MAX),
        };
        let mut pages = self
            .http
            .channel_messages(self.channel)
            .page_size(u16::try_from(page).unwrap_or(u16::MAX));
        let scan = self
            .scan
            .or_else(|| self.filter.as_ref().map(|_| PURGE_SCAN));
        if let Some(scan) = scan {
            pages = pages.limit(scan);
        }
        if let Some(message) = self.before {
            pages = pages.before(message);
        }
        if let Some(message) = self.after {
            pages = pages.after(message);
        }
        let mut found: Vec<Message> = Vec::new();
        while found.len() < self.count
            && let Some(message) = pages.next().await
        {
            let message = message?;
            // Newest first: every message after this one is older too.
            if message.id.created_at().as_unix_millis() <= cutoff {
                break;
            }
            let wanted = self
                .filter
                .as_ref()
                .is_none_or(|filter| filter.takes(&message));
            if wanted && message.kind.is_deletable() {
                found.push(message);
            }
        }
        Ok(found)
    }

    async fn run(self) -> Result<Vec<Message>> {
        match self.sweep().await? {
            (_, Some(error)) => Err(error),
            (outcome, None) => Ok(outcome.ok),
        }
    }

    /// Finds the messages and deletes them, up to the first failure, which
    /// comes with what was done before it.
    async fn sweep(self) -> Result<(BulkOutcome<Message>, Option<Error>)> {
        let mut outcome = BulkOutcome::default();
        if self.count == 0 {
            return Ok((outcome, None));
        }
        self.check()?;
        let mut batch = self.find().await?;
        while !batch.is_empty() {
            let rest = batch.split_off(batch.len().min(BULK_DELETE_MAX));
            let ids: Vec<MessageId> = batch.iter().map(|message| message.id).collect();
            let reason = self.reason.as_deref();
            match delete_batch(&self.http, self.channel, &ids, reason).await {
                Ok(true) => outcome.ok.append(&mut batch),
                Ok(false) => {}
                Err(error) => {
                    outcome.failed = batch;
                    outcome.failed.extend(rest);
                    return Ok((outcome, Some(error)));
                }
            }
            batch = rest;
        }
        Ok((outcome, None))
    }
}

/// Deletes one message. Returns whether there was one to delete: false when
/// somebody else deleted it first.
async fn delete_one(
    http: &Http,
    channel: ChannelId,
    message: MessageId,
    reason: Option<&str>,
) -> Result<bool> {
    let mut request = http.api().delete_message(channel, message);
    if let Some(reason) = reason {
        request = request.reason(reason);
    }
    match request.await {
        Ok(_) => Ok(true),
        // discord: developers/topics/opcodes-and-status-codes.mdx, 10008
        // "Unknown message".
        Err(error) if error.code() == Some(rda_http::error::codes::UNKNOWN_MESSAGE) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// Deletes 1 to 100 messages with one request. Only a single one may be older
/// than two weeks.
/// Returns whether there was something to delete, as far as Discord tells:
/// false only for a single message that was gone already.
pub(super) async fn delete_batch(
    http: &Http,
    channel: ChannelId,
    batch: &[MessageId],
    reason: Option<&str>,
) -> Result<bool> {
    if let [single] = batch {
        return delete_one(http, channel, *single, reason).await;
    }
    let body = BulkDeleteMessagesRequest::new(batch.iter().copied());
    // discord: developers/resources/message.mdx, "Bulk Delete Messages":
    // messages that do not exist are no error, so after a failure the
    // same request is safe to send again.
    let mut request = http.api().bulk_delete_messages(channel, body).idempotent();
    if let Some(reason) = reason {
        request = request.reason(reason);
    }
    request.await?;
    Ok(true)
}

impl fmt::Debug for Purge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Purge")
            .field("channel", &self.channel)
            .field("count", &self.count)
            .field("filter", &self.filter.is_some())
            .field("before", &self.before)
            .field("after", &self.after)
            .field("newer_than", &self.newer_than)
            .field("scan", &self.scan)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for Purge {
    type Output = Result<usize>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Fetches the messages newest first and deletes them, 100 per bulk
    /// request, stopping at the first message older than two weeks.
    /// Returns how many messages were deleted. The few system messages
    /// Discord does not let anyone delete, such as the one a thread starts
    /// with, are passed over.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Messages or Read Message History in the channel;
    /// otherwise when a request fails (batches deleted before it stay
    /// deleted). A message somebody else deleted meanwhile is no error.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move { Ok(self.run().await?.len()) })
    }
}
