//! Channels: channels and threads: text, voice, stage, forum and DM channels, and their settings.
//!
//! The types here are generated from Discord's OpenAPI schema.

use crate::format::{Mention, Mentionable};
pub use crate::generated::channel::*;
use crate::id::{ChannelId, GuildId};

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
