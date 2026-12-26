//! What [`MessageExt`](super::MessageExt) needs to know about a message,
//! so its methods work on every message type: a fetched [`Message`], a
//! gateway message, a cached message, or two IDs.

use std::fmt;

use rda_model::id::{ChannelId, GuildId, MessageId, UserId};
use rda_model::json::{Deserialize, Deserializer, Serialize, Serializer, de, ser};
use rda_model::message::{BasicMessage, Message, MessageFlags, MessageReference, Poll};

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
///
/// # Saving it
///
/// With `serde` it is saved as the four IDs, so settings can remember the
/// message of a panel. The flags and the poll are left out, since they may
/// have changed when it is read again: they are not known then.
///
/// ```
/// use rda::prelude::*;
///
/// #[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
/// struct RolePanel {
///     message: Option<MessageRef>,
///     roles: Vec<RoleId>,
/// }
///
/// impl ConfigSection for RolePanel {
///     const NAME: &'static str = "role-panel";
/// }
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

/// The names of the saved fields.
const SAVED: &[&str] = &["channel_id", "id", "guild_id", "author_id"];

/// Saves the IDs; see [`MessageRef`].
impl Serialize for MessageRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use ser::SerializeStruct as _;

        let mut saved = serializer.serialize_struct("MessageRef", SAVED.len())?;
        saved.serialize_field("channel_id", &self.channel_id)?;
        saved.serialize_field("id", &self.id)?;
        saved.serialize_field("guild_id", &self.guild_id)?;
        saved.serialize_field("author_id", &self.author_id)?;
        saved.end()
    }
}

/// Reads the saved IDs; the guild and the author may be missing, and other
/// fields are skipped.
impl<'de> Deserialize<'de> for MessageRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_struct("MessageRef", SAVED, Saved)
    }
}

/// Reads a [`MessageRef`].
struct Saved;

impl<'de> de::Visitor<'de> for Saved {
    type Value = MessageRef;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the IDs of a message and its channel")
    }

    fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<MessageRef, A::Error> {
        let missing = |index| de::Error::invalid_length(index, &self);
        let channel = seq.next_element()?.ok_or_else(|| missing(0))?;
        let id = seq.next_element()?.ok_or_else(|| missing(1))?;
        let mut message = MessageRef::new(channel, id);
        message.guild_id = seq.next_element()?.flatten();
        message.author_id = seq.next_element()?.flatten();
        Ok(message)
    }

    fn visit_map<A: de::MapAccess<'de>>(self, mut map: A) -> Result<MessageRef, A::Error> {
        let (mut channel, mut id, mut guild, mut author) = (None, None, None, None);
        while let Some(field) = map.next_key::<rda_model::str::Str>()? {
            match field.as_str() {
                "channel_id" => channel = Some(map.next_value()?),
                "id" => id = Some(map.next_value()?),
                "guild_id" => guild = map.next_value()?,
                "author_id" => author = map.next_value()?,
                _ => {
                    map.next_value::<de::IgnoredAny>()?;
                }
            }
        }
        let missing = |field| de::Error::missing_field(field);
        let channel = channel.ok_or_else(|| missing("channel_id"))?;
        let mut message = MessageRef::new(channel, id.ok_or_else(|| missing("id"))?);
        message.guild_id = guild;
        message.author_id = author;
        Ok(message)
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

    /// The message this one refers to (a reply's original, a crosspost's
    /// source, a forwarded message), as far as the type knows, for
    /// [`fetch_reference`](super::MessageExt::fetch_reference). The
    /// default, [`Reference::Unknown`], makes it fetch the message first.
    fn reference(&self) -> Reference {
        Reference::Unknown
    }
}

/// What a message refers to, from [`AsMessage::reference`].
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum Reference {
    /// The message's type does not carry its reference.
    #[default]
    Unknown,
    /// The message refers to no other message (or only to a channel, as a
    /// channel follow notice does).
    None,
    /// The message refers to message `message_id` in channel
    /// `channel_id`.
    Message {
        /// The channel (or thread) of the referenced message.
        channel_id: ChannelId,
        /// The referenced message's ID.
        message_id: MessageId,
        /// The referenced message as Discord sent it along (it does for
        /// replies when it could load it); `None` when it did not.
        included: Option<Box<Message>>,
    },
}

impl Reference {
    /// The reference of a message with `reference` and the `included`
    /// referenced message.
    fn of(reference: Option<&MessageReference>, included: Option<&BasicMessage>) -> Self {
        let Some((reference, message_id)) =
            reference.and_then(|reference| Some((reference, reference.message_id?)))
        else {
            return Self::None;
        };
        Self::Message {
            channel_id: reference.channel_id,
            message_id,
            included: included.and_then(full_message).map(Box::new),
        }
    }
}

/// A referenced message as a full [`Message`]: the same fields, without
/// its reactions and its own referenced message. `None` (and the message
/// is fetched instead) if it does not convert.
fn full_message(basic: &BasicMessage) -> Option<Message> {
    let mut json = rda_model::json::to_vec(basic).ok()?;
    rda_model::json::from_slice(&mut json).ok()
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
            poll: PollState::of(self.poll.as_deref()),
        }
    }

    fn reference(&self) -> Reference {
        Reference::of(
            self.message_reference.as_ref(),
            self.referenced_message.as_deref(),
        )
    }
}

impl AsMessage for rda_model::message::SearchMessage {
    fn message_ref(&self) -> MessageRef {
        MessageRef {
            channel_id: self.channel_id,
            id: self.id,
            guild_id: None,
            author_id: Some(self.author.id),
            flags: Some(self.flags),
            poll: PollState::of(self.poll.as_deref()),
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
            poll: PollState::of(self.poll.as_deref()),
        }
    }

    fn reference(&self) -> Reference {
        Reference::of(
            self.message_reference.as_ref(),
            self.referenced_message.as_deref(),
        )
    }
}

#[cfg(feature = "gateway")]
impl AsMessage for crate::event::MessageCreate {
    fn message_ref(&self) -> MessageRef {
        self.payload().message_ref()
    }

    fn reference(&self) -> Reference {
        self.payload().reference()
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

    /// The reference's IDs; the cache does not keep the referenced
    /// message itself.
    fn reference(&self) -> Reference {
        Reference::of(rda_cache::CachedMessage::reference(self), None)
    }
}
