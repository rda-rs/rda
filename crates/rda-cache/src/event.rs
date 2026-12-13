//! Events the cache produces in place of the gateway events that caused
//! them.

use std::sync::Arc;

use rda_model::guild::GuildChannel;
use rda_model::id::{ChannelId, GuildId};

/// A change the cache noticed that a plain gateway event would describe
/// badly. [`Cache::apply`](crate::Cache::apply) returns it, and the event
/// pipeline delivers it **instead of** the gateway event.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum CacheEvent {
    /// The bot lost sight of a channel: Discord now sends it obfuscated.
    ///
    /// The cache keeps only the channel's reliable fields, evicts its
    /// threads (the bot gets no more events for them, so they would go
    /// stale), and reports the channel's permissions as unknown. Delivered
    /// instead of the `CHANNEL_UPDATE`, whose fields would all look changed.
    ChannelHidden {
        /// The channel's guild.
        guild_id: GuildId,
        /// The channel's ID.
        id: ChannelId,
        /// The channel's data from before it was hidden, if the cache had
        /// it.
        last_known: Option<Arc<GuildChannel>>,
    },
    /// The bot can see a channel again, for example after a permission
    /// change. Delivered instead of the `CHANNEL_UPDATE`. If the parent
    /// category was hidden too, it gets its own `ChannelRevealed`.
    ChannelRevealed {
        /// The channel's full data.
        channel: Arc<GuildChannel>,
    },
}

impl CacheEvent {
    /// The guild the event belongs to.
    pub fn guild_id(&self) -> GuildId {
        match self {
            Self::ChannelHidden { guild_id, .. } => *guild_id,
            Self::ChannelRevealed { channel } => channel.guild_id,
        }
    }

    /// The channel the event is about.
    pub fn channel_id(&self) -> ChannelId {
        match self {
            Self::ChannelHidden { id, .. } => *id,
            Self::ChannelRevealed { channel } => channel.id,
        }
    }
}
