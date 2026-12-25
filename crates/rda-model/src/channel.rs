//! Channels: channels and threads: text, voice, stage, forum and DM channels, and their settings.
//!
//! The types here are generated from Discord's OpenAPI schema.

use crate::format::{Mention, Mentionable};
pub use crate::generated::channel::*;
use crate::id::{ChannelId, GuildId};

/// What can be done in channels of a type.
///
/// Each answer is `false` for a type this version of RDA does not know: test
/// for what you need, not for the opposite.
///
/// # Examples
///
/// ```
/// use rda_model::channel::ChannelType;
///
/// assert!(ChannelType::AnnouncementThread.is_thread());
/// // Voice and stage channels have a chat of their own.
/// assert!(ChannelType::GuildVoice.is_text_based());
/// // A forum has posts, which are threads, but takes no messages itself.
/// assert!(!ChannelType::GuildForum.is_text_based());
/// ```
// discord: developers/resources/channel.mdx, "Channel Types";
// developers/topics/threads.mdx ("Thread fields", "Forums").
impl ChannelType {
    /// Whether it is a thread: a public, private or announcement one. Posts
    /// of forum and media channels are public threads.
    pub const fn is_thread(self) -> bool {
        matches!(
            self,
            Self::AnnouncementThread | Self::PublicThread | Self::PrivateThread
        )
    }

    /// Whether members can talk in it: a voice or a stage channel.
    pub const fn is_voice_based(self) -> bool {
        matches!(self, Self::GuildVoice | Self::GuildStageVoice)
    }

    /// Whether it holds messages: text and announcement channels, threads,
    /// direct and group messages, and voice and stage channels, which have a
    /// chat. Not categories, nor forum and media channels, whose messages are
    /// in their posts.
    pub const fn is_text_based(self) -> bool {
        self.is_thread()
            || self.is_voice_based()
            || matches!(
                self,
                Self::GuildText | Self::GuildAnnouncement | Self::Dm | Self::GroupDm
            )
    }

    /// Whether a bot can send a message to it by its ID, if it has the
    /// permission: every [text-based](Self::is_text_based) type but group
    /// messages, where a bot is not a member and can only answer
    /// interactions.
    ///
    /// This says nothing about permissions, nor whether a thread is locked or
    /// a member accepts direct messages.
    pub const fn is_sendable(self) -> bool {
        self.is_text_based() && !matches!(self, Self::GroupDm)
    }
}

impl Thread {
    /// The thread's mention, `<#id>`: a link to the thread. The same as
    /// [`ChannelId::mention`] on [`id`](Self::id).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::channel::Thread;
    ///
    /// fn opened(thread: &Thread) -> String {
    ///     format!("Your ticket is {}.", thread.mention())
    /// }
    /// # let _ = opened;
    /// ```
    pub fn mention(&self) -> Mention {
        self.id.mention()
    }
}

impl Channel {
    /// The channel's ID, whatever its kind; `None` only for a channel of a
    /// kind this version of RDA does not know whose raw object carries no
    /// readable `id`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::channel::Channel;
    ///
    /// let channel: Channel =
    ///     serde_json::from_str(r#"{"id": "41771983423143937", "type": 99}"#).unwrap();
    /// assert_eq!(channel.id().map(|id| id.get()), Some(41771983423143937));
    /// ```
    pub fn id(&self) -> Option<ChannelId> {
        match self {
            Self::Guild(channel) => Some(channel.id),
            Self::Dm(channel) => Some(channel.id),
            Self::GroupDm(channel) => Some(channel.id),
            Self::Thread(channel) => Some(channel.id),
            Self::Unknown { raw, .. } => raw.get("id")?.as_str()?.parse().ok(),
        }
    }

    /// The guild the channel or thread is in; `None` for a DM, a group DM,
    /// and a channel of a kind this version of RDA does not know whose raw
    /// object names none.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::channel::Channel;
    ///
    /// let channel: Channel =
    ///     serde_json::from_str(r#"{"id": "2", "type": 99, "guild_id": "1"}"#).unwrap();
    /// assert_eq!(channel.guild_id().map(|id| id.get()), Some(1));
    /// ```
    pub fn guild_id(&self) -> Option<GuildId> {
        match self {
            Self::Guild(channel) => Some(channel.guild_id),
            Self::Thread(channel) => Some(channel.guild_id),
            Self::Dm(_) | Self::GroupDm(_) => None,
            Self::Unknown { raw, .. } => raw.get("guild_id")?.as_str()?.parse().ok(),
        }
    }

    /// The channel's mention, `<#id>`: a link to the channel; `None` when
    /// the [ID](Self::id) is unknown.
    ///
    /// A DM or group DM mention opens the conversation only for its
    /// participants.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::channel::Channel;
    ///
    /// fn link(channel: &Channel) -> String {
    ///     channel
    ///         .mention()
    ///         .map_or_else(|| "an unknown channel".to_owned(), |mention| mention.to_string())
    /// }
    /// # let _ = link;
    /// ```
    pub fn mention(&self) -> Option<Mention> {
        self.id().map(ChannelId::mention)
    }
}

impl Mentionable for Thread {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_channel_type_knows_what_it_is_for() {
        // [thread, voice, text, sendable]
        let expected = [
            (ChannelType::GuildText, [false, false, true, true]),
            (ChannelType::Dm, [false, false, true, true]),
            (ChannelType::GuildVoice, [false, true, true, true]),
            (ChannelType::GroupDm, [false, false, true, false]),
            (ChannelType::GuildCategory, [false; 4]),
            (ChannelType::GuildAnnouncement, [false, false, true, true]),
            (ChannelType::AnnouncementThread, [true, false, true, true]),
            (ChannelType::PublicThread, [true, false, true, true]),
            (ChannelType::PrivateThread, [true, false, true, true]),
            (ChannelType::GuildStageVoice, [false, true, true, true]),
            (ChannelType::GuildDirectory, [false; 4]),
            (ChannelType::GuildForum, [false; 4]),
            (ChannelType::GuildMedia, [false; 4]),
            (ChannelType::from_value(99), [false; 4]),
        ];
        for (kind, answers) in expected {
            assert_eq!(
                [
                    kind.is_thread(),
                    kind.is_voice_based(),
                    kind.is_text_based(),
                    kind.is_sendable()
                ],
                answers,
                "{kind:?}"
            );
        }
    }
}
