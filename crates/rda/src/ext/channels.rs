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
    ChannelPermissionOverwriteRequest, CreateGuildChannelRequest, DefaultReactionEmojiRequest,
    UpdateGuildChannelRequest,
};
use rda_http::client::Http;
use rda_model::channel::{
    Channel, ChannelPermissionOverwrite, ChannelType, ForumLayout, ThreadAutoArchiveDuration,
    ThreadSortOrder, VideoQualityMode,
};
use rda_model::flags::ChannelFlags;
use rda_model::guild::GuildChannel;
use rda_model::id::{ChannelId, GuildId, TagId};
use rda_model::limits;
use rda_model::message::ReactionEmoji;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;

use super::{ForumTagDraft, Gate, whole_seconds};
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
pub(super) fn unique_tags(tags: Vec<TagId>) -> Result<Vec<TagId>> {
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
pub(super) fn slowmode_seconds(slowmode: Duration) -> Result<i64> {
    if slowmode > SLOWMODE_MAX {
        return Err(Error::user(
            "A slowmode is at most 6 hours (21600 seconds); choose a shorter one.",
        ));
    }
    Ok(whole_seconds(slowmode))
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
