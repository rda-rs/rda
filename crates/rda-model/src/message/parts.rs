//! A message together with the messages it forwards.

use super::{
    Attachment, Message, MessageEmbed, MessageSnapshot, MessageStickerItem, MinimalContentMessage,
};
use crate::component::MessageComponent;
use crate::gateway::MessageCreate;

/// One part of what a message shows: what its author wrote, or a message it
/// forwards. From [`Message::parts`] and
/// [`MessageCreate::parts`](crate::gateway::MessageCreate::parts).
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct MessagePart<'a> {
    /// The text; empty when there is none.
    pub content: &'a str,
    /// The files.
    pub attachments: &'a [Attachment],
    /// The embeds, those of link previews included.
    pub embeds: &'a [MessageEmbed],
    /// The components: buttons, menus and, in a message with Components V2,
    /// everything it shows.
    pub components: &'a [MessageComponent],
    /// The stickers.
    pub stickers: &'a [MessageStickerItem],
    /// Whether this is a forwarded message and not what the author wrote.
    pub is_forwarded: bool,
}

impl<'a> MessagePart<'a> {
    fn forwarded(message: &'a MinimalContentMessage) -> Self {
        Self {
            content: &message.content,
            attachments: &message.attachments,
            embeds: &message.embeds,
            components: &message.components,
            stickers: message.sticker_items.as_deref().unwrap_or_default(),
            is_forwarded: true,
        }
    }
}

fn forwarded(snapshots: Option<&[MessageSnapshot]>) -> impl Iterator<Item = MessagePart<'_>> {
    let snapshots = snapshots.unwrap_or_default();
    snapshots
        .iter()
        .map(|snapshot| MessagePart::forwarded(&snapshot.message))
}

macro_rules! parts {
    ($($message:ident),*) => {$(
        impl $message {
            /// Everything the message shows: first what its author wrote,
            /// then each message it forwards.
            ///
            /// A forwarded message is not in [`content`](Self::content) or
            /// [`attachments`](Self::attachments), so a word filter or a
            /// search for files that reads only those can be passed by
            /// forwarding. The quoted message of a reply is not a part.
            ///
            /// Without the privileged Message Content intent, the parts are
            /// as empty as the fields of the message.
            ///
            /// # Examples
            ///
            /// ```
            #[doc = concat!("use ", parts!(@path $message), ";")]
            ///
            #[doc = concat!("fn has_invite(message: &", stringify!($message), ") -> bool {")]
            ///     message.parts().any(|part| part.content.contains("discord.gg/"))
            /// }
            /// # let _ = has_invite;
            /// ```
            // discord: developers/resources/message.mdx, "Message Snapshot
            // Object".
            pub fn parts(&self) -> impl Iterator<Item = MessagePart<'_>> {
                let own = MessagePart {
                    content: &self.content,
                    attachments: &self.attachments,
                    embeds: &self.embeds,
                    components: &self.components,
                    stickers: self.sticker_items.as_deref().unwrap_or_default(),
                    is_forwarded: false,
                };
                std::iter::once(own).chain(forwarded(self.message_snapshots.as_deref()))
            }
        }
    )*};
    (@path Message) => { "rda_model::message::Message" };
    (@path MessageCreate) => { "rda_model::gateway::MessageCreate" };
}

parts!(Message, MessageCreate);

#[cfg(test)]
mod tests {
    use super::*;

    const FORWARD: &str = r#"{"id":"1","channel_id":"2","type":0,"content":"look","tts":false,
        "author":{"id":"3","username":"nelly","discriminator":"0","global_name":null,"avatar":null},
        "timestamp":"2026-01-01T00:00:00+00:00","edited_timestamp":null,"mention_everyone":false,
        "mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"components":[],
        "pinned":false,"flags":0,"message_snapshots":[{"message":{"type":0,"content":"secret",
        "timestamp":"2026-01-01T00:00:00+00:00","edited_timestamp":null,"flags":0,"mentions":[],
        "mention_roles":[],"embeds":[],"components":[],
        "sticker_items":[{"id":"9","name":"Wave","format_type":1}],
        "attachments":[{"id":"4","filename":"a.png","size":1,"url":"https://cdn.example/a.png",
        "proxy_url":"https://cdn.example/a.png"}]}}]}"#;

    #[test]
    fn what_a_message_forwards_is_a_part_of_it() {
        let message: Message = serde_json::from_str(FORWARD).unwrap();
        let read: Vec<_> = message
            .parts()
            .map(|part| {
                (
                    part.content,
                    part.attachments.len(),
                    part.stickers.len(),
                    part.is_forwarded,
                )
            })
            .collect();
        assert_eq!(read, [("look", 0, 0, false), ("secret", 1, 1, true)]);

        let event: MessageCreate = serde_json::from_str(FORWARD).unwrap();
        assert_eq!(event.parts().count(), 2);
    }

    #[test]
    fn a_message_without_a_forward_has_one_part() {
        let mut message: Message = serde_json::from_str(FORWARD).unwrap();
        message.message_snapshots = None;
        assert_eq!(
            message.parts().map(|part| part.content).collect::<Vec<_>>(),
            ["look"]
        );
    }
}
