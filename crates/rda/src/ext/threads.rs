//! Creating and editing threads and posts.

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    CreateForumThreadRequest, CreateTextThreadRequest, CreateThreadFromMessageRequest,
    ForumThreadMessageRequest, RichEmbed, UpdateThreadRequest,
};
use rda_http::builders::Reply;
use rda_http::builders::upload::Upload;
use rda_http::client::Http;
use rda_model::channel::{Channel, ChannelType, Thread, ThreadAutoArchiveDuration};
use rda_model::flags::ChannelFlags;
use rda_model::id::{ChannelId, MessageId, TagId};
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;
use rda_model::str::Str;

use super::channels::{check_name, slowmode_seconds, unique_tags};
use super::{Gate, outgoing_of, run_outgoing};
use crate::error::{Error, Result};
use crate::ext::AsHttp;
use crate::middleware::{Chain, OutgoingKind, point};

/// A new thread without a starter message, from
/// [`ChannelIdExt::create_thread`](crate::ext::ChannelIdExt::create_thread);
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
/// [`MessageExt::create_thread`](crate::ext::MessageExt::create_thread); await it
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
/// message, from [`ChannelIdExt::create_post`](crate::ext::ChannelIdExt::create_post);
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
    /// message (nothing is created then); a user error, before anything is
    /// sent, for a name that is empty or longer than 100 characters, a
    /// first message with nothing in it (no text, embed, component or file)
    /// or with a poll, more than 5 tags or a slowmode of more than 6 hours;
    /// a validation error when the message breaks one of Discord's limits; a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// cannot send messages in the channel; otherwise when Discord rejects it, for example in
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
/// [`lock`](crate::ext::ChannelIdExt::lock),
/// [`unarchive`](crate::ext::ChannelIdExt::unarchive) or
/// [`edit_thread`](crate::ext::ChannelIdExt::edit_thread); await it for the
/// thread as it is afterwards. Only what is set changes.
///
/// [`ChannelIdExt::archive`]: crate::ext::ChannelIdExt::archive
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
