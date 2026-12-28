//! Channel and thread builders from [`ChannelIdExt`] and [`GuildIdExt`]:
//! purging messages, creating, editing and deleting channels, creating and
//! editing threads and forum posts.
//!
//! [`ChannelIdExt`]: super::ChannelIdExt
//! [`GuildIdExt`]: super::GuildIdExt

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_http::api::{
    BulkDeleteMessagesRequest, ChannelPermissionOverwriteRequest, CreateForumThreadRequest,
    CreateGuildChannelRequest, CreateTextThreadRequest, CreateThreadFromMessageRequest,
    DefaultReactionEmojiRequest, ForumThreadMessageRequest, RichEmbed, UpdateGuildChannelRequest,
    UpdateThreadRequest,
};
use rda_http::builders::Reply;
use rda_http::builders::upload::Upload;
use rda_http::client::Http;
use rda_model::channel::{
    Channel, ChannelPermissionOverwrite, ChannelType, ForumLayout, Thread,
    ThreadAutoArchiveDuration, ThreadSortOrder, VideoQualityMode,
};
use rda_model::flags::ChannelFlags;
use rda_model::guild::GuildChannel;
use rda_model::id::{ChannelId, GuildId, MessageId, TagId};
use rda_model::limits;
use rda_model::message::{Message, ReactionEmoji};
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;
use rda_model::str::Str;

use super::{
    BULK_DELETE_MAX, BulkOutcome, ForumTagDraft, Gate, bulk_delete_cutoff, outgoing_of,
    run_outgoing, whole_seconds,
};
use crate::error::{Error, Result};
use crate::ext::AsHttp;
use crate::helpers::overwrites::{OverwriteEdit, OverwriteTarget};
use crate::middleware::{Chain, OutgoingKind, point};

// discord: developers/resources/channel.mdx, "Modify Channel" and "Start
// Thread without Message": names of 1 to 100 characters, a slowmode
// (`rate_limit_per_user`) of 0 to 21600 seconds.
const NAME_MAX: usize = limits::CHANNEL_NAME;
const SLOWMODE_MAX: Duration = Duration::from_secs(21_600);
// discord: developers/resources/channel.mdx, "Start Thread in Forum or
// Media Channel" and "Modify Channel", "JSON Params (Thread)": a post has
// at most 5 tags (`applied_tags`, also `maxItems: 5` in discord-api-spec).
const TAGS_MAX: usize = limits::POST_TAGS;

/// Fails with a user error for a channel or thread name that is empty or
/// longer than 100 characters.
pub(super) fn check_name(name: &str) -> Result {
    if name.is_empty() || name.chars().count() > NAME_MAX {
        return Err(Error::user(
            "A channel or thread name has 1 to 100 characters; choose another one.",
        ));
    }
    Ok(())
}

/// The tags without repeats, in the order first given.
///
/// # Errors
///
/// A user error for more than 5 different tags.
fn unique_tags(tags: Vec<TagId>) -> Result<Vec<TagId>> {
    let mut unique: Vec<TagId> = Vec::with_capacity(tags.len());
    for tag in tags {
        if !unique.contains(&tag) {
            unique.push(tag);
        }
    }
    if unique.len() > TAGS_MAX {
        return Err(Error::user(
            "A forum or media post has at most 5 tags; apply fewer.",
        ));
    }
    Ok(unique)
}

/// `emoji` as the request body of a forum's default reaction, which has
/// either the ID of a custom emoji or a standard one.
// discord: developers/resources/channel.mdx, "Default Reaction Structure"
// ("Exactly one of `emoji_id` and `emoji_name` must be set").
pub(super) fn default_reaction(emoji: &ReactionEmoji) -> DefaultReactionEmojiRequest {
    let request = DefaultReactionEmojiRequest::new();
    match emoji.id() {
        Some(id) => request.emoji_id(id),
        None => request.emoji_name(emoji.to_string()),
    }
}

/// The slowmode in whole seconds, as Discord takes it.
///
/// # Errors
///
/// A user error for a slowmode of more than 6 hours.
fn slowmode_seconds(slowmode: Duration) -> Result<i64> {
    if slowmode > SLOWMODE_MAX {
        return Err(Error::user(
            "A slowmode is at most 6 hours (21600 seconds); choose a shorter one.",
        ));
    }
    Ok(whole_seconds(slowmode))
}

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
/// [`ChannelIdExt::purge`](super::ChannelIdExt::purge); await it for how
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
    /// [`bulk_delete`](super::ChannelIdExt::bulk_delete), which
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
pub(super) async fn delete_one(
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

/// Deletes `messages`, none older than two weeks, 100 per request.
pub(super) async fn delete_recent(
    http: &Http,
    channel: ChannelId,
    messages: &[MessageId],
    reason: Option<&str>,
) -> Result {
    for batch in messages.chunks(BULK_DELETE_MAX) {
        delete_batch(http, channel, batch, reason).await?;
    }
    Ok(())
}

/// Deletes 1 to 100 messages, none older than two weeks, with one request.
/// Returns whether there was something to delete, as far as Discord tells:
/// false only for a single message that was gone already.
async fn delete_batch(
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

/// A new thread without a starter message, from
/// [`ChannelIdExt::create_thread`](super::ChannelIdExt::create_thread);
/// await it for the thread.
#[must_use = "no thread is created until it is awaited"]
pub struct CreateThread {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    name: String,
    /// Unset: a public thread of the kind the channel has.
    kind: Option<ChannelType>,
    invitable: Option<bool>,
    auto_archive: Option<ThreadAutoArchiveDuration>,
    slowmode: Option<Duration>,
    reason: Option<String>,
}

impl CreateThread {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId, name: String) -> Self {
        Self {
            http,
            gate,
            channel,
            name,
            kind: None,
            invitable: None,
            auto_archive: None,
            slowmode: None,
            reason: None,
        }
    }

    /// Makes it a private thread: visible only to the members added to it
    /// and to those with the Manage Threads permission. Needs the Create
    /// Private Threads permission instead of Create Public Threads.
    pub fn private(mut self) -> Self {
        self.kind = Some(ChannelType::PrivateThread);
        self
    }

    /// Makes it an announcement thread, the kind of public thread an
    /// announcement channel has. Needed only when the bot does not know that
    /// the channel is one: a bot with the `cache` feature that receives the
    /// `GUILDS` events chooses it by itself.
    pub fn announcement(mut self) -> Self {
        self.kind = Some(ChannelType::AnnouncementThread);
        self
    }

    /// Whether members without Manage Threads can add other people to the
    /// [private](Self::private) thread (Discord's default: they can).
    /// Ignored by Discord for public threads.
    pub fn invitable(mut self, invitable: bool) -> Self {
        self.invitable = Some(invitable);
        self
    }

    /// How long after the last message the thread archives itself (hides
    /// from the channel list): one hour, one day, three days or a week.
    /// Discord's default is the channel's default, else one day.
    pub fn auto_archive(mut self, after: ThreadAutoArchiveDuration) -> Self {
        self.auto_archive = Some(after);
        self
    }

    /// How long members must wait between two messages in the thread, at
    /// most 6 hours, in whole seconds. Bots and members with Bypass
    /// Slowmode are not slowed down.
    pub fn slowmode(mut self, slowmode: Duration) -> Self {
        self.slowmode = Some(slowmode);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for CreateThread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateThread")
            .field("channel", &self.channel)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("invitable", &self.invitable)
            .field("auto_archive", &self.auto_archive)
            .field("slowmode", &self.slowmode)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateThread {
    type Output = Result<Thread>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Creates the thread.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name that is empty or
    /// longer than 100 characters or a slowmode of more than 6 hours; a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// lacks Create Public Threads (Create Private Threads for a private
    /// thread); otherwise when Discord rejects it, for example in a
    /// channel without threads.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            check_name(&self.name)?;
            // discord: developers/topics/permissions.mdx, "Bitwise
            // Permission Flags" (CREATE_PUBLIC_THREADS, CREATE_PRIVATE_THREADS)
            let kind = self.kind.unwrap_or_else(|| {
                // discord: developers/resources/channel.mdx, "Channel Types":
                // an announcement channel has threads of a type of their own.
                match self.gate.kind_of(self.channel) {
                    Some(ChannelType::GuildAnnouncement) => ChannelType::AnnouncementThread,
                    _ => ChannelType::PublicThread,
                }
            });
            let required = if kind == ChannelType::PrivateThread {
                Permissions::CREATE_PRIVATE_THREADS
            } else {
                Permissions::CREATE_PUBLIC_THREADS
            };
            // discord: developers/resources/channel.mdx, "Start Thread
            // without Message": `type` defaults to PRIVATE_THREAD, so it is
            // always sent.
            let mut body = CreateTextThreadRequest::new(self.name).kind(kind);
            if let Some(slowmode) = self.slowmode {
                body = body.rate_limit_per_user(slowmode_seconds(slowmode)?);
            }
            self.gate
                .channel(self.channel, ChannelAction::Require(required))?;
            if let Some(invitable) = self.invitable {
                body = body.invitable(invitable);
            }
            if let Some(after) = self.auto_archive {
                body = body.auto_archive_duration(after);
            }
            let mut request = self.http.api().create_thread(self.channel, body.into());
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A new thread that starts from a message, from
/// [`MessageExt::create_thread`](super::MessageExt::create_thread); await it
/// for the thread.
#[must_use = "no thread is created until it is awaited"]
pub struct CreateMessageThread {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    message: MessageId,
    name: String,
    auto_archive: Option<ThreadAutoArchiveDuration>,
    slowmode: Option<Duration>,
    reason: Option<String>,
}

impl CreateMessageThread {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        channel: ChannelId,
        message: MessageId,
        name: String,
    ) -> Self {
        Self {
            http,
            gate,
            channel,
            message,
            name,
            auto_archive: None,
            slowmode: None,
            reason: None,
        }
    }

    /// How long after the last message the thread archives itself (hides
    /// from the channel list): one hour, one day, three days or a week.
    /// Discord's default is the channel's default, else one day.
    pub fn auto_archive(mut self, after: ThreadAutoArchiveDuration) -> Self {
        self.auto_archive = Some(after);
        self
    }

    /// How long members must wait between two messages in the thread, at
    /// most 6 hours, in whole seconds.
    pub fn slowmode(mut self, slowmode: Duration) -> Self {
        self.slowmode = Some(slowmode);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for CreateMessageThread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateMessageThread")
            .field("channel", &self.channel)
            .field("message", &self.message)
            .field("name", &self.name)
            .field("auto_archive", &self.auto_archive)
            .field("slowmode", &self.slowmode)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateMessageThread {
    type Output = Result<Thread>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Creates the thread.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name that is empty or
    /// longer than 100 characters or a slowmode of more than 6 hours; a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// lacks Create Public Threads; otherwise when Discord rejects it, for
    /// example because the message already has a thread.
    // discord: developers/resources/channel.mdx, "Start Thread from Message".
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            check_name(&self.name)?;
            let mut body = CreateThreadFromMessageRequest::new(self.name);
            if let Some(after) = self.auto_archive {
                body = body.auto_archive_duration(after);
            }
            if let Some(slowmode) = self.slowmode {
                body = body.rate_limit_per_user(slowmode_seconds(slowmode)?);
            }
            // discord: developers/topics/permissions.mdx, "Bitwise
            // Permission Flags" (CREATE_PUBLIC_THREADS: creating public and
            // announcement threads)
            let required = ChannelAction::Require(Permissions::CREATE_PUBLIC_THREADS);
            self.gate.channel(self.channel, required)?;
            let mut request =
                self.http
                    .api()
                    .create_thread_from_message(self.channel, self.message, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A new post in a forum or media channel: a thread with its first
/// message, from [`ChannelIdExt::create_post`](super::ChannelIdExt::create_post);
/// await it for the post's thread.
#[must_use = "no post is created until it is awaited"]
pub struct CreatePost {
    http: Http,
    outgoing: Option<Chain<point::Outgoing>>,
    gate: Gate,
    channel: ChannelId,
    name: String,
    message: Reply,
    tags: Vec<TagId>,
    auto_archive: Option<ThreadAutoArchiveDuration>,
    slowmode: Option<Duration>,
    reason: Option<String>,
}

impl CreatePost {
    pub(super) fn new(via: &impl AsHttp, channel: ChannelId, name: String) -> Self {
        Self {
            http: via.as_http().clone(),
            outgoing: outgoing_of(via),
            gate: Gate::of(via),
            channel,
            name,
            message: Reply::new(),
            tags: Vec::new(),
            auto_archive: None,
            slowmode: None,
            reason: None,
        }
    }

    /// The text of the first message, up to 2000 characters.
    pub fn content(mut self, content: impl Into<Str>) -> Self {
        self.message = self.message.content(content);
        self
    }

    /// Adds an embed to the first message, up to 10.
    pub fn embed(mut self, embed: impl Into<RichEmbed>) -> Self {
        self.message = self.message.embed(embed);
        self
    }

    /// Attaches a file to the first message: the images and videos of a
    /// media channel post go here.
    pub fn file(mut self, file: Upload) -> Self {
        self.message = self.message.file(file);
        self
    }

    /// Replaces the first message with `message`, a full [`Reply`] for
    /// what the shortcuts above do not cover: components, allowed
    /// mentions, flags. Of the flags only suppress embeds, suppress
    /// notifications and Components V2 are sent; text-to-speech is left
    /// out, and a poll is refused.
    pub fn message(mut self, message: impl Into<Reply>) -> Self {
        self.message = message.into();
        self
    }

    /// Applies the forum tag `tag` (an ID of the channel's
    /// `available_tags`) to the post, at most 5 tags in all. A channel
    /// that requires a tag refuses a post without one.
    pub fn tag(mut self, tag: TagId) -> Self {
        self.tags.push(tag);
        self
    }

    /// Replaces the tags applied so far with `tags`, at most 5 (repeats
    /// count once).
    pub fn tags(mut self, tags: impl IntoIterator<Item = TagId>) -> Self {
        self.tags = tags.into_iter().collect();
        self
    }

    /// How long after the last message the post archives itself (hides
    /// from the channel's list of active posts). Discord's default is
    /// the channel's default.
    pub fn auto_archive(mut self, after: ThreadAutoArchiveDuration) -> Self {
        self.auto_archive = Some(after);
        self
    }

    /// How long members must wait between two messages in the post, at
    /// most 6 hours, in whole seconds.
    pub fn slowmode(mut self, slowmode: Duration) -> Self {
        self.slowmode = Some(slowmode);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for CreatePost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreatePost")
            .field("channel", &self.channel)
            .field("name", &self.name)
            .field("message", &self.message)
            .field("tags", &self.tags)
            .field("auto_archive", &self.auto_archive)
            .field("slowmode", &self.slowmode)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreatePost {
    type Output = Result<Thread>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Creates the post with its first message, which passes the client's
    /// outgoing middleware before it is checked.
    ///
    /// # Errors
    ///
    /// The middleware's error when an outgoing middleware stopped the
    /// message (nothing is created then); a user error, before anything is sent, for a name that is empty or
    /// longer than 100 characters, a first message with nothing in it
    /// (no text, embed, component or file) or with a poll, more than 5
    /// tags or a slowmode of more than 6 hours; a validation error when
    /// the message breaks one of Discord's limits; a `MissingPermissions`
    /// user error when the preflight knows the bot cannot send messages
    /// in the channel; otherwise when Discord rejects it, for example in
    /// a channel that is not a forum or media channel, or without a tag
    /// in a channel that requires one.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Self {
                http,
                outgoing,
                gate,
                channel,
                name,
                message,
                tags,
                auto_archive,
                slowmode,
                reason,
            } = self;
            check_name(&name)?;
            let mut message =
                run_outgoing(outgoing.as_ref(), OutgoingKind::ChannelMessage, message).await?;
            // discord: developers/resources/channel.mdx, "Start Thread in
            // Forum or Media Channel": the message needs content, embeds,
            // sticker IDs, components or files; its params have no poll.
            if message.is_empty() {
                return Err(Error::user(
                    "A forum or media post needs a first message with text, an embed, a \
                     component or a file; set one on the post.",
                ));
            }
            if message.has_poll() {
                return Err(Error::user(
                    "The first message of a forum or media post cannot carry a poll; \
                     send the poll in the post afterwards.",
                ));
            }
            message.validate_for(&http)?;
            let tags = unique_tags(tags)?;
            let slowmode = slowmode.map(slowmode_seconds).transpose()?;
            // discord: same section: SEND_MESSAGES is needed,
            // CREATE_PUBLIC_THREADS is ignored.
            gate.channel(channel, ChannelAction::SendMessage)?;
            let files = message.take_files();
            let mut body =
                CreateForumThreadRequest::new(name, ForumThreadMessageRequest::from(message));
            if !tags.is_empty() {
                body = body.applied_tags(tags);
            }
            if let Some(after) = auto_archive {
                body = body.auto_archive_duration(after);
            }
            if let Some(slowmode) = slowmode {
                body = body.rate_limit_per_user(slowmode);
            }
            let mut request = http
                .api()
                .create_thread(channel, body.into())
                .post_files(&files);
            if let Some(reason) = &reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A change to a thread, from [`ChannelIdExt::archive`],
/// [`lock`](super::ChannelIdExt::lock),
/// [`unarchive`](super::ChannelIdExt::unarchive) or
/// [`edit_thread`](super::ChannelIdExt::edit_thread); await it for the
/// thread as it is afterwards. Only what is set changes.
///
/// [`ChannelIdExt::archive`]: super::ChannelIdExt::archive
#[must_use = "nothing changes until it is awaited"]
pub struct EditThread {
    http: Http,
    gate: Gate,
    thread: ChannelId,
    archived: Option<bool>,
    locked: Option<bool>,
    name: Option<String>,
    invitable: Option<bool>,
    auto_archive: Option<ThreadAutoArchiveDuration>,
    slowmode: Option<Duration>,
    tags: Option<Vec<TagId>>,
    /// Tags to add (`true`) or remove, in order.
    tag_changes: Vec<(TagId, bool)>,
    pinned: Option<bool>,
    reason: Option<String>,
}

impl EditThread {
    pub(super) fn new(http: Http, gate: Gate, thread: ChannelId) -> Self {
        Self {
            http,
            gate,
            thread,
            archived: None,
            locked: None,
            name: None,
            invitable: None,
            auto_archive: None,
            slowmode: None,
            tags: None,
            tag_changes: Vec::new(),
            pinned: None,
            reason: None,
        }
    }

    /// Archives (`true`) or unarchives (`false`) the thread. An archived
    /// thread is hidden from the channel list and takes no new messages
    /// or edits until it is unarchived; a new message from a member
    /// unarchives it unless it is [locked](Self::locked).
    pub fn archived(mut self, archived: bool) -> Self {
        self.archived = Some(archived);
        self
    }

    /// Locks (`true`) or unlocks (`false`) the thread. Only members with
    /// the Manage Threads permission can unarchive a locked thread or
    /// write in it.
    pub fn locked(mut self, locked: bool) -> Self {
        self.locked = Some(locked);
        self
    }

    /// Renames the thread (1 to 100 characters).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Whether members without Manage Threads can add other people to the
    /// thread; private threads only.
    pub fn invitable(mut self, invitable: bool) -> Self {
        self.invitable = Some(invitable);
        self
    }

    /// How long after the last message the thread archives itself.
    pub fn auto_archive(mut self, after: ThreadAutoArchiveDuration) -> Self {
        self.auto_archive = Some(after);
        self
    }

    /// How long members must wait between two messages, at most 6 hours;
    /// [`Duration::ZERO`] turns the slowmode off.
    pub fn slowmode(mut self, slowmode: Duration) -> Self {
        self.slowmode = Some(slowmode);
        self
    }

    /// Replaces the tags of a post in a forum or media channel with
    /// `tags`, at most 5 (repeats count once); an empty list removes them
    /// all. The tags are the IDs of the parent channel's
    /// `available_tags`. Changing them needs the Manage Threads
    /// permission unless the bot started the post.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, post: rda::model::id::ChannelId, solved: rda::model::id::TagId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// post.edit_thread(&ctx).tags([solved]).archived(true).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Modify Channel", "JSON
    // Params (Thread)": `applied_tags`, limited to 5.
    pub fn tags(mut self, tags: impl IntoIterator<Item = TagId>) -> Self {
        self.tags = Some(tags.into_iter().collect());
        self
    }

    /// Puts `tag` on a post in a forum or media channel and keeps its other
    /// tags. Look a tag up by its name with
    /// [`GuildChannel::tag_named`](rda_model::guild::GuildChannel::tag_named).
    ///
    /// Reads the post first, unless [`tags`](Self::tags) is set too.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, post: rda::model::id::ChannelId, open: rda::model::id::TagId, solved: rda::model::id::TagId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// post.edit_thread(&ctx).remove_tag(open).add_tag(solved).await?;
    /// # Ok(()) }
    /// ```
    pub fn add_tag(mut self, tag: TagId) -> Self {
        self.tag_changes.push((tag, true));
        self
    }

    /// Takes `tag` off a post in a forum or media channel and keeps its
    /// other tags. Reads the post first, unless [`tags`](Self::tags) is set
    /// too.
    pub fn remove_tag(mut self, tag: TagId) -> Self {
        self.tag_changes.push((tag, false));
        self
    }

    /// Pins (`true`) a post to the top of its forum or media channel, or
    /// unpins it (`false`). A channel has at most one pinned post. Needs the
    /// Manage Threads permission. Reads the post first, to keep its other
    /// flags.
    // discord: developers/resources/channel.mdx, "Modify Channel", "JSON
    // Params (Thread)": `flags`, "PINNED can only be set for threads in
    // forum and media channels".
    pub fn pinned(mut self, pinned: bool) -> Self {
        self.pinned = Some(pinned);
        self
    }

    /// The post as it is, when a change depends on it.
    async fn current(&self) -> Result<Option<(Vec<TagId>, ChannelFlags)>> {
        let needs_tags = !self.tag_changes.is_empty() && self.tags.is_none();
        if !needs_tags && self.pinned.is_none() {
            return Ok(None);
        }
        match self.http.api().get_channel(self.thread).await? {
            Channel::Thread(thread) => Ok(Some((
                thread.applied_tags.unwrap_or_default(),
                thread.flags,
            ))),
            _ => Err(Error::internal(
                "tags and pins are for posts in forum and media channels; this channel is no thread",
            )),
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditThread {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditThread")
            .field("thread", &self.thread)
            .field("archived", &self.archived)
            .field("locked", &self.locked)
            .field("name", &self.name)
            .field("invitable", &self.invitable)
            .field("auto_archive", &self.auto_archive)
            .field("slowmode", &self.slowmode)
            .field("tags", &self.tags)
            .field("tag_changes", &self.tag_changes)
            .field("pinned", &self.pinned)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditThread {
    type Output = Result<Channel>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name that is empty or
    /// longer than 100 characters, a slowmode of more than 6 hours or more
    /// than 5 tags; a `MissingPermissions` user error when the preflight
    /// knows the bot lacks Manage Threads and the change locks, unlocks or
    /// pins the thread or sets its slowmode; an internal error for tags or a pin on a channel that is no
    /// thread; otherwise when Discord rejects it: archiving or changing
    /// someone else's thread without Manage Threads, or changing an archived
    /// thread without unarchiving it in the same change.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = UpdateThreadRequest::new();
            if let Some(name) = &self.name {
                check_name(name)?;
            }
            if let Some(slowmode) = self.slowmode {
                body = body.rate_limit_per_user(slowmode_seconds(slowmode)?);
            }
            // discord: developers/resources/channel.mdx, "Modify Channel",
            // "JSON Params (Thread)" (`flags`: MANAGE_THREADS), and
            // developers/topics/threads.mdx: "Editing a thread to change
            // `rate_limit_per_user` or `locked` requires `MANAGE_THREADS`".
            if self.locked.is_some() || self.slowmode.is_some() || self.pinned.is_some() {
                let required = ChannelAction::Require(Permissions::MANAGE_THREADS);
                self.gate.channel(self.thread, required)?;
            }
            let (current_tags, mut flags) = self.current().await?.unwrap_or_default();
            if let Some(name) = self.name {
                body = body.name(name);
            }
            let changed = self.tags.is_some() || !self.tag_changes.is_empty();
            let mut tags = self.tags.unwrap_or(current_tags);
            for (tag, add) in self.tag_changes {
                tags.retain(|other| *other != tag);
                if add {
                    tags.push(tag);
                }
            }
            if changed {
                body = body.applied_tags(unique_tags(tags)?);
            }
            if let Some(pinned) = self.pinned {
                flags.set(ChannelFlags::PINNED, pinned);
                body = body.flags(flags);
            }
            if let Some(archived) = self.archived {
                body = body.archived(archived);
            }
            if let Some(locked) = self.locked {
                body = body.locked(locked);
            }
            if let Some(invitable) = self.invitable {
                body = body.invitable(invitable);
            }
            if let Some(after) = self.auto_archive {
                body = body.auto_archive_duration(after);
            }
            let mut request = self
                .http
                .api()
                .update_channel(self.thread, body.into())
                .idempotent();
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// The settings shared by [`CreateChannel`] and [`EditChannel`].
#[derive(Clone, Debug, Default)]
struct Settings {
    topic: Option<String>,
    nsfw: Option<bool>,
    slowmode: Option<Duration>,
    parent: Option<ChannelId>,
    position: Option<u32>,
}

/// Adds `target` with what `edit` makes to `list`, or merges it into the
/// entry `target` has there.
fn add_overwrite(
    list: &mut Vec<(OverwriteTarget, OverwriteEdit)>,
    target: OverwriteTarget,
    edit: impl FnOnce(OverwriteEdit) -> OverwriteEdit,
) {
    match list.iter_mut().find(|(other, _)| *other == target) {
        Some((_, existing)) => *existing = edit(*existing),
        None => list.push((target, edit(OverwriteEdit::new()))),
    }
}

/// A new guild channel, from
/// [`GuildIdExt::create_channel`](super::GuildIdExt::create_channel);
/// await it for the channel. A text channel unless another kind is set.
#[must_use = "no channel is created until it is awaited"]
pub struct CreateChannel {
    http: Http,
    gate: Gate,
    guild: GuildId,
    name: String,
    kind: ChannelType,
    settings: Settings,
    /// The settings only some channel types have.
    body: CreateGuildChannelRequest,
    /// Set once the channel exists.
    flags: ChannelFlags,
    /// The slowmode new threads start with.
    thread_slowmode: Option<Duration>,
    overwrites: Vec<(OverwriteTarget, OverwriteEdit)>,
    reason: Option<String>,
}

impl CreateChannel {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, name: String) -> Self {
        Self {
            http,
            gate,
            guild,
            body: CreateGuildChannelRequest::new(name.clone()),
            flags: ChannelFlags::empty(),
            name,
            kind: ChannelType::GuildText,
            settings: Settings::default(),
            thread_slowmode: None,
            overwrites: Vec::new(),
            reason: None,
        }
    }

    /// Creates a text channel (the default).
    pub fn text(self) -> Self {
        self.kind(ChannelType::GuildText)
    }

    /// Creates a voice channel.
    pub fn voice(self) -> Self {
        self.kind(ChannelType::GuildVoice)
    }

    /// Creates a category, which groups other channels (set as their
    /// [`parent`](Self::parent)).
    pub fn category(self) -> Self {
        self.kind(ChannelType::GuildCategory)
    }

    /// Creates an announcement channel, whose messages other servers can
    /// follow. Needs a Community server.
    pub fn announcement(self) -> Self {
        self.kind(ChannelType::GuildAnnouncement)
    }

    /// Creates a stage channel, for talks with an audience. Needs a
    /// Community server.
    pub fn stage(self) -> Self {
        self.kind(ChannelType::GuildStageVoice)
    }

    /// Creates a forum channel, where every post is a thread.
    pub fn forum(self) -> Self {
        self.kind(ChannelType::GuildForum)
    }

    /// Creates a media channel, a forum for posts with images and videos.
    pub fn media(self) -> Self {
        self.kind(ChannelType::GuildMedia)
    }

    /// Creates a channel of `kind`, for a kind this builder has no method
    /// for.
    pub fn kind(mut self, kind: ChannelType) -> Self {
        self.kind = kind;
        self
    }

    /// Puts the channel in the category `category`.
    pub fn parent(mut self, category: ChannelId) -> Self {
        self.settings.parent = Some(category);
        self
    }

    /// The channel's topic: up to 1024 characters, 4096 for forum and
    /// media channels.
    pub fn topic(mut self, topic: impl Into<String>) -> Self {
        self.settings.topic = Some(topic.into());
        self
    }

    /// Whether the channel is age-restricted.
    pub fn nsfw(mut self, nsfw: bool) -> Self {
        self.settings.nsfw = Some(nsfw);
        self
    }

    /// The channel's position in the channel list; channels with the same
    /// position are sorted by ID. Without it Discord puts the channel last
    /// in its category.
    pub fn position(mut self, position: u32) -> Self {
        self.settings.position = Some(position);
        self
    }

    /// How long members must wait between two messages, at most 6 hours,
    /// in whole seconds.
    pub fn slowmode(mut self, slowmode: Duration) -> Self {
        self.settings.slowmode = Some(slowmode);
        self
    }

    /// The most members a voice or stage channel holds; 0 for no limit.
    pub fn user_limit(mut self, limit: u32) -> Self {
        self.body = self.body.user_limit(limit);
        self
    }

    /// The bitrate of a voice or stage channel, in bits per second (at
    /// least 8000; the maximum depends on the server's boost level).
    pub fn bitrate(mut self, bitrate: u32) -> Self {
        self.body = self.body.bitrate(bitrate);
        self
    }

    /// The video quality of a voice or stage channel.
    // discord: developers/resources/guild.mdx, "Create Guild Channel", "JSON
    // Params", for this and the setters below.
    pub fn video_quality(mut self, quality: VideoQualityMode) -> Self {
        self.body = self.body.video_quality_mode(quality);
        self
    }

    /// The voice region of a voice or stage channel, by its ID; Discord
    /// picks one by itself unless this is set.
    pub fn rtc_region(mut self, region: impl Into<String>) -> Self {
        self.body = self.body.rtc_region(region.into());
        self
    }

    /// The tags of a [forum](Self::forum) or [media](Self::media) channel,
    /// at most 20.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, guild: rda::model::id::GuildId) -> rda::Result {
    /// use rda::ext::ForumTagDraft as Tag;
    /// use rda::prelude::*;
    ///
    /// guild
    ///     .create_channel(&ctx, "support")
    ///     .forum()
    ///     .available_tags([
    ///         Tag::new("Question"),
    ///         Tag::new("Solved").emoji("✅").moderated(true),
    ///     ])
    ///     .require_tag(true)
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn available_tags(
        mut self,
        tags: impl IntoIterator<Item = impl Into<ForumTagDraft>>,
    ) -> Self {
        let tags = tags.into_iter().map(|tag| tag.into().for_new());
        self.body = self.body.available_tags(tags);
        self
    }

    /// Whether every post of a forum or media channel must have a tag.
    /// Discord takes this for a channel that exists only, so it is set with
    /// a second request; when that one fails, a warning is logged.
    // discord: developers/resources/channel.mdx, "Channel Flags"
    // (REQUIRE_TAG).
    pub fn require_tag(mut self, required: bool) -> Self {
        self.flags.set(ChannelFlags::REQUIRE_TAG, required);
        self
    }

    /// The emoji on the reaction button of a forum or media channel's
    /// posts: a standard emoji (`"👍"`), or a custom one as its
    /// [`EmojiId`](rda_model::id::EmojiId) or as text (`<:name:id>`).
    pub fn default_reaction(mut self, emoji: impl Into<ReactionEmoji>) -> Self {
        let emoji = default_reaction(&emoji.into());
        self.body = self.body.default_reaction_emoji(emoji);
        self
    }

    /// How a forum or media channel orders its posts by default.
    pub fn default_sort_order(mut self, order: ThreadSortOrder) -> Self {
        self.body = self.body.default_sort_order(order);
        self
    }

    /// How a forum channel shows its posts by default.
    pub fn default_layout(mut self, layout: ForumLayout) -> Self {
        self.body = self.body.default_forum_layout(layout);
        self
    }

    /// After how much inactivity new threads in the channel archive
    /// themselves, unless their creator picks another time.
    pub fn default_auto_archive(mut self, after: ThreadAutoArchiveDuration) -> Self {
        self.body = self.body.default_auto_archive_duration(after);
        self
    }

    /// The [`slowmode`](Self::slowmode) new threads in the channel start
    /// with, at most 6 hours.
    pub fn thread_slowmode(mut self, slowmode: Duration) -> Self {
        self.thread_slowmode = Some(slowmode);
        self
    }

    /// Sets `target`'s permission overwrite in the new channel: `edit` gets
    /// an empty [`OverwriteEdit`] and returns it with the permissions to
    /// allow and deny (inheriting is the default for a new channel). A
    /// second call for the same target is merged into the first.
    ///
    /// The bot can only allow or deny permissions it has itself, and only
    /// administrators can set Manage Roles in an overwrite.
    pub fn overwrite(
        mut self,
        target: impl Into<OverwriteTarget>,
        edit: impl FnOnce(OverwriteEdit) -> OverwriteEdit,
    ) -> Self {
        add_overwrite(&mut self.overwrites, target.into(), edit);
        self
    }

    /// Gives the new channel the overwrites of another one, such as those of
    /// its category: a channel created with overwrites has exactly these, so
    /// a private ticket in a staff category needs both the category's and
    /// its own.
    ///
    /// Each overwrite is merged into what was set for its target before, and
    /// later calls of [`overwrite`](Self::overwrite) change these. The bot
    /// can only pass on permissions it has itself.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::ext::{CreateChannel, GuildIdExt as _};
    /// use rda::model::guild::GuildChannel;
    /// use rda::model::id::UserId;
    /// use rda::model::permissions::Permissions;
    /// use rda::prelude::Ctx;
    ///
    /// fn ticket(ctx: &Ctx, category: &GuildChannel, user: UserId) -> rda::Result<CreateChannel> {
    ///     let guild = ctx.guild_id()?;
    ///     let channel = guild
    ///         .create_channel(ctx, "ticket")
    ///         .parent(category.id)
    ///         .overwrites(category.permission_overwrites.iter().flatten())
    ///         .overwrite(user, |edit| edit.allow(Permissions::VIEW_CHANNEL));
    ///     Ok(channel)
    /// }
    /// # let _ = ticket;
    /// ```
    pub fn overwrites<'a>(
        self,
        overwrites: impl IntoIterator<Item = &'a ChannelPermissionOverwrite>,
    ) -> Self {
        overwrites.into_iter().fold(self, |channel, overwrite| {
            match OverwriteTarget::of(overwrite) {
                Some(target) => channel.overwrite(target, |edit| {
                    edit.allow(overwrite.allow).deny(overwrite.deny)
                }),
                None => channel,
            }
        })
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for CreateChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateChannel")
            .field("guild", &self.guild)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("settings", &self.settings)
            .field("body", &self.body)
            .field("thread_slowmode", &self.thread_slowmode)
            .field("overwrites", &self.overwrites)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateChannel {
    type Output = Result<GuildChannel>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Creates the channel.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name that is empty or
    /// longer than 100 characters or a slowmode of more than 6 hours; a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Channels (in the [parent](CreateChannel::parent)
    /// category when one is set, else in the guild); otherwise when
    /// Discord rejects it: an overwrite with a permission the bot lacks, a
    /// kind the server cannot have, or the server's channel limit.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            check_name(&self.name)?;
            let mut body = self.body.kind(self.kind);
            if let Some(slowmode) = self.thread_slowmode {
                body = body.default_thread_rate_limit_per_user(slowmode_seconds(slowmode)?);
            }
            let Settings {
                topic,
                nsfw,
                slowmode,
                parent,
                position,
            } = self.settings;
            if let Some(slowmode) = slowmode {
                body = body.rate_limit_per_user(slowmode_seconds(slowmode)?);
            }
            // discord: developers/resources/guild.mdx, "Create Guild
            // Channel" (MANAGE_CHANNELS).
            match parent {
                Some(parent) => self
                    .gate
                    .channel(parent, ChannelAction::Require(Permissions::MANAGE_CHANNELS))?,
                None => self.gate.guild(self.guild, Permissions::MANAGE_CHANNELS)?,
            }
            if let Some(parent) = parent {
                body = body.parent_id(parent);
            }
            if let Some(topic) = topic {
                body = body.topic(topic);
            }
            if let Some(nsfw) = nsfw {
                body = body.nsfw(nsfw);
            }
            if let Some(position) = position {
                body = body.position(position.into());
            }
            if !self.overwrites.is_empty() {
                body = body.permission_overwrites(self.overwrites.iter().map(|(target, edit)| {
                    let merged = edit.apply(Permissions::empty(), Permissions::empty());
                    ChannelPermissionOverwriteRequest::new(target.id(), target.kind())
                        .allow(merged.allow)
                        .deny(merged.deny)
                }));
            }
            let mut request = self.http.api().create_guild_channel(self.guild, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            let created = request.await?;
            Ok(with_flags(&self.http, created, self.flags, self.reason.as_deref()).await)
        })
    }
}

/// Sets `flags` on `channel`, which was just created: Discord ignores the
/// flags in the request that creates one (tried against the API). A failure
/// is logged, since an error would hide that the channel exists.
pub(super) async fn with_flags(
    http: &Http,
    channel: GuildChannel,
    flags: ChannelFlags,
    reason: Option<&str>,
) -> GuildChannel {
    if channel.flags.contains(flags) {
        return channel;
    }
    let body = UpdateGuildChannelRequest::new().flags(channel.flags | flags);
    let mut request = http
        .api()
        .update_channel(channel.id, body.into())
        .idempotent();
    if let Some(reason) = reason {
        request = request.reason(reason);
    }
    match request.await {
        Ok(Channel::Guild(changed)) => changed,
        Ok(_) => channel,
        Err(error) => {
            tracing::warn!(channel = %channel.id, %error, "a new channel did not get its flags");
            channel
        }
    }
}

/// A change to a guild channel, from
/// [`ChannelIdExt::edit`](super::ChannelIdExt::edit); await it for the
/// channel as it is afterwards. Only what is set changes.
#[must_use = "nothing changes until it is awaited"]
pub struct EditChannel {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    name: Option<String>,
    settings: Settings,
    /// Take the channel out of its category (`parent_id: null`).
    clear_parent: bool,
    /// The settings only some channel types have.
    body: UpdateGuildChannelRequest,
    /// The slowmode new threads start with.
    thread_slowmode: Option<Duration>,
    require_tag: Option<bool>,
    /// Start from no overwrites and not from those the channel has.
    clear_overwrites: bool,
    overwrites: Vec<(OverwriteTarget, OverwriteEdit)>,
    reason: Option<String>,
}

impl EditChannel {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId) -> Self {
        Self {
            http,
            gate,
            channel,
            name: None,
            settings: Settings::default(),
            clear_parent: false,
            body: UpdateGuildChannelRequest::new(),
            thread_slowmode: None,
            require_tag: None,
            clear_overwrites: false,
            overwrites: Vec::new(),
            reason: None,
        }
    }

    /// Renames the channel (1 to 100 characters).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// The channel's topic: up to 1024 characters, 4096 for forum and
    /// media channels; an empty topic removes it.
    pub fn topic(mut self, topic: impl Into<String>) -> Self {
        self.settings.topic = Some(topic.into());
        self
    }

    /// Whether the channel is age-restricted.
    pub fn nsfw(mut self, nsfw: bool) -> Self {
        self.settings.nsfw = Some(nsfw);
        self
    }

    /// How long members must wait between two messages, at most 6 hours;
    /// [`Duration::ZERO`] turns the slowmode off.
    pub fn slowmode(mut self, slowmode: Duration) -> Self {
        self.settings.slowmode = Some(slowmode);
        self
    }

    /// Moves the channel into the category `category`. Overrides an
    /// earlier [`clear_parent`](Self::clear_parent).
    pub fn parent(mut self, category: ChannelId) -> Self {
        self.settings.parent = Some(category);
        self.clear_parent = false;
        self
    }

    /// Takes the channel out of its category, to the top level of the
    /// channel list. Overrides an earlier [`parent`](Self::parent).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// channel.edit(&ctx).clear_parent().reason("Archive category removed").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Modify Channel", "JSON
    // Params (Guild channel)": `parent_id` is `?snowflake`, null removes it.
    pub fn clear_parent(mut self) -> Self {
        self.settings.parent = None;
        self.clear_parent = true;
        self
    }

    /// The channel's raw position in the channel list. Discord does not
    /// shift the other channels; to move a channel relative to another,
    /// use [`ChannelIdExt::set_position`](super::ChannelIdExt::set_position).
    pub fn position(mut self, position: u32) -> Self {
        self.settings.position = Some(position);
        self
    }

    /// A voice or stage channel's sound quality in bits per second: 8000 up
    /// to the server's limit
    /// ([`max_bitrate`](rda_model::user::PremiumGuildTier::max_bitrate)),
    /// at most 64000 for stage channels.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// channel.edit(&ctx).bitrate(96_000).user_limit(5).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Modify Channel", "JSON
    // Params (Guild channel)", for this and the setters below.
    pub fn bitrate(mut self, bits_per_second: u32) -> Self {
        self.body = self.body.bitrate(bits_per_second);
        self
    }

    /// How many users fit in a voice channel (up to 99) or a stage channel
    /// (up to 10,000); 0 for no limit.
    pub fn user_limit(mut self, users: u32) -> Self {
        self.body = self.body.user_limit(users);
        self
    }

    /// The video quality of a voice or stage channel.
    pub fn video_quality(mut self, quality: VideoQualityMode) -> Self {
        self.body = self.body.video_quality_mode(quality);
        self
    }

    /// The voice region of a voice or stage channel, by its ID; Discord
    /// picks one by itself unless this is set.
    pub fn rtc_region(mut self, region: impl Into<String>) -> Self {
        self.body = self.body.rtc_region(region.into());
        self
    }

    /// Lets Discord pick the voice region again.
    pub fn automatic_rtc_region(mut self) -> Self {
        self.body = self.body.clear_rtc_region();
        self
    }

    /// Replaces the tags of a forum or media channel with `tags`, at most
    /// 20. A tag of the channel that is left out is removed from its posts,
    /// so pass the ones to keep too: a `&ForumTag` stands for itself.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, forum: rda::model::guild::GuildChannel) -> rda::Result {
    /// use rda::ext::ForumTagDraft;
    /// use rda::prelude::*;
    ///
    /// let kept = forum.available_tags.iter().flatten().map(ForumTagDraft::from);
    /// let new = ForumTagDraft::new("Solved").emoji("✅").moderated(true);
    /// forum.id.edit(&ctx).available_tags(kept.chain([new])).await?;
    /// # Ok(()) }
    /// ```
    pub fn available_tags(
        mut self,
        tags: impl IntoIterator<Item = impl Into<ForumTagDraft>>,
    ) -> Self {
        let tags = tags.into_iter().map(|tag| tag.into().for_edit());
        self.body = self.body.available_tags(tags);
        self
    }

    /// The emoji on the reaction button of a forum or media channel's
    /// posts: a standard emoji (`"👍"`), or a custom one as its
    /// [`EmojiId`](rda_model::id::EmojiId) or as text (`<:name:id>`).
    pub fn default_reaction(mut self, emoji: impl Into<ReactionEmoji>) -> Self {
        let emoji = default_reaction(&emoji.into());
        self.body = self.body.default_reaction_emoji(emoji);
        self
    }

    /// Removes the reaction button's emoji.
    pub fn clear_default_reaction(mut self) -> Self {
        self.body = self.body.clear_default_reaction_emoji();
        self
    }

    /// How a forum or media channel orders its posts by default.
    pub fn default_sort_order(mut self, order: ThreadSortOrder) -> Self {
        self.body = self.body.default_sort_order(order);
        self
    }

    /// How a forum channel shows its posts by default.
    pub fn default_layout(mut self, layout: ForumLayout) -> Self {
        self.body = self.body.default_forum_layout(layout);
        self
    }

    /// After how much inactivity new threads in the channel archive
    /// themselves, unless their creator picks another time.
    pub fn default_auto_archive(mut self, after: ThreadAutoArchiveDuration) -> Self {
        self.body = self.body.default_auto_archive_duration(after);
        self
    }

    /// The [`slowmode`](Self::slowmode) new threads in the channel start
    /// with, at most 6 hours. Existing threads keep theirs.
    pub fn thread_slowmode(mut self, slowmode: Duration) -> Self {
        self.thread_slowmode = Some(slowmode);
        self
    }

    /// Whether every new post of a forum or media channel must have a tag.
    /// The channel is fetched first, to keep its other flags.
    // discord: developers/resources/channel.mdx, "Channel Flags"
    // (REQUIRE_TAG).
    pub fn require_tag(mut self, required: bool) -> Self {
        self.require_tag = Some(required);
        self
    }

    /// Turns an announcement channel into a text channel.
    pub fn text(mut self) -> Self {
        self.body = self.body.kind(ChannelType::GuildText);
        self
    }

    /// Turns a text channel into an announcement channel, whose messages
    /// other servers can follow. Needs a Community server. These two are the
    /// only types a channel can change between.
    pub fn announcement(mut self) -> Self {
        self.body = self.body.kind(ChannelType::GuildAnnouncement);
        self
    }

    /// Changes `target`'s permission overwrite: `edit` gets an empty
    /// [`OverwriteEdit`] and returns it with the permissions to allow, deny
    /// and inherit; the ones it does not name stay as they are. Call it for
    /// each role and member to change, and all go out in one request with
    /// one audit log entry.
    ///
    /// The channel is fetched first, since Discord takes only the full list.
    /// A change somebody else makes to the overwrites in between is lost; for
    /// one role or member, [`edit_overwrite`] has a smaller window. Needs the
    /// Manage Roles permission as well, and the bot can only allow or deny
    /// permissions it has itself.
    ///
    /// [`edit_overwrite`]: super::ChannelIdExt::edit_overwrite
    ///
    /// # Examples
    ///
    /// Only staff and the ticket's owner see the channel:
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId, staff: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let everyone = ctx.guild_id()?.everyone_role();
    /// channel
    ///     .edit(&ctx)
    ///     .overwrite(everyone, |edit| edit.deny(Permissions::VIEW_CHANNEL))
    ///     .overwrite(staff, |edit| edit.allow(Permissions::VIEW_CHANNEL))
    ///     .overwrite(ctx.user_id(), |edit| edit.allow(Permissions::VIEW_CHANNEL))
    ///     .await?;
    /// # Ok(()) }
    /// ```
    pub fn overwrite(
        mut self,
        target: impl Into<OverwriteTarget>,
        edit: impl FnOnce(OverwriteEdit) -> OverwriteEdit,
    ) -> Self {
        add_overwrite(&mut self.overwrites, target.into(), edit);
        self
    }

    /// Removes every permission overwrite the channel has, so it gives what
    /// the roles give. The ones set with [`overwrite`](Self::overwrite),
    /// before or after this, are the only ones it has then. Needs the Manage
    /// Roles permission as well.
    ///
    /// To take over those of the category, use
    /// [`sync_overwrites`](super::ChannelIdExt::sync_overwrites).
    pub fn clear_overwrites(mut self) -> Self {
        self.clear_overwrites = true;
        self
    }

    /// The full list of overwrites to send, from the `current` ones.
    fn merged_overwrites(
        &self,
        current: Option<&GuildChannel>,
    ) -> Vec<ChannelPermissionOverwriteRequest> {
        let request = |id, kind, allow, deny| {
            ChannelPermissionOverwriteRequest::new(id, kind)
                .allow(allow)
                .deny(deny)
        };
        let none = (Permissions::empty(), Permissions::empty());
        let present = || {
            let list = current.and_then(|channel| channel.permission_overwrites.as_ref());
            list.into_iter().flatten()
        };
        let mut all: Vec<_> = present()
            .filter(|old| {
                let changed = |(target, _): &(OverwriteTarget, _)| {
                    target.id() == old.id && target.kind() == old.kind
                };
                !self.overwrites.iter().any(changed)
            })
            .map(|old| request(old.id, old.kind, old.allow, old.deny))
            .collect();
        for (target, edit) in &self.overwrites {
            let old = present().find(|old| old.id == target.id() && old.kind == target.kind());
            let (allow, deny) = old.map_or(none, |old| (old.allow, old.deny));
            let merged = edit.apply(allow, deny);
            if !merged.is_empty() {
                all.push(request(
                    target.id(),
                    target.kind(),
                    merged.allow,
                    merged.deny,
                ));
            }
        }
        all
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditChannel")
            .field("channel", &self.channel)
            .field("name", &self.name)
            .field("settings", &self.settings)
            .field("clear_parent", &self.clear_parent)
            .field("body", &self.body)
            .field("thread_slowmode", &self.thread_slowmode)
            .field("require_tag", &self.require_tag)
            .field("clear_overwrites", &self.clear_overwrites)
            .field("overwrites", &self.overwrites)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditChannel {
    type Output = Result<Channel>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name that is empty or
    /// longer than 100 characters or a slowmode of more than 6 hours; a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Channels in the channel (or Manage Roles, when the
    /// overwrites change); otherwise when Discord rejects a request, for
    /// example for a topic that is too long or a parent that is not a
    /// category.
    fn into_future(mut self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = self.body.clone();
            if let Some(name) = self.name.take() {
                check_name(&name)?;
                body = body.name(name);
            }
            let Settings {
                topic,
                nsfw,
                slowmode,
                parent,
                position,
            } = std::mem::take(&mut self.settings);
            if let Some(slowmode) = slowmode {
                body = body.rate_limit_per_user(slowmode_seconds(slowmode)?);
            }
            if let Some(slowmode) = self.thread_slowmode {
                body = body.default_thread_rate_limit_per_user(slowmode_seconds(slowmode)?);
            }
            // discord: developers/resources/channel.mdx, "Modify Channel",
            // "JSON Params (Guild channel)" (MANAGE_CHANNELS, and
            // MANAGE_ROLES to change overwrites).
            let new_overwrites = self.clear_overwrites || !self.overwrites.is_empty();
            let mut required = Permissions::MANAGE_CHANNELS;
            if new_overwrites {
                required |= Permissions::MANAGE_ROLES;
            }
            self.gate
                .channel(self.channel, ChannelAction::Require(required))?;
            let merges = !self.clear_overwrites && !self.overwrites.is_empty();
            let current = if merges || self.require_tag.is_some() {
                match self.http.api().get_channel(self.channel).await? {
                    Channel::Guild(channel) => Some(channel),
                    _ => {
                        return Err(Error::user(
                            "Only a server's channel has overwrites and required tags, not a \
                             thread or a direct message.",
                        ));
                    }
                }
            } else {
                None
            };
            if new_overwrites {
                let current = current.as_ref().filter(|_| merges);
                body = body.permission_overwrites(self.merged_overwrites(current));
            }
            if let (Some(required), Some(current)) = (self.require_tag, &current) {
                let mut flags = current.flags;
                flags.set(ChannelFlags::REQUIRE_TAG, required);
                body = body.flags(flags);
            }
            if let Some(topic) = topic {
                body = body.topic(topic);
            }
            if let Some(nsfw) = nsfw {
                body = body.nsfw(nsfw);
            }
            if let Some(parent) = parent {
                body = body.parent_id(parent);
            } else if self.clear_parent {
                body = body.clear_parent_id();
            }
            if let Some(position) = position {
                body = body.position(position.into());
            }
            let mut request = self
                .http
                .api()
                .update_channel(self.channel, body.into())
                .idempotent();
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A channel deletion, from
/// [`ChannelIdExt::delete`](super::ChannelIdExt::delete); await it for
/// the deleted channel.
#[must_use = "nothing is deleted until it is awaited"]
pub struct DeleteChannel {
    http: Http,
    channel: ChannelId,
    reason: Option<String>,
}

impl DeleteChannel {
    pub(super) fn new(http: Http, channel: ChannelId) -> Self {
        Self {
            http,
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

impl fmt::Debug for DeleteChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteChannel")
            .field("channel", &self.channel)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for DeleteChannel {
    type Output = Result<Channel>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Deletes the channel.
    ///
    /// # Errors
    ///
    /// When Discord rejects it: missing Manage Channels (Manage Threads for
    /// a thread), or a channel a Community server needs (its rules and
    /// community updates channels).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut request = self.http.api().delete_channel(self.channel);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}
