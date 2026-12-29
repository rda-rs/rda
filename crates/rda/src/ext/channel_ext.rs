//! Methods on channel IDs.

use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_http::paginate::ChannelMessages;
use rda_model::channel::{Channel, StageInstance};
use rda_model::id::{ChannelId, MessageId, SoundboardSoundId, UserId};
use rda_model::invite::Invite;
use rda_model::message::{Message, MessageType};
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;
use rda_model::webhook::Webhook;

use super::channel_actions::{DeleteOverwrite, FollowChannel, SetVoiceStatus};
use super::channels::{DeleteChannel, EditChannel};
use super::clone_channel::{CloneChannel, SyncOverwrites};
use super::invites::CreateInvite;
use super::message_actions::BulkDelete;
use super::purge::Purge;
use super::soundboard::SendSoundboardSound;
use super::stage::{CreateStageInstance, DeleteStageInstance, EditStageInstance};
use super::threads::{CreatePost, CreateThread, EditThread};
use super::webhooks::CreateWebhook;
use super::{AsHttp, Gate, SendMessage, To, message_if_there};
use crate::error::{Error, Result};
use crate::helpers::overwrites::EditOverwrite;
use crate::helpers::positions::SetChannelPosition;

/// Methods on [`ChannelId`].
///
/// Only RDA implements this trait.
pub trait ChannelIdExt: crate::sealed::Sealed {
    /// Sends a new message to the channel. Like every outgoing message it
    /// pings nobody unless the [`Reply`] says so. Await it for the sent
    /// message.
    ///
    /// Sent through a context, the message passes the client's outgoing
    /// middleware first (as [`OutgoingKind::ChannelMessage`]); see the
    /// [module docs](super).
    ///
    /// # Errors
    ///
    /// Awaiting it fails with the middleware's error when an outgoing
    /// middleware stopped the message (nothing is sent then), with a
    /// validation error when the message breaks one of Discord's limits,
    /// and otherwise when Discord rejects it, for example without the Send
    /// Messages permission.
    /// While the bot is [gateway-only](crate::http::circuit#gateway-only-mode),
    /// the request waits for the REST circuit breakers to close (within
    /// its `max_wait`, at most 30 seconds) before failing with
    /// [`HttpError::CircuitOpen`](crate::http::error::HttpError::CircuitOpen).
    ///
    /// [`OutgoingKind::ChannelMessage`]: crate::middleware::OutgoingKind::ChannelMessage
    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage;

    /// Fetches the channel or thread from Discord, past the cache: for a
    /// value that must be current, or a DM, which no cache keeps.
    ///
    /// Where a slightly old answer will do, `Resolver::channel` (feature
    /// `cache`) asks the cache first.
    ///
    /// Low-level equivalent: [`Api::get_channel`](rda_http::client::Api::get_channel).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request: `404` (error code 10003) for a
    /// channel that does not exist, `403` for one the bot does not see.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::model::channel::Channel;
    /// use rda::prelude::*;
    ///
    /// if let Channel::Guild(channel) = ctx.channel_id().fetch(&ctx).await? {
    ///     ctx.reply(channel.topic.as_deref().unwrap_or("No topic.")).await?;
    /// }
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Get Channel".
    fn fetch(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Channel>>
    where
        Self: Sized + Into<ChannelId>,
    {
        let (http, channel) = (via.as_http().clone(), self.into());
        Box::pin(async move { Ok(http.api().get_channel(channel).await?) })
    }

    /// Deletes `messages` from the channel, with as few requests as
    /// possible: repeated IDs are dropped, a single message is deleted on
    /// its own, and more are deleted in bulk 100 at a time. Needs the
    /// Manage Messages permission.
    ///
    /// Discord deletes nothing in bulk that is older than two weeks, so
    /// messages older than that (by their ID's
    /// [`created_at`](rda_model::id::Id::created_at), on the client's
    /// clock) are deleted one at a time first. Each costs a request: leave
    /// them out when you only want the recent ones gone.
    ///
    /// With the [preflight](super#permission-preflight) on, more than one
    /// message is not deleted when the bot is known to lack Manage
    /// Messages.
    ///
    /// # Errors
    ///
    /// When Discord rejects a request (batches before it stay deleted;
    /// [`BulkDelete::outcome`] tells which), or a `MissingPermissions` user
    /// error from the preflight. A message that somebody deleted already is
    /// no error.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, spam: Vec<rda::model::id::MessageId>) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// ctx.channel_id().bulk_delete(&ctx, spam).reason("Spam wave").await?;
    /// # Ok(()) }
    /// ```
    fn bulk_delete(
        self,
        via: &impl AsHttp,
        messages: impl IntoIterator<Item = MessageId>,
    ) -> BulkDelete;

    /// The message the thread was started from: in a forum or media channel
    /// the post's first message, else the message in the parent channel.
    /// `None` when it was deleted, or when the thread was made without a
    /// message.
    ///
    /// One request for a post of a forum, up to three for other threads.
    /// Needs the Read Message History permission in the channel the message
    /// is in.
    ///
    /// # Errors
    ///
    /// A user error when the channel is no thread; otherwise when Discord
    /// rejects a request.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// if let Some(message) = ctx.channel_id().starter_message(&ctx).await? {
    ///     ctx.reply(format!("{} started this thread.", message.author.username)).await?;
    /// }
    /// # Ok(()) }
    /// ```
    // discord: developers/topics/threads.mdx, "Thread Fields" and "Forums"
    // (the thread has the ID of the message it was made from).
    fn starter_message(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Option<Message>>>
    where
        Self: Sized + Into<ChannelId>,
    {
        let (http, thread) = (via.as_http().clone(), self.into());
        Box::pin(async move {
            // The first message of a post is in the post itself.
            let own = message_if_there(&http, thread, thread.cast()).await?;
            if let Some(message) = own.filter(|message| !message.kind.is_system()) {
                return Ok(Some(message));
            }
            let Channel::Thread(found) = http.api().get_channel(thread).await? else {
                return Err(Error::user("Only a thread is started from a message."));
            };
            let Some(parent) = found.parent_id else {
                return Ok(None);
            };
            let message = message_if_there(&http, parent, thread.cast()).await?;
            // A thread made without a message can have the ID of the system
            // message that announces it.
            Ok(message.filter(|message| message.kind != MessageType::ThreadCreated))
        })
    }

    /// The channel's pinned messages, newest pin first, as a lazy pager
    /// (see [`Pins`](rda_http::paginate::Pins)).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda::prelude::*;
    /// # async fn run(ctx: Ctx, channel: ChannelId) -> Result {
    /// let pins = channel.pinned_messages(&ctx).limit(10).collect().await?;
    /// # let _ = pins;
    /// # Ok(())
    /// # }
    /// ```
    fn pinned_messages(self, via: &impl AsHttp) -> rda_http::paginate::Pins;

    /// Moves the channel within its group: above or below another channel
    /// of the same category and kind, to an index, or by an offset (see
    /// [`Placement`](crate::helpers::positions::Placement)). Needs the
    /// Manage Channels permission. Set an audit log reason on the returned
    /// [`SetChannelPosition`], then await it.
    ///
    /// The current order is fetched over REST (two requests: the channel,
    /// then the guild's channels), or read from the cache with
    /// [`SetChannelPosition::cached`], which also knows the channels the
    /// bot cannot view. Only the channels whose position has to change
    /// are sent, in one bulk update; nothing is sent when the channel is
    /// already in place. To move a channel to another category, use
    /// [`Api::bulk_update_guild_channels`](rda_http::client::Api::bulk_update_guild_channels) with
    /// [`ChannelPosition::parent`](rda_http::positions::ChannelPosition::parent).
    ///
    /// Low-level equivalent: [`Api::bulk_update_guild_channels`](rda_http::client::Api::bulk_update_guild_channels).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, rules: rda::model::id::ChannelId, news: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::helpers::positions::Placement;
    /// use rda::prelude::*;
    ///
    /// news.set_position(&ctx, Placement::Below(rules)).reason("Reorder").await?;
    /// # Ok(()) }
    /// ```
    ///
    #[cfg_attr(
        not(feature = "cache"),
        doc = "[`SetChannelPosition::cached`]: crate#feature-flags"
    )]
    fn set_position(
        self,
        via: &impl AsHttp,
        placement: crate::helpers::positions::Placement<rda_model::id::marker::ChannelMarker>,
    ) -> SetChannelPosition;

    /// Edits `target`'s permission overwrite in the channel, keeping what
    /// the edit does not mention: `edit` gets an empty
    /// [`OverwriteEdit`](crate::helpers::overwrites::OverwriteEdit) and
    /// returns it with the permissions to allow, deny and reset to
    /// inherited. Needs the Manage Roles permission, and the bot can only
    /// allow or deny permissions it has itself. Set an audit log reason on
    /// the returned [`EditOverwrite`], then await it.
    ///
    /// The current overwrite is read over REST (the channel), or from the
    /// cache with [`EditOverwrite::cached`]. Discord replaces the whole
    /// overwrite, so an edit made by someone else between the read and
    /// the write is lost; only edits to the same target race. When the
    /// merged overwrite allows and denies nothing it is removed, and when
    /// it does not change nothing is sent.
    ///
    /// Low-level equivalent: [`Api::set_channel_permission_overwrite`](rda_http::client::Api::set_channel_permission_overwrite)
    /// and [`Api::delete_channel_permission_overwrite`](rda_http::client::Api::delete_channel_permission_overwrite).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId, muted: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// channel
    ///     .edit_overwrite(&ctx, muted, |p| {
    ///         p.deny(Permissions::SEND_MESSAGES | Permissions::ADD_REACTIONS)
    ///             .inherit(Permissions::ATTACH_FILES)
    ///     })
    ///     .reason("Muted role")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    ///
    #[cfg_attr(
        not(feature = "cache"),
        doc = "[`EditOverwrite::cached`]: crate#feature-flags"
    )]
    fn edit_overwrite(
        self,
        via: &impl AsHttp,
        target: impl Into<crate::helpers::overwrites::OverwriteTarget>,
        edit: impl FnOnce(
            crate::helpers::overwrites::OverwriteEdit,
        ) -> crate::helpers::overwrites::OverwriteEdit,
    ) -> EditOverwrite;

    /// The channel's messages, newest first, as a lazy pager that fetches
    /// up to 100 per request while it is read. Bound it with
    /// [`limit`](ChannelMessages::limit),
    /// [`before`](ChannelMessages::before) and
    /// [`after`](ChannelMessages::after), or walk
    /// [`oldest_first`](ChannelMessages::oldest_first). Needs the View
    /// Channel and Read Message History permissions.
    ///
    /// Low-level equivalent: [`Api::list_messages`](rda_http::client::Api::list_messages).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let last_50 = channel.messages(&ctx).limit(50).collect().await?;
    /// let mut walk = channel.messages(&ctx);
    /// while let Some(message) = walk.next().await {
    ///     if message?.pinned {
    ///         break;
    ///     }
    /// }
    /// # let _ = last_50;
    /// # Ok(()) }
    /// ```
    fn messages(self, via: &impl AsHttp) -> ChannelMessages;

    /// Fetches the message `message` of the channel. Needs the View
    /// Channel and Read Message History permissions.
    ///
    /// # Errors
    ///
    /// When Discord rejects it: an unknown message (Discord error 10008)
    /// or missing permissions.
    fn message(self, via: &impl AsHttp, message: MessageId) -> BoxFuture<'static, Result<Message>>;

    /// Deletes the channel's `count` most recent messages, as a moderator's
    /// purge command does. Set an audit log reason on the returned
    /// [`Purge`], then await it for how many messages were deleted. Needs
    /// the Manage Messages and Read Message History permissions.
    ///
    /// The messages are fetched newest first and deleted with Discord's
    /// bulk endpoint, 100 per request (a single message with the normal
    /// delete). Discord deletes nothing in bulk that is older than two
    /// weeks, so the purge stops at the first message that old (by its
    /// ID's creation time, on the client's clock) and leaves it and
    /// everything older: deleting those one at a time could take a
    /// request each. The count it returns says how many were deleted;
    /// fewer than `count` means the channel ran out of recent messages.
    /// To delete chosen messages, old ones included, use
    /// [`bulk_delete`](Self::bulk_delete).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let deleted = channel.purge(&ctx, 50).reason("Spam wave").await?;
    /// ctx.reply(format!("Deleted {deleted} messages.")).ephemeral().await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/message.mdx, "Bulk Delete Messages".
    fn purge(self, via: &impl AsHttp, count: usize) -> Purge;

    /// Shows "the bot is typing" in the channel for 10 seconds, or until
    /// the bot sends a message. Use it before a reply that takes a few
    /// seconds to compute; a slash command's
    /// [`defer`](crate::interaction::ctx::Ctx::defer) does this for
    /// interactions.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without the Send Messages
    /// permission.
    // discord: developers/resources/channel.mdx, "Trigger Typing Indicator"
    // (expires after 10 seconds).
    fn typing(self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Creates a thread named `name` (1 to 100 characters) in the channel,
    /// without a starter message: a public thread unless set
    /// [`private`](CreateThread::private), and in an announcement channel an
    /// [announcement thread](CreateThread::announcement). Set its options and an audit
    /// log reason on the returned [`CreateThread`], then await it for the
    /// thread. Needs the Create Public Threads permission (Create Private
    /// Threads for a private thread).
    ///
    /// To start a thread from a message, use
    /// [`MessageExt::create_thread`]; for a post in a forum or media
    /// channel, use [`create_post`](Self::create_post).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::model::channel::ThreadAutoArchiveDuration;
    /// use rda::prelude::*;
    ///
    /// let thread = channel
    ///     .create_thread(&ctx, "ticket-1234")
    ///     .private()
    ///     .invitable(false)
    ///     .auto_archive(ThreadAutoArchiveDuration::OneDay)
    ///     .reason("Ticket opened")
    ///     .await?;
    /// thread.id.add_thread_member(&ctx, ctx.user_id()).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// [`MessageExt::create_thread`]: super::MessageExt::create_thread
    // discord: developers/resources/channel.mdx, "Start Thread without
    // Message".
    fn create_thread(self, via: &impl AsHttp, name: impl Into<String>) -> CreateThread;

    /// Creates a post named `name` (1 to 100 characters) in the forum or
    /// media channel: a public thread with a first message. Set the
    /// message ([`content`](CreatePost::content),
    /// [`embed`](CreatePost::embed), [`file`](CreatePost::file), or a
    /// whole [`message`](CreatePost::message)), the forum
    /// [`tags`](CreatePost::tag) and an audit log reason on the returned
    /// [`CreatePost`], then await it for the post's thread. The message
    /// is required. Needs the Send Messages permission in the channel.
    ///
    /// Created through a context, the message passes the client's outgoing
    /// middleware first (as [`OutgoingKind::ChannelMessage`]), so also its
    /// default for mentions.
    ///
    /// To change the tags of an existing post, use
    /// [`edit_thread`](Self::edit_thread) and
    /// [`EditThread::tags`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, forum: rda::model::id::ChannelId, question: rda::model::id::TagId) -> rda::Result {
    /// use rda::model::channel::ThreadAutoArchiveDuration;
    /// use rda::prelude::*;
    ///
    /// let post = forum
    ///     .create_post(&ctx, "Bot does not answer")
    ///     .content("Since the update the bot ignores slash commands.")
    ///     .tag(question)
    ///     .auto_archive(ThreadAutoArchiveDuration::SevenDay)
    ///     .await?;
    /// ctx.reply(format!("Posted: <#{}>", post.id)).ephemeral().await?;
    /// # Ok(()) }
    /// ```
    ///
    /// [`OutgoingKind::ChannelMessage`]: crate::middleware::OutgoingKind::ChannelMessage
    // discord: developers/resources/channel.mdx, "Start Thread in Forum or
    // Media Channel".
    fn create_post(self, via: &impl AsHttp, name: impl Into<String>) -> CreatePost;

    /// Archives the thread: it leaves the channel list and takes no edits
    /// until it is unarchived; a member's new message unarchives it unless
    /// it is also [locked](EditThread::locked). Chain more changes and an
    /// audit log reason on the returned [`EditThread`], then await it.
    /// Archiving a thread the bot did not create needs the Manage Threads
    /// permission.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, thread: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// thread.archive(&ctx).locked(true).reason("Ticket closed").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Modify Channel", "JSON
    // Params (Thread)".
    fn archive(self, via: &impl AsHttp) -> EditThread;

    /// Locks the thread: only members with the Manage Threads permission
    /// can write in it or unarchive it. Needs that permission. Chain more
    /// changes on the returned [`EditThread`], such as
    /// [`archived`](EditThread::archived), then await it.
    fn lock(self, via: &impl AsHttp) -> EditThread;

    /// Unarchives the thread. Unarchiving a thread that is not locked
    /// needs only the Send Messages In Threads permission; a locked one
    /// needs Manage Threads. Chain more changes on the returned
    /// [`EditThread`] (an archived thread takes changes only together with
    /// unarchiving), then await it.
    fn unarchive(self, via: &impl AsHttp) -> EditThread;

    /// Unlocks the thread, so members can write in it again. Needs the
    /// Manage Threads permission. A locked thread is often archived too;
    /// chain [`archived(false)`](EditThread::archived) then.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, thread: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// thread.unlock(&ctx).archived(false).reason("Ticket reopened").await?;
    /// # Ok(()) }
    /// ```
    fn unlock(self, via: &impl AsHttp) -> EditThread
    where
        Self: Sized,
    {
        self.edit_thread(via).locked(false)
    }

    /// Changes the thread: chain what to change (name, slowmode,
    /// auto-archive, archived, locked, a forum post's tags) on the
    /// returned [`EditThread`],
    /// then await it. For a channel that is not a thread, use
    /// [`edit`](Self::edit).
    fn edit_thread(self, via: &impl AsHttp) -> EditThread;

    /// Adds `user` to the thread, which for a private thread lets them see
    /// it. The bot needs to be able to send messages in the thread. Adding
    /// a member twice changes nothing. An archived thread stays archived;
    /// Discord recommends to unarchive it first.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// cannot send in the thread; otherwise when Discord rejects it.
    // discord: developers/resources/channel.mdx, "Add Thread Member";
    // developers/topics/threads.mdx, "Active & Archived Threads".
    fn add_thread_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result>;

    /// Removes `user` from the thread. Needs the Manage Threads permission,
    /// unless the bot created the private thread. An archived thread stays
    /// archived.
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example without that permission.
    // discord: developers/resources/channel.mdx, "Remove Thread Member".
    fn remove_thread_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result>;

    /// Makes the bot join the thread, so it receives the thread's member
    /// events and shows in its member list. Joining a thread twice changes
    /// nothing. An archived thread stays archived.
    ///
    /// Lower-level equivalent: [`Api::join_thread`](rda_http::client::Api::join_thread).
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example for a thread the bot cannot see.
    // discord: developers/resources/channel.mdx, "Join Thread".
    fn join_thread(self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Makes the bot leave the thread. An archived thread stays archived.
    ///
    /// Lower-level equivalent: [`Api::leave_thread`](rda_http::client::Api::leave_thread).
    ///
    /// # Errors
    ///
    /// When Discord rejects it, for example for a thread the bot cannot see.
    // discord: developers/resources/channel.mdx, "Leave Thread".
    fn leave_thread(self, via: &impl AsHttp) -> BoxFuture<'static, Result>;

    /// Changes the guild channel: chain what to change (name, topic, age
    /// restriction, slowmode, category, position) and an audit log reason
    /// on the returned [`EditChannel`], then await it. Needs the Manage
    /// Channels permission. For threads, use [`edit_thread`](Self::edit_thread);
    /// for permission overwrites, [`edit_overwrite`](Self::edit_overwrite).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// channel
    ///     .edit(&ctx)
    ///     .topic("Questions about the bot")
    ///     .slowmode(secs(30))
    ///     .reason("Too busy")
    ///     .await?;
    /// # Ok(()) }
    /// ```
    fn edit(self, via: &impl AsHttp) -> EditChannel;

    /// Deletes the channel, or the thread. Deleting a category keeps its
    /// channels, which move out of it. A deleted guild channel cannot be
    /// restored. Set an audit log reason on the returned
    /// [`DeleteChannel`], then await it. Needs the Manage Channels
    /// permission (Manage Threads for a thread).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// channel.delete(&ctx).reason("Event is over").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Delete/Close Channel".
    fn delete(self, via: &impl AsHttp) -> DeleteChannel;

    /// Creates an invite to the channel. Set how long it lasts, how often
    /// it can be used, whether it grants temporary membership, whether it
    /// must be new and an audit log reason on the returned
    /// [`CreateInvite`], then await it for the invite: its link is
    /// `https://discord.gg/` and its
    /// [`code`](rda_model::invite::GuildInvite::code).
    /// Needs the Create Instant Invite permission (Create Invite in the Discord client) in the channel.
    ///
    /// With the client's permission preflight on, a bot known to lack the
    /// permission gets a `MissingPermissions` user error and nothing is
    /// sent.
    ///
    /// Low-level equivalent: [`Api::create_channel_invite`](rda_http::client::Api::create_channel_invite).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, lobby: rda::model::id::ChannelId) -> rda::Result {
    /// use std::time::Duration;
    /// use rda::prelude::*;
    ///
    /// let invite = lobby
    ///     .create_invite(&ctx)
    ///     .max_age(Duration::from_secs(60 * 60))
    ///     .max_uses(1)
    ///     .unique()
    ///     .reason("Invite for a new member")
    ///     .await?;
    /// ctx.reply(format!("https://discord.gg/{}", invite.code)).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Create Channel Invite".
    fn create_invite(self, via: &impl AsHttp) -> CreateInvite;

    /// Fetches the invites to the channel, with who made them and how often
    /// they were used. Needs the Manage Channels permission.
    ///
    /// For those of the whole server, use
    /// [`GuildIdExt::fetch_invites`].
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error from the preflight; otherwise when
    /// Discord rejects the request.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let invites = ctx.channel_id().fetch_invites(&ctx).await?;
    /// ctx.reply(format!("This channel has {} invites.", invites.len())).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// [`GuildIdExt::fetch_invites`]: super::GuildIdExt::fetch_invites
    // discord: developers/resources/channel.mdx, "Get Channel Invites".
    fn fetch_invites(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Invite>>>
    where
        Self: Sized + Into<ChannelId>,
    {
        let (http, gate, channel) = (via.as_http().clone(), Gate::of(via), self.into());
        Box::pin(async move {
            let required = ChannelAction::Require(Permissions::MANAGE_CHANNELS);
            gate.channel(channel, required)?;
            Ok(http.api().list_channel_invites(channel).await?)
        })
    }

    /// The members of the thread this ID names, as a lazy
    /// [`ThreadMembers`](rda_http::paginate::ThreadMembers) pager: read it
    /// with `next` in a loop, or with `collect`. Each item has the server
    /// member too.
    ///
    /// Needs the `GUILD_MEMBERS` privileged intent to be enabled for the
    /// application in the Developer Portal, and access to the thread.
    ///
    /// Low-level equivalent: [`Api::list_thread_members`](rda_http::client::Api::list_thread_members).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, thread: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let members = thread.thread_members(&ctx).collect().await?;
    /// ctx.reply(format!("{} people are in this thread.", members.len())).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "List Thread Members".
    fn thread_members(self, via: &impl AsHttp) -> rda_http::paginate::ThreadMembers
    where
        Self: Sized + Into<ChannelId>,
    {
        via.as_http().thread_members(self.into())
    }

    /// Creates a webhook named `name` (1 to 80 characters, without
    /// `clyde` or `discord`) in the channel. Set its default avatar and an
    /// audit log reason on the returned [`CreateWebhook`], then await it
    /// for the webhook. Needs the Manage Webhooks permission in the channel.
    ///
    /// To post through it, turn it into
    /// [`WebhookCredentials`](rda_http::webhook::WebhookCredentials) for a
    /// [`WebhookHttp`](rda_http::webhook::WebhookHttp), as below. Keep the
    /// credentials (they are a secret) and use them again: a channel can have
    /// 15 webhooks.
    ///
    /// The bot receives what it posts this way as a `MessageCreate` event
    /// whose `webhook_id` is set; skip those in a handler that answers or
    /// copies messages.
    ///
    /// With the client's permission preflight on, a bot known to lack the
    /// permission gets a `MissingPermissions` user error and nothing is
    /// sent.
    ///
    /// Low-level equivalent: [`Api::create_webhook`](rda_http::client::Api::create_webhook).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, alerts: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// use rda::http::webhook::WebhookCredentials;
    ///
    /// let created = alerts.create_webhook(&ctx, "Alerts").reason("Monitoring").await?;
    /// let credentials = WebhookCredentials::try_from(&created)?;
    /// let webhook = WebhookHttp::with_http(&ctx.http(), credentials);
    /// webhook.send("The disk is full.").username("Monitoring").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/webhook.mdx, "Create Webhook".
    fn create_webhook(self, via: &impl AsHttp, name: impl Into<String>) -> CreateWebhook;

    /// Fetches the channel's webhooks. Needs the Manage Webhooks
    /// permission in the channel.
    ///
    /// Low-level equivalent: [`Api::list_channel_webhooks`](rda_http::client::Api::list_channel_webhooks).
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the client's permission
    /// preflight knows the bot lacks Manage Webhooks; otherwise when
    /// Discord rejects the request.
    // discord: developers/resources/webhook.mdx, "Get Channel Webhooks".
    fn fetch_webhooks(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Webhook>>>;

    /// Starts a live stage in this stage channel with the topic `topic`
    /// (1 to 120 characters). Notify `@everyone`, link a scheduled event
    /// and set an audit log reason on the returned
    /// [`CreateStageInstance`], then await it for the stage instance. The
    /// bot must be a moderator of the stage: Manage Channels, Mute
    /// Members and Move Members in the channel (checked by the
    /// preflight). Discord ends a stage by itself some minutes after its
    /// last speaker left.
    ///
    /// Low-level equivalent: [`Api::create_stage_instance`](rda_http::client::Api::create_stage_instance).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, stage: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// stage.create_stage_instance(&ctx, "Weekly Q&A").notify_everyone().await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/stage-instance.mdx, "Create Stage
    // Instance" and "Auto Closing".
    fn create_stage_instance(
        self,
        via: &impl AsHttp,
        topic: impl Into<String>,
    ) -> CreateStageInstance;

    /// Fetches the live stage of this stage channel.
    ///
    /// Low-level equivalent: [`Api::get_stage_instance`](rda_http::client::Api::get_stage_instance).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request, for example with an unknown stage
    /// instance error when the stage is not live.
    // discord: developers/resources/stage-instance.mdx, "Get Stage
    // Instance".
    fn fetch_stage_instance(self, via: &impl AsHttp) -> BoxFuture<'static, Result<StageInstance>>;

    /// Changes the topic of the live stage in this channel on the
    /// returned [`EditStageInstance`], then await it for the stage
    /// instance. Needs the same moderator permissions as
    /// [`create_stage_instance`](Self::create_stage_instance).
    ///
    /// Low-level equivalent: [`Api::update_stage_instance`](rda_http::client::Api::update_stage_instance).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, stage: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// stage.edit_stage_instance(&ctx).topic("Open questions").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/stage-instance.mdx, "Modify Stage
    // Instance".
    fn edit_stage_instance(self, via: &impl AsHttp) -> EditStageInstance;

    /// Ends the live stage in this channel. Set an audit log reason on the
    /// returned [`DeleteStageInstance`], then await it. Needs the same
    /// moderator permissions as
    /// [`create_stage_instance`](Self::create_stage_instance).
    ///
    /// Low-level equivalent: [`Api::delete_stage_instance`](rda_http::client::Api::delete_stage_instance).
    // discord: developers/resources/stage-instance.mdx, "Delete Stage
    // Instance".
    fn delete_stage_instance(self, via: &impl AsHttp) -> DeleteStageInstance;

    /// Plays the soundboard sound `sound` in this voice channel, for
    /// everyone connected to it. The bot must be connected to the channel
    /// (`rda::voice` joins it) and not be muted, deafened or
    /// suppressed, and needs Speak and Use Soundboard (checked by the
    /// preflight). For a sound of another guild, name that guild with
    /// [`from_guild`](SendSoundboardSound::from_guild); it needs Use
    /// External Sounds too. Default sounds come from
    /// [`default_soundboard_sounds`].
    ///
    /// Low-level equivalent: [`Api::send_soundboard_sound`](rda_http::client::Api::send_soundboard_sound).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, voice: rda::model::id::ChannelId,
    /// # sound: rda::model::id::SoundboardSoundId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// voice.send_soundboard_sound(&ctx, sound).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// [`default_soundboard_sounds`]: super::default_soundboard_sounds
    // discord: developers/resources/soundboard.mdx, "Send Soundboard
    // Sound".
    fn send_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> SendSoundboardSound;

    /// Removes the permission overwrite of `target` (a role or a member)
    /// from the channel, so the guild's own permissions count again. Set an
    /// audit log reason on the returned [`DeleteOverwrite`], then await it.
    /// Needs the Manage Roles permission. To change single permissions, use
    /// [`edit_overwrite`](Self::edit_overwrite).
    ///
    /// Low-level equivalent: [`Api::delete_channel_permission_overwrite`](rda_http::client::Api::delete_channel_permission_overwrite).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId, muted: rda::model::id::RoleId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// channel.delete_overwrite(&ctx, muted).reason("No longer needed").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Delete Channel Permission".
    fn delete_overwrite(
        self,
        via: &impl AsHttp,
        target: impl Into<crate::helpers::overwrites::OverwriteTarget>,
    ) -> DeleteOverwrite
    where
        Self: Sized + Into<ChannelId>,
    {
        DeleteOverwrite::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            target.into(),
        )
    }

    /// Follows this announcement channel: what is published in it is posted
    /// in the channel `target` too, through a webhook Discord makes there.
    /// Set an audit log reason on the returned [`FollowChannel`], then await
    /// it. Needs the Manage Webhooks permission in `target`. Deleting the
    /// webhook ends it.
    ///
    /// Low-level equivalent: [`Api::follow_channel`](rda_http::client::Api::follow_channel).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, news: rda::model::id::ChannelId, updates: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// news.follow(&ctx, updates).await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Follow Announcement
    // Channel".
    fn follow(self, via: &impl AsHttp, target: impl Into<ChannelId>) -> FollowChannel
    where
        Self: Sized + Into<ChannelId>,
    {
        FollowChannel::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            target.into(),
        )
    }

    /// Sets the status shown under this voice channel's name, such as the
    /// song that plays (up to 500 characters); an empty one removes it. Set
    /// an audit log reason on the returned [`SetVoiceStatus`], then await
    /// it. Needs the Set Voice Channel Status permission, and Manage
    /// Channels too while the bot is not connected to the channel.
    ///
    /// Low-level equivalent: [`Api::update_voice_channel_status`](rda_http::client::Api::update_voice_channel_status).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, voice: rda::model::id::ChannelId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// voice.set_voice_status(&ctx, "Playing Ode to Joy").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Set Voice Channel Status".
    fn set_voice_status(self, via: &impl AsHttp, status: impl Into<String>) -> SetVoiceStatus
    where
        Self: Sized + Into<ChannelId>,
    {
        SetVoiceStatus::new(
            via.as_http().clone(),
            Gate::of(via),
            self.into(),
            status.into(),
        )
    }

    /// Creates a channel like this one, in the same guild: its kind, topic,
    /// category, permission overwrites, tags and other settings, but not
    /// its messages, threads, webhooks and invites. Choose another name or
    /// category on the returned [`CloneChannel`], then await it for the new
    /// channel. Needs the Manage Channels permission.
    ///
    /// Clone a channel and delete the original to clear it completely.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::ext::ChannelIdExt as _;
    ///
    /// let copy = ctx.channel_id().clone_channel(&ctx).name("round-2").await?;
    /// copy.id.send(&ctx, "Here we go again!").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/guild.mdx, "Create Guild Channel".
    fn clone_channel(self, via: &impl AsHttp) -> CloneChannel
    where
        Self: Sized + Into<ChannelId>,
    {
        CloneChannel::new(via.as_http().clone(), Gate::of(via), self.into())
    }

    /// Gives the channel the permission overwrites of its category, like the
    /// "Sync Now" button of the client: its own overwrites are replaced.
    /// Changing the category later does not change the channel again. Set an
    /// audit log reason on the returned [`SyncOverwrites`], then await it.
    /// Needs the Manage Channels and Manage Roles permissions in the channel.
    ///
    /// To sync a channel while moving it into a category, use
    /// [`ChannelPosition::lock_permissions`](rda_http::positions::ChannelPosition::lock_permissions).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::ext::ChannelIdExt as _;
    ///
    /// ctx.channel_id().sync_overwrites(&ctx).reason("Reset permissions").await?;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/channel.mdx, "Modify Channel".
    fn sync_overwrites(self, via: &impl AsHttp) -> SyncOverwrites
    where
        Self: Sized + Into<ChannelId>,
    {
        SyncOverwrites::new(via.as_http().clone(), Gate::of(via), self.into())
    }
}

/// `duration` in whole seconds, as Discord takes it. A part of a second
/// counts as one, so a short duration does not become 0, which often means
/// "none" or "forever".
pub(super) fn whole_seconds(duration: Duration) -> i64 {
    let seconds = duration
        .as_secs()
        .saturating_add(u64::from(duration.subsec_nanos() > 0));
    i64::try_from(seconds).unwrap_or(i64::MAX)
}

/// The newest creation time, in Unix milliseconds on `http`'s clock, of a
/// message too old to be deleted in bulk. A small margin keeps a message
/// that ages during the request out of the batch.
pub(super) fn bulk_delete_cutoff(http: &Http) -> i64 {
    http.clock().wall().as_unix_millis() - BULK_DELETE_MAX_AGE_MILLIS
        + BULK_DELETE_AGE_MARGIN_MILLIS
}

// discord: developers/resources/message.mdx, "Bulk Delete Messages": 2 to
// 100 IDs per request, no duplicates, none older than two weeks.
pub(super) const BULK_DELETE_MAX: usize = rda_model::limits::BULK_DELETE_MESSAGES;

const BULK_DELETE_MAX_AGE_MILLIS: i64 = 14 * 24 * 60 * 60 * 1000;

const BULK_DELETE_AGE_MARGIN_MILLIS: i64 = 60 * 1000;

impl ChannelIdExt for ChannelId {
    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage {
        SendMessage::new(via, To::Channel(self), reply.into())
    }

    fn bulk_delete(
        self,
        via: &impl AsHttp,
        messages: impl IntoIterator<Item = MessageId>,
    ) -> BulkDelete {
        let mut seen = std::collections::HashSet::new();
        let messages = messages.into_iter().filter(|id| seen.insert(*id));
        let messages = messages.collect();
        BulkDelete::new(via.as_http().clone(), Gate::of(via), self, messages)
    }

    fn pinned_messages(self, via: &impl AsHttp) -> rda_http::paginate::Pins {
        via.as_http().pinned_messages(self)
    }

    fn set_position(
        self,
        via: &impl AsHttp,
        placement: crate::helpers::positions::Placement<rda_model::id::marker::ChannelMarker>,
    ) -> SetChannelPosition {
        SetChannelPosition::new(via.as_http().clone(), self, placement)
    }

    fn edit_overwrite(
        self,
        via: &impl AsHttp,
        target: impl Into<crate::helpers::overwrites::OverwriteTarget>,
        edit: impl FnOnce(
            crate::helpers::overwrites::OverwriteEdit,
        ) -> crate::helpers::overwrites::OverwriteEdit,
    ) -> EditOverwrite {
        let edit = edit(crate::helpers::overwrites::OverwriteEdit::new());
        EditOverwrite::new(
            via.as_http().clone(),
            Gate::of(via),
            self,
            target.into(),
            edit,
        )
    }

    fn messages(self, via: &impl AsHttp) -> ChannelMessages {
        via.as_http().channel_messages(self)
    }

    fn message(self, via: &impl AsHttp, message: MessageId) -> BoxFuture<'static, Result<Message>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_message(self, message).await?) })
    }

    fn purge(self, via: &impl AsHttp, count: usize) -> Purge {
        Purge::new(via.as_http().clone(), Gate::of(via), self, count)
    }

    fn typing(self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        Box::pin(async move {
            http.api().trigger_typing_indicator(self).await?;
            Ok(())
        })
    }

    fn create_thread(self, via: &impl AsHttp, name: impl Into<String>) -> CreateThread {
        CreateThread::new(via.as_http().clone(), Gate::of(via), self, name.into())
    }

    fn create_post(self, via: &impl AsHttp, name: impl Into<String>) -> CreatePost {
        CreatePost::new(via, self, name.into())
    }

    fn archive(self, via: &impl AsHttp) -> EditThread {
        self.edit_thread(via).archived(true)
    }

    fn lock(self, via: &impl AsHttp) -> EditThread {
        self.edit_thread(via).locked(true)
    }

    fn unarchive(self, via: &impl AsHttp) -> EditThread {
        self.edit_thread(via).archived(false)
    }

    fn edit_thread(self, via: &impl AsHttp) -> EditThread {
        EditThread::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn add_thread_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result> {
        let user = user.into();
        let (http, gate) = (via.as_http().clone(), Gate::of(via));
        Box::pin(async move {
            gate.channel(self, ChannelAction::SendMessage)?;
            Ok(http.api().add_thread_member(self, user).await?)
        })
    }

    fn remove_thread_member(
        self,
        via: &impl AsHttp,
        user: impl Into<UserId>,
    ) -> BoxFuture<'static, Result> {
        let user = user.into();
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().delete_thread_member(self, user).await?) })
    }

    fn join_thread(self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().join_thread(self).await?) })
    }

    fn leave_thread(self, via: &impl AsHttp) -> BoxFuture<'static, Result> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().leave_thread(self).await?) })
    }

    fn edit(self, via: &impl AsHttp) -> EditChannel {
        EditChannel::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn delete(self, via: &impl AsHttp) -> DeleteChannel {
        DeleteChannel::new(via.as_http().clone(), self)
    }

    fn create_invite(self, via: &impl AsHttp) -> CreateInvite {
        CreateInvite::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn create_webhook(self, via: &impl AsHttp, name: impl Into<String>) -> CreateWebhook {
        CreateWebhook::new(via.as_http().clone(), Gate::of(via), self, name.into())
    }

    fn fetch_webhooks(self, via: &impl AsHttp) -> BoxFuture<'static, Result<Vec<Webhook>>> {
        let (http, gate) = (via.as_http().clone(), Gate::of(via));
        Box::pin(async move {
            // discord: developers/resources/webhook.mdx, "Get Channel
            // Webhooks" (MANAGE_WEBHOOKS).
            gate.channel(self, ChannelAction::Require(Permissions::MANAGE_WEBHOOKS))?;
            Ok(http.api().list_channel_webhooks(self).await?)
        })
    }

    fn create_stage_instance(
        self,
        via: &impl AsHttp,
        topic: impl Into<String>,
    ) -> CreateStageInstance {
        CreateStageInstance::new(via.as_http().clone(), Gate::of(via), self, topic.into())
    }

    fn fetch_stage_instance(self, via: &impl AsHttp) -> BoxFuture<'static, Result<StageInstance>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_stage_instance(self).await?) })
    }

    fn edit_stage_instance(self, via: &impl AsHttp) -> EditStageInstance {
        EditStageInstance::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn delete_stage_instance(self, via: &impl AsHttp) -> DeleteStageInstance {
        DeleteStageInstance::new(via.as_http().clone(), Gate::of(via), self)
    }

    fn send_soundboard_sound(
        self,
        via: &impl AsHttp,
        sound: SoundboardSoundId,
    ) -> SendSoundboardSound {
        SendSoundboardSound::new(via.as_http().clone(), Gate::of(via), self, sound)
    }
}
