//! What [`MessageExt`](super::MessageExt) needs to know about a message,
//! so its methods work on every message type: a fetched [`Message`], a
//! gateway message, a cached message, or two IDs.

use rda_model::id::{ChannelId, GuildId, MessageId, UserId};
use rda_model::message::{Message, MessageFlags, Poll};

/// Whether a message has a poll, and whether it has ended, as far as the
/// message's type tells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PollState {
    /// Not known: [`end_poll`](super::MessageExt::end_poll) sends the
    /// request and lets Discord decide.
    #[default]
    Unknown,
    /// The message has no poll.
    None,
    /// The message has a poll that has not ended.
    Open,
    /// The message's poll has ended.
    Ended,
}

impl PollState {
    /// The state of `poll`, a message's poll as Discord sent it.
    fn of(poll: Option<&Poll>) -> Self {
        match poll {
            None => Self::None,
            Some(poll)
                if poll
                    .results
                    .as_ref()
                    .is_some_and(|results| results.is_finalized) =>
            {
                Self::Ended
            }
            Some(_) => Self::Open,
        }
    }
}

/// A message as [`MessageExt`](super::MessageExt) sees it: where it is,
/// and what its permission checks need. Build one from two IDs with
/// [`MessageRef::new`] to act on a message you have not fetched.
///
/// # Examples
///
/// Reacting to and deleting a message known only by its IDs, such as
/// ones stored in a database:
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx, channel: rda::model::id::ChannelId, id: rda::model::id::MessageId) -> rda::Result {
/// use rda::ext::MessageRef;
/// use rda::prelude::*;
///
/// let message = MessageRef::new(channel, id);
/// message.react(&ctx, "✅").await?;
/// message.delete(&ctx).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct MessageRef {
    /// The channel (or thread) the message is in.
    pub channel_id: ChannelId,
    /// The message's ID.
    pub id: MessageId,
    /// The message's guild, when known; `None` in a DM or when unknown.
    pub guild_id: Option<GuildId>,
    /// The message's author, when known. The permission preflight uses it
    /// to tell the bot's own messages, which need no extra permission, from
    /// others'; unknown, it checks nothing author-dependent.
    pub author_id: Option<UserId>,
    /// The message's flags, when known.
    /// [`suppress_embeds`](super::MessageExt::suppress_embeds) keeps the
    /// editable ones; unknown, it sends only the embed flag.
    pub flags: Option<MessageFlags>,
    /// Whether the message has a poll, for
    /// [`end_poll`](super::MessageExt::end_poll)'s checks.
    pub poll: PollState,
}

impl MessageRef {
    /// The message `id` in the channel `channel_id`, with nothing else
    /// known: its methods skip the checks that need the author, the flags
    /// or the poll, and let Discord decide.
    pub const fn new(channel_id: ChannelId, id: MessageId) -> Self {
        Self {
            channel_id,
            id,
            guild_id: None,
            author_id: None,
            flags: None,
            poll: PollState::Unknown,
        }
    }

    /// Sets the message's guild.
    #[must_use]
    pub const fn with_guild(mut self, guild_id: GuildId) -> Self {
        self.guild_id = Some(guild_id);
        self
    }

    /// Sets the message's author.
    #[must_use]
    pub const fn with_author(mut self, author_id: UserId) -> Self {
        self.author_id = Some(author_id);
        self
    }
}

/// A message type [`MessageExt`](super::MessageExt) works on: implemented
/// for a fetched [`Message`], the gateway's
/// [`MessageCreate`](rda_model::gateway::MessageCreate) payload and the
/// client's message event, the cache's `CachedMessage`, and
/// [`MessageRef`]. Implement it for a message type of your own to get the
/// `MessageExt` methods on it.
pub trait AsMessage {
    /// The message's IDs and what the permission checks need.
    fn message_ref(&self) -> MessageRef;
}

impl AsMessage for MessageRef {
    fn message_ref(&self) -> MessageRef {
        *self
    }
}

impl AsMessage for Message {
    fn message_ref(&self) -> MessageRef {
        MessageRef {
            channel_id: self.channel_id,
            id: self.id,
            guild_id: None,
            author_id: Some(self.author.id),
            flags: Some(self.flags),
            poll: PollState::of(self.poll.as_ref()),
        }
    }
}

impl AsMessage for rda_model::gateway::MessageCreate {
    fn message_ref(&self) -> MessageRef {
        MessageRef {
            channel_id: self.channel_id,
            id: self.id,
            guild_id: self.guild_id,
            author_id: Some(self.author.id),
            flags: Some(self.flags),
            poll: PollState::of(self.poll.as_ref()),
        }
    }
}

#[cfg(feature = "gateway")]
impl AsMessage for crate::event::MessageCreate {
    fn message_ref(&self) -> MessageRef {
        self.payload().message_ref()
    }
}

#[cfg(feature = "cache")]
impl AsMessage for rda_cache::CachedMessage {
    fn message_ref(&self) -> MessageRef {
        let poll = match self.poll() {
            None => PollState::None,
            Some(poll) if poll.is_finalized => PollState::Ended,
            Some(_) => PollState::Open,
        };
        MessageRef {
            channel_id: self.channel_id,
            id: self.id,
            guild_id: self.guild_id,
            author_id: Some(self.author_id()),
            flags: Some(self.flags),
            poll,
        }
    }
}
