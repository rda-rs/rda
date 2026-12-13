//! An in-memory Discord cache with per-resource policies, sweepers and snapshots. It is synchronous and has no runtime dependency.
//!
//! This crate is part of RDA and is in early development. So far the
//! [`Cache`] keeps guilds with their state, metadata, roles and channels
//! (including channels Discord obfuscates because the bot cannot see them),
//! updated from gateway events with [`Cache::apply`].
//!
//! # Reading and writing
//!
//! Reads never block on writes: a guild's structure is an immutable version
//! behind an atomic pointer, and a reader keeps the version it loaded for as
//! long as it likes. Each guild has **one writer**, the processing task of
//! its shard, which applies events in the order Discord sent them; nothing
//! else writes. A structure write copies the guild's roles and channels,
//! which is cheap because those change rarely.
//!
//! # Examples
//!
//! ```
//! use rda_cache::{Cache, GuildCacheState};
//! use rda_model::gateway::{DispatchEvent, EventKind};
//! use rda_model::id::GuildId;
//!
//! let cache = Cache::new();
//! let mut data = br#"{"id":"1","unavailable":true}"#.to_vec();
//! let event = DispatchEvent::from_json(EventKind::GuildCreate, &mut data).unwrap();
//! cache.apply(&event);
//! let guild = cache.guild(GuildId::new(1).unwrap()).unwrap();
//! assert_eq!(guild.state(), GuildCacheState::Unavailable);
//! ```

mod guild;

use std::collections::HashMap;
use std::sync::Arc;

use rda_base as _;
use rda_model::channel::Channel;
use rda_model::gateway::{DispatchEvent, GuildCreate, Ready};
use rda_model::guild::{GuildChannel, GuildRole};
use rda_model::id::GuildId;

pub use self::guild::{
    CachedChannel, GuildCache, GuildCacheState, GuildStructure, ObfuscatedChannel,
};

/// The in-memory cache. See the [crate docs](crate).
#[derive(Default)]
pub struct Cache {
    guilds: papaya::HashMap<GuildId, Arc<GuildCache>>,
}

impl std::fmt::Debug for Cache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Cache")
            .field("guilds", &self.guilds.len())
            .finish_non_exhaustive()
    }
}

impl Cache {
    /// An empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Guild `id`, if the cache knows it (in any state).
    pub fn guild(&self, id: GuildId) -> Option<Arc<GuildCache>> {
        self.guilds.pin().get(&id).cloned()
    }

    /// How many guilds the cache knows.
    pub fn guild_count(&self) -> usize {
        self.guilds.len()
    }

    /// Updates the cache from a gateway event.
    ///
    /// Call it for every event of a shard, in the order Discord sent them,
    /// from one task per shard (a guild belongs to one shard, so each guild
    /// has a single writer). Events the cache does not keep are ignored, as
    /// are changes to guilds it does not know.
    pub fn apply(&self, event: &DispatchEvent) {
        match event {
            DispatchEvent::Ready(ready) => self.ready(ready),
            DispatchEvent::GuildCreate(guild) => self.guild_create(guild),
            DispatchEvent::GuildUpdate(guild) => self.with_guild(guild.id, |cache| {
                cache.update(|structure| {
                    structure.name = guild.name.clone();
                    structure.owner_id = Some(guild.owner_id);
                    structure.roles = roles(&guild.roles);
                });
            }),
            DispatchEvent::GuildDelete(guild) => {
                // discord: developers/events/gateway-events.mdx, "Guild
                // Delete": `unavailable` set means an outage; unset means
                // the bot left or was removed.
                if guild.unavailable == Some(true) {
                    self.with_guild(guild.id, |cache| {
                        cache.set_state(GuildCacheState::Unavailable)
                    });
                } else {
                    self.guilds.pin().remove(&guild.id);
                }
            }
            DispatchEvent::ChannelCreate(channel) | DispatchEvent::ChannelUpdate(channel) => {
                if let Channel::Guild(channel) = &**channel {
                    self.with_guild(channel.guild_id, |cache| {
                        cache.update(|structure| {
                            structure
                                .channels
                                .insert(channel.id, CachedChannel::from_channel(channel));
                        });
                    });
                }
            }
            DispatchEvent::ChannelDelete(channel) => {
                if let Channel::Guild(channel) = &**channel {
                    self.with_guild(channel.guild_id, |cache| {
                        cache.update(|structure| {
                            structure.channels.remove(&channel.id);
                        });
                    });
                }
            }
            DispatchEvent::GuildRoleCreate(event) | DispatchEvent::GuildRoleUpdate(event) => {
                self.with_guild(event.guild_id, |cache| {
                    cache.update(|structure| {
                        structure
                            .roles
                            .insert(event.role.id, Arc::new(event.role.clone()));
                    });
                });
            }
            DispatchEvent::GuildRoleDelete(event) => self.with_guild(event.guild_id, |cache| {
                cache.update(|structure| {
                    structure.roles.remove(&event.role_id);
                });
            }),
            _ => {}
        }
    }

    /// A new session: the guilds `READY` lists are loading (or stale, if the
    /// cache has them from an earlier session), and guilds of the same shard
    /// that it does not list are gone.
    fn ready(&self, ready: &Ready) {
        let listed: std::collections::HashSet<GuildId> =
            ready.guilds.iter().map(|guild| guild.id).collect();
        let shard = match ready.shard.as_deref() {
            Some(&[number, total]) if total > 0 => Some((number, total)),
            _ => None,
        };
        let guilds = self.guilds.pin();
        for (id, cache) in guilds.iter() {
            if listed.contains(id) {
                cache.set_state(GuildCacheState::Stale);
            } else if shard.is_none_or(|(number, total)| shard_of(*id, total) == number) {
                guilds.remove(id);
            }
        }
        for id in listed {
            if !guilds.contains_key(&id) {
                guilds.insert(
                    id,
                    Arc::new(GuildCache::new(empty(id), GuildCacheState::Loading)),
                );
            }
        }
    }

    fn guild_create(&self, guild: &GuildCreate) {
        match guild {
            GuildCreate::Available(guild) => {
                let channels = guild
                    .channels
                    .iter()
                    .filter_map(|channel| match channel {
                        Channel::Guild(channel) => Some(channel),
                        _ => None,
                    })
                    .map(|channel: &GuildChannel| {
                        (channel.id, CachedChannel::from_channel(channel))
                    })
                    .collect();
                let structure = GuildStructure {
                    id: guild.id,
                    name: guild.name.clone(),
                    owner_id: Some(guild.owner_id),
                    roles: roles(&guild.roles),
                    channels,
                };
                let guilds = self.guilds.pin();
                match guilds.get(&guild.id) {
                    // Readers holding the old entry see the new version too.
                    Some(cache) => {
                        cache.replace(structure);
                        cache.set_state(GuildCacheState::Ready);
                    }
                    None => {
                        guilds.insert(
                            guild.id,
                            Arc::new(GuildCache::new(structure, GuildCacheState::Ready)),
                        );
                    }
                }
            }
            GuildCreate::Unavailable(guild) => {
                let guilds = self.guilds.pin();
                match guilds.get(&guild.id) {
                    Some(cache) => cache.set_state(GuildCacheState::Unavailable),
                    None => {
                        guilds.insert(
                            guild.id,
                            Arc::new(GuildCache::new(
                                empty(guild.id),
                                GuildCacheState::Unavailable,
                            )),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn with_guild(&self, id: GuildId, change: impl FnOnce(&GuildCache)) {
        if let Some(cache) = self.guilds.pin().get(&id) {
            change(cache);
        }
    }
}

fn roles(roles: &[GuildRole]) -> HashMap<rda_model::id::RoleId, Arc<GuildRole>> {
    roles
        .iter()
        .map(|role| (role.id, Arc::new(role.clone())))
        .collect()
}

/// The structure of a guild whose data has not arrived.
fn empty(id: GuildId) -> GuildStructure {
    GuildStructure {
        id,
        name: rda_model::str::Str::default(),
        owner_id: None,
        roles: HashMap::new(),
        channels: HashMap::new(),
    }
}

// discord: developers/events/gateway.mdx, "Sharding":
// shard_id = (guild_id >> 22) % num_shards
fn shard_of(guild: GuildId, total: i64) -> i64 {
    i64::try_from((guild.get() >> 22) % total.unsigned_abs()).unwrap_or(-1)
}

#[cfg(test)]
mod tests;
