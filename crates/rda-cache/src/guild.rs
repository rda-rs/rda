//! A cached guild: its state and its structure (metadata, roles, channels).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use arc_swap::ArcSwap;
use rda_model::channel::ChannelType;
use rda_model::guild::{GuildChannel, GuildRole};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::permissions::{ChannelView, GuildView, Permissions, VisibleChannel};
use rda_model::str::Str;

/// How complete and current a cached guild is.
///
/// Only [`Ready`](Self::Ready) data is complete. In every other state,
/// permission checks against the cache should treat the guild as unknown.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GuildCacheState {
    /// Listed in `READY`; its `GUILD_CREATE` has not arrived yet.
    Loading,
    /// Complete and current.
    Ready,
    /// From an earlier session: a new `READY` listed it, and its new
    /// `GUILD_CREATE` (which replaces it) has not arrived yet.
    Stale,
    /// Something may have left the data torn (a failed cache update); it is
    /// refreshed.
    Suspect,
    /// Discord cannot send the guild right now (an outage).
    Unavailable,
}

impl GuildCacheState {
    const fn to_u8(self) -> u8 {
        match self {
            Self::Loading => 0,
            Self::Ready => 1,
            Self::Stale => 2,
            Self::Suspect => 3,
            Self::Unavailable => 4,
        }
    }

    const fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Loading,
            1 => Self::Ready,
            2 => Self::Stale,
            3 => Self::Suspect,
            _ => Self::Unavailable,
        }
    }
}

/// A channel the bot cannot see: Discord sends only these fields for real
/// and obfuscates the rest, so the rest is not kept.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ObfuscatedChannel {
    /// The channel's ID.
    pub id: ChannelId,
    /// The channel type.
    pub kind: ChannelType,
    /// The sorting position.
    pub position: i64,
    /// The parent category.
    pub parent_id: Option<ChannelId>,
}

/// A cached guild channel.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum CachedChannel {
    /// A channel the bot can see, with all its data.
    Visible(Arc<GuildChannel>),
    /// A channel the bot cannot see. Its permissions in the cache are
    /// always unknown.
    Obfuscated(ObfuscatedChannel),
}

// discord: developers/resources/channel.mdx, "Channel Flags"
// (CHANNEL_OBFUSCATED) and "Obfuscated Channels"
/// The channel flag Discord sets on channels whose metadata it obfuscated.
const CHANNEL_OBFUSCATED: i64 = 1 << 17;

impl CachedChannel {
    /// Caches `channel`, keeping only the reliable fields if Discord
    /// obfuscated it.
    pub(crate) fn from_channel(channel: &GuildChannel) -> Self {
        if channel.flags & CHANNEL_OBFUSCATED != 0 {
            Self::Obfuscated(ObfuscatedChannel {
                id: channel.id,
                kind: channel.kind,
                position: channel.position,
                parent_id: channel.parent_id,
            })
        } else {
            Self::Visible(Arc::new(channel.clone()))
        }
    }

    /// The channel's ID.
    pub fn id(&self) -> ChannelId {
        match self {
            Self::Visible(channel) => channel.id,
            Self::Obfuscated(channel) => channel.id,
        }
    }

    /// The channel type.
    pub fn kind(&self) -> ChannelType {
        match self {
            Self::Visible(channel) => channel.kind,
            Self::Obfuscated(channel) => channel.kind,
        }
    }

    /// The sorting position (reliable even for obfuscated channels).
    pub fn position(&self) -> i64 {
        match self {
            Self::Visible(channel) => channel.position,
            Self::Obfuscated(channel) => channel.position,
        }
    }

    /// The parent category (reliable even for obfuscated channels).
    pub fn parent_id(&self) -> Option<ChannelId> {
        match self {
            Self::Visible(channel) => channel.parent_id,
            Self::Obfuscated(channel) => channel.parent_id,
        }
    }

    /// The channel's data, if the bot can see it.
    pub fn visible(&self) -> Option<&Arc<GuildChannel>> {
        match self {
            Self::Visible(channel) => Some(channel),
            Self::Obfuscated(_) => None,
        }
    }
}

/// The rarely changing part of a cached guild, as one consistent version:
/// metadata, roles and channels.
///
/// A [`GuildCache`] swaps in a new version on every change, so a structure a
/// reader holds never changes under it, and a permission computed from it
/// reads roles and overwrites from the same moment.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct GuildStructure {
    /// The guild's ID.
    pub id: GuildId,
    /// The guild's name.
    pub name: Str,
    /// The guild owner's user ID; `None` until the guild's data arrived.
    pub owner_id: Option<UserId>,
    pub(crate) roles: HashMap<RoleId, Arc<GuildRole>>,
    pub(crate) channels: HashMap<ChannelId, CachedChannel>,
}

impl GuildStructure {
    /// Role `id`, if the guild has it.
    pub fn role(&self, id: RoleId) -> Option<&Arc<GuildRole>> {
        self.roles.get(&id)
    }

    /// The guild's roles, in no particular order.
    pub fn roles(&self) -> impl Iterator<Item = &Arc<GuildRole>> {
        self.roles.values()
    }

    /// Channel `id` (visible or obfuscated), if the guild has it. Threads are
    /// not channels here.
    pub fn channel(&self, id: ChannelId) -> Option<&CachedChannel> {
        self.channels.get(&id)
    }

    /// The guild's channels, in no particular order.
    pub fn channels(&self) -> impl Iterator<Item = &CachedChannel> {
        self.channels.values()
    }
}

impl GuildView for GuildStructure {
    fn id(&self) -> GuildId {
        self.id
    }

    fn owner_id(&self) -> Option<UserId> {
        self.owner_id
    }

    fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
        self.roles.get(&role).map(|role| role.permissions)
    }

    fn channel(&self, channel: ChannelId) -> Option<ChannelView<'_>> {
        Some(match self.channels.get(&channel)? {
            CachedChannel::Visible(channel) => ChannelView::Visible(VisibleChannel::new(
                channel.kind,
                channel.permission_overwrites.as_deref().unwrap_or_default(),
            )),
            CachedChannel::Obfuscated(_) => ChannelView::Obfuscated,
        })
    }
}

/// One cached guild. See [`Cache::guild`](crate::Cache::guild).
#[derive(Debug)]
pub struct GuildCache {
    id: GuildId,
    state: AtomicU8,
    structure: ArcSwap<GuildStructure>,
}

impl GuildCache {
    pub(crate) fn new(structure: GuildStructure, state: GuildCacheState) -> Self {
        Self {
            id: structure.id,
            state: AtomicU8::new(state.to_u8()),
            structure: ArcSwap::from_pointee(structure),
        }
    }

    /// The guild's ID.
    pub fn id(&self) -> GuildId {
        self.id
    }

    /// How complete and current the guild's data is.
    pub fn state(&self) -> GuildCacheState {
        GuildCacheState::from_u8(self.state.load(Ordering::Acquire))
    }

    /// The current version of the guild's structure. Holding it never
    /// blocks the cache; it just stays the version it was.
    pub fn structure(&self) -> Arc<GuildStructure> {
        self.structure.load_full()
    }

    pub(crate) fn set_state(&self, state: GuildCacheState) {
        self.state.store(state.to_u8(), Ordering::Release);
    }

    /// Replaces the structure with a changed copy. Only the guild's single
    /// writer calls this, so no update is lost.
    pub(crate) fn update(&self, change: impl FnOnce(&mut GuildStructure)) {
        let mut structure = GuildStructure::clone(&self.structure.load());
        change(&mut structure);
        self.structure.store(Arc::new(structure));
    }

    pub(crate) fn replace(&self, structure: GuildStructure) {
        self.structure.store(Arc::new(structure));
    }
}
