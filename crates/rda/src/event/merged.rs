//! Events made from several of Discord's, which say the same thing in
//! different ways: messages deleted one by one or together, and reactions
//! added, removed or cleared.

use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::id::{ChannelId, GuildId, MessageId};
use rda_model::message::MessageReactionEmoji;

use super::{Event, EventImpl};

/// One or more messages were deleted, whichever way: made from both
/// [`MessageDelete`](super::MessageDelete) and
/// [`MessageDeleteBulk`](super::MessageDeleteBulk).
///
/// The event for a bot that remembers messages (a panel, a poll, a copy on a
/// starboard) and has to forget those that are gone: a handler for
/// `MessageDelete` alone misses every purge. For a log, use the two events
/// themselves, which also have the deleted messages of the cache. A bot that
/// handles them as well hears of each message twice.
///
/// It needs the intent for messages where they were (Guild Messages or Direct
/// Messages), which registering a handler adds. Discord sends no event for
/// the messages of a deleted channel or thread.
///
/// # Examples
///
/// ```no_run
/// use rda::event::MessagesDeleted;
/// use rda::prelude::*;
///
/// # #[derive(Default)]
/// # struct Panels;
/// # impl Panels { fn forget(&self, _: &[MessageId]) {} }
/// # fn build(builder: ClientBuilder) -> ClientBuilder {
/// builder.on(async |gone: MessagesDeleted, State(panels): State<Panels>| {
///     panels.forget(&gone.ids);
///     Ok(())
/// })
/// # }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MessagesDeleted {
    /// The guild they were in; `None` in a DM.
    pub guild_id: Option<GuildId>,
    /// The channel or thread they were in.
    pub channel_id: ChannelId,
    /// The messages, at least one.
    pub ids: Vec<MessageId>,
}

impl Event for MessagesDeleted {
    const KINDS: &'static [EventKind] = &[EventKind::MessageDelete, EventKind::MessageDeleteBulk];

    fn from_dispatch(dispatch: &DispatchEvent) -> Option<Self> {
        Some(match dispatch {
            DispatchEvent::MessageDelete(message) => Self {
                guild_id: message.guild_id,
                channel_id: message.channel_id,
                ids: vec![message.id],
            },
            DispatchEvent::MessageDeleteBulk(messages) => Self {
                guild_id: messages.guild_id,
                channel_id: messages.channel_id,
                ids: messages.ids.clone(),
            },
            _ => return None,
        })
    }
}

impl EventImpl for MessagesDeleted {
    const HAS_OLD: bool = false;
}

/// The reactions of a message changed, whichever way: made from
/// [`ReactionAdd`](super::ReactionAdd),
/// [`ReactionRemove`](super::ReactionRemove),
/// [`ReactionRemoveAll`](super::ReactionRemoveAll) and
/// [`ReactionRemoveEmoji`](super::ReactionRemoveEmoji).
///
/// The event for a bot that counts reactions, such as a starboard: it only
/// has to know that the number may be another one now. To know who reacted,
/// use the events themselves; a bot that handles them as well hears of each
/// change twice.
///
/// It needs the intent for reactions where the message is (Guild Message
/// Reactions or Direct Message Reactions), which registering a handler adds.
///
/// # Examples
///
/// ```no_run
/// use rda::event::ReactionsChanged;
/// use rda::prelude::*;
///
/// # fn build(builder: ClientBuilder) -> ClientBuilder {
/// builder.on(async |changed: ReactionsChanged, ctx: EventCtx| {
///     if changed.concerns("⭐") {
///         let message = changed.channel_id.message(&ctx, changed.message_id).await?;
///         let stars = message.reactions.iter().flatten().find(|one| one.emoji == "⭐");
///         println!("{} stars", stars.map_or(0, |stars| stars.count));
///     }
///     Ok(())
/// })
/// # }
/// ```
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ReactionsChanged {
    /// The guild of the message; `None` in a DM.
    pub guild_id: Option<GuildId>,
    /// The channel or thread of the message.
    pub channel_id: ChannelId,
    /// The message.
    pub message_id: MessageId,
    /// The emoji that was added or removed; `None` when all reactions of the
    /// message were removed at once.
    pub emoji: Option<MessageReactionEmoji>,
}

impl ReactionsChanged {
    /// Whether the number of reactions with `emoji` may have changed: it is
    /// the emoji of the change, or all reactions were removed. Takes what an
    /// emoji of a reaction can be compared with, such as `"⭐"`.
    pub fn concerns<E>(&self, emoji: &E) -> bool
    where
        E: ?Sized,
        MessageReactionEmoji: PartialEq<E>,
    {
        self.emoji.as_ref().is_none_or(|changed| changed == emoji)
    }
}

impl Event for ReactionsChanged {
    const KINDS: &'static [EventKind] = &[
        EventKind::MessageReactionAdd,
        EventKind::MessageReactionRemove,
        EventKind::MessageReactionRemoveAll,
        EventKind::MessageReactionRemoveEmoji,
    ];

    fn from_dispatch(dispatch: &DispatchEvent) -> Option<Self> {
        let (guild_id, channel_id, message_id, emoji) = match dispatch {
            DispatchEvent::MessageReactionAdd(it) => {
                (it.guild_id, it.channel_id, it.message_id, Some(&it.emoji))
            }
            DispatchEvent::MessageReactionRemove(it) => {
                (it.guild_id, it.channel_id, it.message_id, Some(&it.emoji))
            }
            DispatchEvent::MessageReactionRemoveEmoji(it) => {
                (it.guild_id, it.channel_id, it.message_id, Some(&it.emoji))
            }
            DispatchEvent::MessageReactionRemoveAll(it) => {
                (it.guild_id, it.channel_id, it.message_id, None)
            }
            _ => return None,
        };
        Some(Self {
            guild_id,
            channel_id,
            message_id,
            emoji: emoji.cloned(),
        })
    }
}

impl EventImpl for ReactionsChanged {
    const HAS_OLD: bool = false;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event<E: Event>(kind: EventKind, json: &str) -> E {
        let dispatch = DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap();
        E::from_dispatch(&dispatch).unwrap()
    }

    #[test]
    fn deleted_messages_come_one_or_many() {
        let one: MessagesDeleted = event(
            EventKind::MessageDelete,
            r#"{"id":"5","channel_id":"4","guild_id":"1"}"#,
        );
        assert_eq!(one.ids, [MessageId::new(5).unwrap()]);
        assert_eq!(one.guild_id, GuildId::new(1));
        let many: MessagesDeleted = event(
            EventKind::MessageDeleteBulk,
            r#"{"ids":["5","6"],"channel_id":"4"}"#,
        );
        assert_eq!((many.ids.len(), many.guild_id), (2, None));
        assert_eq!(many.channel_id, one.channel_id);
    }

    #[test]
    fn reactions_change_in_four_ways() {
        const PLACE: &str = r#""message_id":"5","channel_id":"4","guild_id":"1""#;
        let emoji = r#""emoji":{"id":null,"name":"⭐"}"#;
        let user = r#""user_id":"7","type":0,"burst":false,"burst_colors":[]"#;
        for (kind, more) in [
            (EventKind::MessageReactionAdd, format!(",{emoji},{user}")),
            (EventKind::MessageReactionRemove, format!(",{emoji},{user}")),
            (EventKind::MessageReactionRemoveEmoji, format!(",{emoji}")),
        ] {
            let changed: ReactionsChanged = event(kind, &format!("{{{PLACE}{more}}}"));
            assert!(changed.concerns("⭐"), "{kind:?}");
            assert!(!changed.concerns("🎉"), "{kind:?}");
        }
        let kind = EventKind::MessageReactionRemoveAll;
        let cleared: ReactionsChanged = event(kind, &format!("{{{PLACE}}}"));
        assert_eq!(cleared.emoji, None);
        assert!(cleared.concerns("⭐") && cleared.concerns("🎉"));
    }
}
