//! Channel and thread builders from [`ChannelIdExt`] and [`GuildIdExt`]:
//! purging messages, creating, editing and deleting channels, creating and
//! editing threads and forum posts.
//!
//! [`ChannelIdExt`]: super::ChannelIdExt
//! [`GuildIdExt`]: super::GuildIdExt

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    BaseCreateMessageCreateRequest, BulkDeleteMessagesRequest, ChannelPermissionOverwriteRequest,
    CreateForumThreadRequest, CreateGuildChannelRequest, CreateTextThreadWithoutMessageRequest,
    RichEmbed, UpdateDefaultReactionEmojiRequest, UpdateGuildChannelRequestPartial,
    UpdateThreadRequestPartial, UpdateThreadTagRequest,
};
use rda_http::builders::Reply;
use rda_http::builders::upload::Upload;
use rda_http::client::Http;
use rda_model::channel::{
    Channel, ChannelType, CreatedThread, ForumLayout, ThreadAutoArchiveDuration, ThreadSortOrder,
    VideoQualityMode,
};
use rda_model::guild::GuildChannel;
use rda_model::id::{ChannelId, GuildId, MessageId, TagId};
use rda_model::limits;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;
use rda_model::str::Str;

use super::{BULK_DELETE_MAX, Gate, bulk_delete_cutoff, whole_seconds};
use crate::error::{Error, Result};
use crate::helpers::overwrites::{OverwriteEdit, OverwriteTarget};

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

/// Deletes the most recent messages of a channel, from
/// [`ChannelIdExt::purge`](super::ChannelIdExt::purge); await it for how
/// many were deleted.
#[must_use = "nothing is deleted until it is awaited"]
pub struct Purge {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    count: usize,
    reason: Option<String>,
}

impl Purge {
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId, count: usize) -> Self {
        Self {
            http,
            gate,
            channel,
            count,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for Purge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Purge")
            .field("channel", &self.channel)
            .field("count", &self.count)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for Purge {
    type Output = Result<usize>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Fetches the messages newest first and deletes them, 100 per bulk
    /// request, stopping at the first message older than two weeks.
    /// Returns how many messages were deleted.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Messages or Read Message History in the channel;
    /// otherwise when a request fails (batches deleted before it stay
    /// deleted).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Self {
                http,
                gate,
                channel,
                count,
                reason,
            } = self;
            if count == 0 {
                return Ok(0);
            }
            // discord: developers/resources/message.mdx, "Get Channel
            // Messages" (READ_MESSAGE_HISTORY) and "Bulk Delete Messages"
            // (MANAGE_MESSAGES).
            let required = Permissions::MANAGE_MESSAGES | Permissions::READ_MESSAGE_HISTORY;
            gate.channel(channel, ChannelAction::Require(required))?;
            let cutoff = bulk_delete_cutoff(&http);
            let mut recent: Vec<MessageId> = Vec::new();
            let mut messages = http.channel_messages(channel).limit(count);
            while let Some(message) = messages.next().await {
                let id = message?.id;
                // Newest first: every message after this one is older too.
                if id.created_at().as_unix_millis() <= cutoff {
                    break;
                }
                recent.push(id);
            }
            let reason = reason.as_deref();
            for batch in recent.chunks(BULK_DELETE_MAX) {
                match batch {
                    [single] => {
                        let mut request = http.api().delete_message(channel, *single);
                        if let Some(reason) = reason {
                            request = request.reason(reason);
                        }
                        request.await?;
                    }
                    _ => {
                        let body = BulkDeleteMessagesRequest::new(batch.iter().copied());
                        let mut request = http.api().bulk_delete_messages(channel, body);
                        if let Some(reason) = reason {
                            request = request.reason(reason);
                        }
                        request.await?;
                    }
                }
            }
            Ok(recent.len())
        })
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
    kind: ChannelType,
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
            kind: ChannelType::PublicThread,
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
        self.kind = ChannelType::PrivateThread;
        self
    }

    /// Makes it an announcement thread, the kind of public thread an
    /// announcement channel has.
    pub fn announcement(mut self) -> Self {
        self.kind = ChannelType::AnnouncementThread;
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
    type Output = Result<CreatedThread>;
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
            let required = if self.kind == ChannelType::PrivateThread {
                Permissions::CREATE_PRIVATE_THREADS
            } else {
                Permissions::CREATE_PUBLIC_THREADS
            };
            // discord: developers/resources/channel.mdx, "Start Thread
            // without Message": `type` defaults to PRIVATE_THREAD, so it is
            // always sent.
            let mut body = CreateTextThreadWithoutMessageRequest::new(self.name).kind(self.kind);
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

/// A new post in a forum or media channel: a thread with its first
/// message, from [`ChannelIdExt::create_post`](super::ChannelIdExt::create_post);
/// await it for the post's thread.
#[must_use = "no post is created until it is awaited"]
pub struct CreatePost {
    http: Http,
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
    pub(super) fn new(http: Http, gate: Gate, channel: ChannelId, name: String) -> Self {
        Self {
            http,
            gate,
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
    type Output = Result<CreatedThread>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Creates the post with its first message.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name that is empty or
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
                gate,
                channel,
                name,
                mut message,
                tags,
                auto_archive,
                slowmode,
                reason,
            } = self;
            check_name(&name)?;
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
                CreateForumThreadRequest::new(BaseCreateMessageCreateRequest::from(message), name);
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
    /// knows the bot lacks Manage Threads and the change locks the thread; otherwise
    /// when Discord rejects it: archiving or changing someone else's
    /// thread without Manage Threads, or changing an archived thread
    /// without unarchiving it in the same change.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = UpdateThreadRequestPartial::new();
            if let Some(name) = self.name {
                check_name(&name)?;
                body = body.name(name);
            }
            if let Some(slowmode) = self.slowmode {
                body = body.rate_limit_per_user(slowmode_seconds(slowmode)?);
            }
            if let Some(tags) = self.tags {
                body = body.applied_tags(unique_tags(tags)?);
            }
            // discord: developers/resources/channel.mdx, "Modify Channel",
            // "JSON Params (Thread)" (`locked`: MANAGE_THREADS).
            if self.locked == Some(true) {
                let required = ChannelAction::Require(Permissions::MANAGE_THREADS);
                self.gate.channel(self.thread, required)?;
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
            let mut request = self.http.api().update_channel(self.thread, body.into());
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
    user_limit: Option<u32>,
    bitrate: Option<u32>,
    overwrites: Vec<(OverwriteTarget, OverwriteEdit)>,
    reason: Option<String>,
}

impl CreateChannel {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, name: String) -> Self {
        Self {
            http,
            gate,
            guild,
            name,
            kind: ChannelType::GuildText,
            settings: Settings::default(),
            user_limit: None,
            bitrate: None,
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
        self.user_limit = Some(limit);
        self
    }

    /// The bitrate of a voice or stage channel, in bits per second (at
    /// least 8000; the maximum depends on the server's boost level).
    pub fn bitrate(mut self, bitrate: u32) -> Self {
        self.bitrate = Some(bitrate);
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
        let target = target.into();
        match self
            .overwrites
            .iter_mut()
            .find(|(other, _)| *other == target)
        {
            Some((_, existing)) => *existing = edit(*existing),
            None => self.overwrites.push((target, edit(OverwriteEdit::new()))),
        }
        self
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
            .field("user_limit", &self.user_limit)
            .field("bitrate", &self.bitrate)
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
            let mut body = CreateGuildChannelRequest::new(self.name).kind(self.kind);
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
            if let Some(limit) = self.user_limit {
                body = body.user_limit(limit.into());
            }
            if let Some(bitrate) = self.bitrate {
                body = body.bitrate(bitrate.into());
            }
            if !self.overwrites.is_empty() {
                body = body.permission_overwrites(self.overwrites.iter().map(|(target, edit)| {
                    let merged = edit.apply(Permissions::empty(), Permissions::empty());
                    ChannelPermissionOverwriteRequest::new(target.id())
                        .kind(target.kind())
                        .allow(merged.allow)
                        .deny(merged.deny)
                }));
            }
            let mut request = self.http.api().create_guild_channel(self.guild, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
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
    body: UpdateGuildChannelRequestPartial,
    /// The slowmode new threads start with.
    thread_slowmode: Option<Duration>,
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
            body: UpdateGuildChannelRequestPartial::new(),
            thread_slowmode: None,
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
        self.body = self.body.bitrate(bits_per_second.into());
        self
    }

    /// How many users fit in a voice channel (up to 99) or a stage channel
    /// (up to 10,000); 0 for no limit.
    pub fn user_limit(mut self, users: u32) -> Self {
        self.body = self.body.user_limit(users.into());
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
    /// 20. Give an existing tag its ID (`tag.id`), or its posts lose it.
    pub fn available_tags(
        mut self,
        tags: impl IntoIterator<Item = UpdateThreadTagRequest>,
    ) -> Self {
        self.body = self.body.available_tags(tags);
        self
    }

    /// The emoji on the reaction button of a forum or media channel's
    /// posts.
    pub fn default_reaction(mut self, emoji: UpdateDefaultReactionEmojiRequest) -> Self {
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
    /// lacks Manage Channels in the channel; otherwise when Discord
    /// rejects it, for example for a topic that is too long or a parent
    /// that is not a category.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = self.body;
            if let Some(name) = self.name {
                check_name(&name)?;
                body = body.name(name);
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
            if let Some(slowmode) = self.thread_slowmode {
                body = body.default_thread_rate_limit_per_user(slowmode_seconds(slowmode)?);
            }
            // discord: developers/resources/channel.mdx, "Modify Channel",
            // "JSON Params (Guild channel)" (MANAGE_CHANNELS).
            let required = ChannelAction::Require(Permissions::MANAGE_CHANNELS);
            self.gate.channel(self.channel, required)?;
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
            let mut request = self.http.api().update_channel(self.channel, body.into());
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
