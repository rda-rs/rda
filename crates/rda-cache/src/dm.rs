//! Direct message channels, kept once for all shards.
//!
//! Discord sends no channel events for DM channels; the cache learns them
//! from the messages in them. All DMs arrive on shard 0, so in practice
//! one task writes them; like users, they are last-writer-wins.

use std::time::Duration;

use rda_base::time::Wall;
use rda_model::gateway::MessageCreate;
use rda_model::id::{ChannelId, MessageId, UserId};

use crate::Cache;

/// The global DM channel map.
pub(crate) type DmChannels = crate::ConcurrentMap<ChannelId, CachedDmChannel>;

/// A direct message channel the bot received a message in, as the cache
/// keeps it with [`CachePolicy::dm_channels`](crate::CachePolicy::dm_channels)
/// on.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CachedDmChannel {
    /// The channel's ID.
    pub id: ChannelId,
    /// The user the bot talks to in the channel; `None` while the cache
    /// has only seen messages the bot sent itself.
    pub recipient_id: Option<UserId>,
    /// The last message the cache saw in the channel. Its creation time
    /// tells how long the channel has been idle.
    pub last_message_id: MessageId,
}

impl Cache {
    /// DM channel `id`, if cached.
    ///
    /// DM channels are cached only with
    /// [`CachePolicy::dm_channels`](crate::CachePolicy::dm_channels) on,
    /// from the `MESSAGE_CREATE` events in them (Discord sends no channel
    /// events for DMs), and leave again when
    /// [`Sweeper::IdleDmChannels`](crate::Sweeper::IdleDmChannels) finds
    /// them idle.
    pub fn dm_channel(&self, id: ChannelId) -> Option<CachedDmChannel> {
        self.dm_channels.pin().get(&id).copied()
    }

    /// The cached DM channel with user `user`, if any. It visits every
    /// cached DM channel. See [`dm_channel`](Self::dm_channel).
    pub fn dm_channel_with(&self, user: UserId) -> Option<CachedDmChannel> {
        self.dm_channels
            .pin()
            .values()
            .find(|channel| channel.recipient_id == Some(user))
            .copied()
    }

    /// How many DM channels the cache holds.
    pub fn dm_channel_count(&self) -> usize {
        self.dm_channels.len()
    }

    /// Notes the DM channel of `message`, a message without a guild.
    pub(crate) fn dm_message(&self, message: &MessageCreate) {
        if !self.policy.dm_channels || message.guild_id.is_some() {
            return;
        }
        let author = message.author.id;
        let from_bot = self.current_user_id() == Some(author);
        self.dm_channels.pin().update_or_insert(
            message.channel_id,
            |channel| CachedDmChannel {
                recipient_id: if from_bot {
                    channel.recipient_id
                } else {
                    Some(author)
                },
                // Events can arrive out of order across reconnects.
                last_message_id: channel.last_message_id.max(message.id),
                ..*channel
            },
            CachedDmChannel {
                id: message.channel_id,
                recipient_id: (!from_bot).then_some(author),
                last_message_id: message.id,
            },
        );
    }

    /// Removes the DM channels whose last message is older than
    /// `idle_for` at `now`; returns how many. A channel that got a new
    /// message meanwhile is checked again and kept.
    pub(crate) fn sweep_idle_dm_channels(&self, idle_for: Duration, now: Wall) -> usize {
        let idle = |channel: &CachedDmChannel| {
            channel
                .last_message_id
                .created_at()
                .to_wall()
                .saturating_add(idle_for)
                <= now
        };
        let channels = self.dm_channels.pin();
        let candidates: Vec<ChannelId> = channels
            .values()
            .filter(|channel| idle(channel))
            .map(|channel| channel.id)
            .collect();
        candidates
            .into_iter()
            .filter(|id| {
                matches!(
                    channels.remove_if(id, |_, channel| idle(channel)),
                    Ok(Some(_))
                )
            })
            .count()
    }
}
