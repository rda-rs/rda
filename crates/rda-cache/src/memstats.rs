//! Estimated memory per resource (the `memstats` feature).
//!
//! The cache does not measure allocations: it multiplies the entry counts
//! of [`CacheStats`] by a per-entry estimate. Messages are the exception;
//! the message store already weighs each message by its size.

use std::mem::size_of;
use std::sync::Arc;

use rda_model::automod::AutoModerationRule;
use rda_model::channel::{StageInstance, Thread};
use rda_model::gateway::{GatewayIntegration, InviteCreate, Presence};
use rda_model::guild::{Emoji, Guild, GuildChannel, GuildRole, GuildSticker, SoundboardSound};
use rda_model::id::{
    AutoModerationRuleId, ChannelId, EmojiId, EntitlementId, GuildId, IntegrationId, RoleId,
    ScheduledEventId, SoundboardSoundId, StageInstanceId, StickerId, SubscriptionId, UserId,
};
use rda_model::monetization::{Entitlement, Subscription};
use rda_model::scheduled_event::AnyScheduledEvent;
use rda_model::str::Str;
use rda_model::user::User;
use rda_model::voice::VoiceState;

use crate::guild::{GuildCache, GuildStructure};
use crate::member::{CachedMember, CachedThreadMember};
use crate::user::UserEntry;
use crate::{Cache, CacheResource, CacheStats, CachedDmChannel};

/// The header of an `Arc` allocation: the strong and weak counts.
const ARC_HEADER: u64 = 16;

/// The bytes a map spends on one entry of `slot` bytes: hash tables are
/// kept about 65% full on average, so each entry pays for ~1.54 slots.
const fn slot(slot: usize) -> u64 {
    (slot as u64 * 20).div_ceil(13)
}

/// An `Arc<V>` stored under a `K` key, plus `heap` bytes the value owns
/// (strings, lists).
const fn shared<K, V>(heap: u64) -> u64 {
    slot(size_of::<K>() + size_of::<Arc<V>>()) + ARC_HEADER + size_of::<V>() as u64 + heap
}

/// A `V` stored by value under a `K` key, plus `heap` bytes it owns.
const fn inline<K, V>(heap: u64) -> u64 {
    slot(size_of::<K>() + size_of::<V>()) + heap
}

impl CacheResource {
    /// The estimated memory of one cached entry of the resource, in bytes.
    ///
    /// It adds the size of the cached struct, the `Arc` that shares it,
    /// its share of the hash map (at the average fill of ~65%) and a fixed
    /// allowance for what the entry owns on the heap: 32 bytes for small
    /// entries such as roles, emojis or bans (a name), 64 for channels,
    /// threads, stickers, invites and integrations (names, topics,
    /// overwrites), 128 for scheduled events, 256 for presences
    /// (activities) and auto moderation rules (keyword lists), and 512 for
    /// a guild's metadata. A member counts 24 bytes for its roles and
    /// nickname, a user 32. These allowances are averages: an entry with
    /// long texts or many activities costs more.
    ///
    /// A guild entry also counts its cache's own structures (the locks and
    /// empty maps every guild has). A message's size is weighed one by one
    /// instead (see [`CacheStats::message_bytes`]); this returns the 8
    /// bytes its ID takes in its channel's list.
    pub const fn entry_bytes(self) -> u64 {
        match self {
            Self::Guilds => {
                shared::<GuildId, GuildCache>(0)
                    + ARC_HEADER
                    + size_of::<GuildStructure>() as u64
                    + ARC_HEADER
                    + size_of::<Guild>() as u64
                    + 512
            }
            Self::Channels => shared::<ChannelId, GuildChannel>(64),
            Self::Roles => shared::<RoleId, GuildRole>(32),
            Self::Threads => shared::<ChannelId, Thread>(64),
            Self::ThreadMembers => inline::<UserId, CachedThreadMember>(0),
            Self::Members => shared::<UserId, CachedMember>(24),
            Self::Users => shared::<UserId, UserEntry>(ARC_HEADER + size_of::<User>() as u64 + 32),
            Self::Emojis => shared::<EmojiId, Emoji>(32),
            Self::Stickers => shared::<StickerId, GuildSticker>(64),
            Self::StageInstances => shared::<StageInstanceId, StageInstance>(32),
            Self::ScheduledEvents => shared::<ScheduledEventId, AnyScheduledEvent>(128),
            Self::Entitlements => shared::<EntitlementId, Entitlement>(0),
            Self::Subscriptions => shared::<SubscriptionId, Subscription>(32),
            Self::SoundboardSounds => shared::<SoundboardSoundId, SoundboardSound>(32),
            Self::AutoModerationRules => shared::<AutoModerationRuleId, AutoModerationRule>(256),
            Self::Integrations => shared::<IntegrationId, GatewayIntegration>(64),
            Self::Presences => shared::<UserId, Presence>(256),
            Self::VoiceStates => shared::<UserId, VoiceState>(32),
            Self::Bans => shared::<UserId, User>(32),
            Self::Invites => shared::<Str, InviteCreate>(64),
            Self::DmChannels => inline::<ChannelId, CachedDmChannel>(0),
            Self::Messages => size_of::<u64>() as u64,
        }
    }
}

impl CacheStats {
    /// How many entries of `resource` these statistics count.
    pub const fn count(&self, resource: CacheResource) -> usize {
        match resource {
            CacheResource::Guilds => self.guilds,
            CacheResource::Channels => self.channels,
            CacheResource::Roles => self.roles,
            CacheResource::Threads => self.threads,
            CacheResource::ThreadMembers => self.thread_members,
            CacheResource::Members => self.members,
            CacheResource::Users => self.users,
            CacheResource::Emojis => self.emojis,
            CacheResource::Stickers => self.stickers,
            CacheResource::StageInstances => self.stage_instances,
            CacheResource::ScheduledEvents => self.scheduled_events,
            CacheResource::Entitlements => self.entitlements,
            CacheResource::Subscriptions => self.subscriptions,
            CacheResource::SoundboardSounds => self.soundboard_sounds,
            CacheResource::AutoModerationRules => self.automod_rules,
            CacheResource::Integrations => self.integrations,
            CacheResource::Presences => self.presences,
            CacheResource::VoiceStates => self.voice_states,
            CacheResource::Bans => self.bans,
            CacheResource::Invites => self.invites,
            CacheResource::DmChannels => self.dm_channels,
            CacheResource::Messages => self.messages,
        }
    }

    /// The estimated memory of `resource` in bytes: its
    /// [count](Self::count) times its
    /// [per-entry estimate](CacheResource::entry_bytes); for messages,
    /// their weighed [`message_bytes`](Self::message_bytes) plus their IDs
    /// in the channel lists.
    pub const fn bytes(&self, resource: CacheResource) -> u64 {
        let entries = self.count(resource) as u64 * resource.entry_bytes();
        match resource {
            CacheResource::Messages => entries + self.message_bytes,
            _ => entries,
        }
    }

    /// The estimated memory of every resource in bytes, in the order of
    /// [`CacheResource::ALL`]. Use it for a `cache_bytes_estimate{kind}`
    /// metric or to find what to turn off when memory runs short.
    ///
    /// These are estimates (see [`CacheResource::entry_bytes`]), good for
    /// comparing resources and following trends, not for exact budgets.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::{Cache, CacheResource};
    ///
    /// let cache = Cache::new();
    /// let stats = cache.stats();
    /// for (resource, bytes) in stats.bytes_by_resource() {
    ///     println!("{resource}: {bytes} B");
    /// }
    /// assert_eq!(stats.total_bytes(), 0);
    /// ```
    pub fn bytes_by_resource(&self) -> Vec<(CacheResource, u64)> {
        CacheResource::ALL
            .iter()
            .map(|&resource| (resource, self.bytes(resource)))
            .collect()
    }

    /// The estimated memory of the whole cache in bytes: the sum of
    /// [`bytes_by_resource`](Self::bytes_by_resource).
    pub fn total_bytes(&self) -> u64 {
        CacheResource::ALL
            .iter()
            .map(|resource| self.bytes(*resource))
            .sum()
    }
}

impl crate::ModelStats {
    /// The estimated memory of one stored model besides what it owns on
    /// the heap: the model, the `Arc` that shares it and its share of the
    /// guild's model map (at the average fill of ~65%).
    pub const fn entry_bytes(&self) -> u64 {
        slot(size_of::<UserId>() + size_of::<Arc<dyn std::any::Any + Send + Sync>>())
            + ARC_HEADER
            + self.entry_size as u64
    }

    /// The estimated memory of the held models in bytes: their count times
    /// [`entry_bytes`](Self::entry_bytes), plus the sum of their
    /// [`heap_bytes`](crate::CacheModel::heap_bytes). Unlike the full
    /// resources' estimate, the heap part is what the models report, not
    /// an average.
    pub const fn bytes(&self) -> u64 {
        self.entries as u64 * self.entry_bytes() + self.heap_bytes
    }
}

impl Cache {
    /// The estimated memory of each resource, in bytes: shorthand for
    /// [`stats`](Self::stats)`().`[`bytes_by_resource`](CacheStats::bytes_by_resource)`()`.
    /// It visits every guild; call it for metrics, not on a hot path.
    pub fn bytes_by_resource(&self) -> Vec<(CacheResource, u64)> {
        self.stats().bytes_by_resource()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_are_plausible() {
        for &resource in CacheResource::ALL {
            let bytes = resource.entry_bytes();
            assert!(bytes > 0, "{resource}");
            assert!(bytes < 16 * 1024, "{resource}: {bytes}");
        }
        // Members and users stay small: they are the most numerous entries.
        // A user entry is the full `User` (about 400 bytes, including the
        // OAuth2 `email` and `verified` fields) plus map overhead.
        assert!(CacheResource::Members.entry_bytes() <= 512);
        assert!(CacheResource::Users.entry_bytes() <= 576);
    }

    #[test]
    fn bytes_follow_the_counts() {
        let stats = CacheStats {
            members: 1_000,
            users: 900,
            messages: 10,
            message_bytes: 3_000,
            ..CacheStats::default()
        };
        assert_eq!(
            stats.bytes(CacheResource::Members),
            1_000 * CacheResource::Members.entry_bytes()
        );
        assert_eq!(stats.bytes(CacheResource::Messages), 3_000 + 10 * 8);
        let by_resource = stats.bytes_by_resource();
        assert_eq!(
            by_resource.iter().map(|(_, bytes)| bytes).sum::<u64>(),
            stats.total_bytes()
        );
        assert_eq!(stats.bytes(CacheResource::Bans), 0);
        assert!(
            by_resource
                .iter()
                .all(|(resource, bytes)| *bytes == stats.bytes(*resource))
        );
    }

    #[test]
    fn a_filled_cache_reports_its_guild() {
        let cache = Cache::new();
        let mut data = include_bytes!("../../rda-model/tests/fixtures/guild_create.json").to_vec();
        let event = rda_model::gateway::DispatchEvent::from_json(
            rda_model::gateway::EventKind::GuildCreate,
            &mut data,
        )
        .unwrap();
        cache.apply(&event);
        let bytes = cache.bytes_by_resource();
        assert_eq!(
            bytes[0],
            (CacheResource::Guilds, CacheResource::Guilds.entry_bytes())
        );
        assert_eq!(
            cache.stats().total_bytes(),
            bytes.iter().map(|(_, bytes)| bytes).sum::<u64>()
        );
    }
}
