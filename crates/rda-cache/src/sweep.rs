//! Sweepers: maintenance that removes what no event will ever remove, and
//! cache statistics.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rda_base::time::{Wall, mins};
use rda_model::gateway::{InviteCreate, PresenceStatus};
use rda_model::id::{ChannelId, EmojiId, ScheduledEventId, StageInstanceId, StickerId, UserId};
use rda_model::scheduled_event::{AnyScheduledEvent, GuildScheduledEventStatus};

use crate::guild::{GuildCache, GuildCacheState};
use crate::policy::MemberFacts;
use crate::{Cache, CacheCommand, CacheResource};

/// How often a sweeper runs unless
/// [`CachePolicy::sweep`](crate::CachePolicy::sweep) says otherwise.
const DEFAULT_INTERVAL: Duration = mins(10);

/// One kind of cache maintenance. Run it with [`Cache::sweep`].
///
/// A sweep reads the cache to find candidates, then queues them as a
/// [`CacheCommand::Sweep`] for each guild's writer, which checks every
/// candidate again before removing it: a sweep never races an event.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Sweeper {
    /// Archived threads archived longer than `older_than` ago. Discord
    /// sends nothing more about them, so without this they would stay
    /// forever.
    #[non_exhaustive]
    ArchivedThreads {
        /// How long an archived thread is kept.
        older_than: Duration,
    },
    /// Scheduled events that completed or were cancelled.
    FinishedScheduledEvents,
    /// Stage instances whose channel no longer exists.
    OrphanStageInstances,
    /// Voice states whose channel no longer exists.
    OrphanVoiceStates,
    /// Members the [`MemberPolicy`](crate::MemberPolicy) no longer keeps,
    /// for example after the guild changed owner.
    Members,
    /// Entitlements whose `ends_at` has passed or that were consumed or
    /// deleted, and inactive subscriptions whose last period is over.
    /// Discord deletes neither when it ends, so without this they would
    /// stay cached.
    ExpiredEntitlements,
    /// Presences of members that went offline. Discord sends an offline
    /// presence when a member goes offline and nothing after it, so
    /// without this each member who was ever online would keep one. An
    /// offline presence lives at most one sweep interval; reading `None`
    /// afterwards means the same thing. Part of
    /// [`Cache::sweepers`] when
    /// [`CachePolicy::presences`](crate::CachePolicy::presences) is on.
    OfflinePresences,
    /// Invites whose `expires_at` has passed. Discord sends no event when
    /// an invite expires. Part of [`Cache::sweepers`] when
    /// [`CachePolicy::invites`](crate::CachePolicy::invites) is on.
    ExpiredInvites,
    /// Emojis the filter of
    /// [`CachePolicy::sweep_emojis`](crate::CachePolicy::sweep_emojis)
    /// selects; nothing without one.
    Emojis,
    /// Stickers the filter of
    /// [`CachePolicy::sweep_stickers`](crate::CachePolicy::sweep_stickers)
    /// selects; nothing without one.
    Stickers,
    /// Bans the filter of
    /// [`CachePolicy::sweep_bans`](crate::CachePolicy::sweep_bans) selects;
    /// nothing without one.
    Bans,
    /// Users no cached member uses any more. The last member to go
    /// normally removes its user at once; this collects the rare entry
    /// left behind by a race between shards. It works on data no guild
    /// owns and removes directly. One of the [defaults](Self::defaults).
    UnusedUsers,
    /// The member lists of archived threads, and of threads whose parent
    /// channel is gone. Discord sends no member updates for an archived
    /// thread, so its list would go stale. A list of a thread the cache
    /// does not know is kept: the thread may be active. Part of
    /// [`Cache::sweepers`] when
    /// [`CachePolicy::thread_members`](crate::CachePolicy::thread_members)
    /// is on.
    ArchivedThreadMembers,
    /// DM channels without a message for longer than `idle_for`. Discord
    /// sends no event when a DM conversation ends. It works on data no
    /// guild owns and removes directly. Part of [`Cache::sweepers`], with
    /// one hour, when
    /// [`CachePolicy::dm_channels`](crate::CachePolicy::dm_channels) is on.
    #[non_exhaustive]
    IdleDmChannels {
        /// How long a DM channel without messages is kept.
        idle_for: Duration,
    },
    /// Messages older than
    /// [`MessagePolicy::max_age`](crate::MessagePolicy::max_age) or that
    /// [`MessagePolicy::only`](crate::MessagePolicy::only) no longer wants,
    /// and the per-channel message lists: the IDs of messages the byte
    /// budget evicted, and the lists of channels none of whose messages
    /// are left (idle channels). It works on data no guild owns
    /// and removes directly. Part of [`Cache::sweepers`] when
    /// [`CachePolicy::messages`](crate::CachePolicy::messages) is set.
    Messages,
}

impl Sweeper {
    /// [`ArchivedThreads`](Self::ArchivedThreads) archived longer than
    /// `older_than` ago.
    pub const fn archived_threads(older_than: Duration) -> Self {
        Self::ArchivedThreads { older_than }
    }

    /// [`IdleDmChannels`](Self::IdleDmChannels) without a message for longer
    /// than `idle_for`.
    pub const fn idle_dm_channels(idle_for: Duration) -> Self {
        Self::IdleDmChannels { idle_for }
    }

    /// The sweepers every cache needs, whatever its policy, each with how
    /// often to run it. [`Cache::sweepers`] adds those of the resources a
    /// policy turns on.
    pub fn defaults() -> Vec<(Self, Duration)> {
        vec![
            (
                Self::ArchivedThreads {
                    older_than: Duration::from_secs(24 * 60 * 60),
                },
                DEFAULT_INTERVAL,
            ),
            (Self::FinishedScheduledEvents, DEFAULT_INTERVAL),
            (Self::OrphanStageInstances, DEFAULT_INTERVAL),
            (Self::OrphanVoiceStates, DEFAULT_INTERVAL),
            (Self::Members, DEFAULT_INTERVAL),
            (Self::ExpiredEntitlements, DEFAULT_INTERVAL),
            (Self::UnusedUsers, DEFAULT_INTERVAL),
        ]
    }

    /// The IDs in `cache` this sweeper would remove at time `now`.
    pub(crate) fn candidates(self, owner: &Cache, cache: &GuildCache, now: Wall) -> Vec<u64> {
        let structure = cache.structure();
        match self {
            Self::ArchivedThreads { older_than } => cache
                .threads
                .read()
                .threads
                .values()
                .filter(|thread| {
                    let metadata = &thread.thread_metadata;
                    metadata.archived
                        && metadata.archive_timestamp.is_some_and(|archived| {
                            archived.to_wall().saturating_add(older_than) <= now
                        })
                })
                .map(|thread| thread.id.get())
                .collect(),
            Self::ArchivedThreadMembers => {
                let threads = cache.threads.read();
                threads
                    .members
                    .keys()
                    .filter(|id| {
                        // A list of a thread the cache does not know may
                        // belong to an active thread: it stays.
                        threads.threads.get(*id).is_some_and(|thread| {
                            thread.thread_metadata.archived
                                || thread
                                    .parent_id
                                    .is_some_and(|parent| !structure.channels.contains_key(&parent))
                        })
                    })
                    .map(|id| id.get())
                    .collect()
            }
            Self::FinishedScheduledEvents => structure
                .scheduled_events
                .iter()
                .filter(|(_, event)| finished(event))
                .map(|(id, _)| id.get())
                .collect(),
            Self::OrphanStageInstances => structure
                .stage_instances
                .values()
                .filter(|stage| !structure.channels.contains_key(&stage.channel_id))
                .map(|stage| stage.id.get())
                .collect(),
            Self::OrphanVoiceStates => cache
                .voice_states
                .read()
                .values()
                .filter(|state| {
                    state
                        .channel_id
                        .is_none_or(|channel| !structure.channels.contains_key(&channel))
                })
                .map(|state| state.user_id.get())
                .collect(),
            Self::Members => {
                // Copied out first: the policy may run user code, which must
                // not run under a lock.
                let members: Vec<_> = cache.members.read().values().cloned().collect();
                let facts = |user| MemberFacts {
                    owner: structure.owner_id(),
                    current_user: owner.current_user_id(),
                    in_voice: cache.in_voice(user),
                };
                members
                    .iter()
                    .filter(|member| !owner.policy.members.keeps(member, facts(member.user_id)))
                    .map(|member| member.user_id.get())
                    .collect()
            }
            // Not guild data; `Cache::sweep` removes these directly.
            Self::ExpiredEntitlements
            | Self::UnusedUsers
            | Self::IdleDmChannels { .. }
            | Self::Messages => Vec::new(),
            Self::Emojis => match &owner.policy.emoji_sweep {
                Some(filter) => structure
                    .emojis
                    .values()
                    .filter(|emoji| filter.removes(emoji))
                    .map(|emoji| emoji.id.get())
                    .collect(),
                None => Vec::new(),
            },
            Self::Stickers => match &owner.policy.sticker_sweep {
                Some(filter) => structure
                    .stickers
                    .values()
                    .filter(|sticker| filter.removes(sticker))
                    .map(|sticker| sticker.id.get())
                    .collect(),
                None => Vec::new(),
            },
            Self::Bans => match &owner.policy.ban_sweep {
                Some(filter) => {
                    // Copied out first: the filter is user code, which
                    // must not run under a lock.
                    let bans: Vec<_> = cache.bans.read().values().cloned().collect();
                    bans.iter()
                        .filter(|user| filter.removes(user))
                        .map(|user| user.id.get())
                        .collect()
                }
                None => Vec::new(),
            },
            // Invite codes are not IDs: the writer finds them again by
            // itself, so this only says how many there are.
            Self::ExpiredInvites => {
                let expired = cache
                    .invites
                    .read()
                    .values()
                    .filter(|invite| invite_expired(invite, now))
                    .count();
                vec![0; expired]
            }
            Self::OfflinePresences => cache
                .presences
                .read()
                .values()
                .filter(|presence| presence.status == Some(PresenceStatus::Offline))
                .map(|presence| presence.user.id.get())
                .collect(),
        }
    }

    /// Removes the candidates in `ids` that still qualify; returns how
    /// many entities went (for
    /// [`ArchivedThreadMembers`](Self::ArchivedThreadMembers), the
    /// memberships in the removed lists). Runs on the guild's writer.
    pub(crate) fn remove(self, owner: &Cache, cache: &GuildCache, now: Wall, ids: &[u64]) -> usize {
        if self == Self::ExpiredInvites {
            let mut invites = cache.invites.write();
            let before = invites.len();
            invites.retain(|_, invite| !invite_expired(invite, now));
            return before - invites.len();
        }
        let qualified: Vec<u64> = {
            let current: HashSet<u64> = self.candidates(owner, cache, now).into_iter().collect();
            ids.iter()
                .copied()
                .filter(|id| current.contains(id))
                .collect()
        };
        if qualified.is_empty() {
            return 0;
        }
        match self {
            Self::ArchivedThreads { .. } => {
                let mut threads = cache.threads.write();
                for &id in &qualified {
                    threads.remove(ChannelId::new(id).expect("a cached ID is non-zero"));
                }
            }
            Self::ArchivedThreadMembers => {
                // The entities are the memberships, not the lists.
                let mut threads = cache.threads.write();
                let mut memberships = 0;
                for &id in &qualified {
                    memberships += threads
                        .members
                        .remove(&ChannelId::new(id).expect("a cached ID is non-zero"))
                        .map_or(0, |members| members.len());
                }
                return memberships;
            }
            Self::FinishedScheduledEvents => cache.update(|structure| {
                for &id in &qualified {
                    structure
                        .scheduled_events
                        .remove(&ScheduledEventId::new(id).expect("a cached ID is non-zero"));
                }
            }),
            Self::OrphanStageInstances => cache.update(|structure| {
                for &id in &qualified {
                    structure
                        .stage_instances
                        .remove(&StageInstanceId::new(id).expect("a cached ID is non-zero"));
                }
            }),
            Self::OrphanVoiceStates => {
                let mut states = cache.voice_states.write();
                for &id in &qualified {
                    states.remove(&UserId::new(id).expect("a cached ID is non-zero"));
                }
            }
            Self::Members => {
                for &id in &qualified {
                    owner.remove_member(cache, UserId::new(id).expect("a cached ID is non-zero"));
                }
            }
            Self::ExpiredEntitlements
            | Self::ExpiredInvites
            | Self::UnusedUsers
            | Self::IdleDmChannels { .. }
            | Self::Messages => {}
            Self::Emojis => cache.update(|structure| {
                for &id in &qualified {
                    structure
                        .emojis
                        .remove(&EmojiId::new(id).expect("a cached ID is non-zero"));
                }
            }),
            Self::Stickers => cache.update(|structure| {
                for &id in &qualified {
                    structure
                        .stickers
                        .remove(&StickerId::new(id).expect("a cached ID is non-zero"));
                }
            }),
            Self::Bans => {
                let mut bans = cache.bans.write();
                for &id in &qualified {
                    bans.remove(&UserId::new(id).expect("a cached ID is non-zero"));
                }
            }
            Self::OfflinePresences => {
                let mut presences = cache.presences.write();
                for &id in &qualified {
                    presences.remove(&UserId::new(id).expect("a cached ID is non-zero"));
                }
            }
        }
        qualified.len()
    }
}

fn invite_expired(invite: &InviteCreate, now: Wall) -> bool {
    invite
        .expires_at
        .is_some_and(|expires| expires.to_wall() <= now)
}

fn finished(event: &AnyScheduledEvent) -> bool {
    let status = match event {
        AnyScheduledEvent::External(event) => event.status,
        AnyScheduledEvent::StageInstance(event) => event.status,
        AnyScheduledEvent::Voice(event) => event.status,
        _ => return false,
    };
    matches!(
        status,
        GuildScheduledEventStatus::Completed | GuildScheduledEventStatus::Canceled
    )
}

/// How much the cache holds, per resource.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CacheStats {
    /// Guilds, in any state.
    pub guilds: usize,
    /// Guild channels, visible and obfuscated.
    pub channels: usize,
    /// Of those, obfuscated channels.
    pub obfuscated_channels: usize,
    /// Roles.
    pub roles: usize,
    /// Custom emojis.
    pub emojis: usize,
    /// Stickers.
    pub stickers: usize,
    /// Live stage instances.
    pub stage_instances: usize,
    /// Scheduled events.
    pub scheduled_events: usize,
    /// Threads.
    pub threads: usize,
    /// Thread memberships in the thread member lists (0 unless
    /// [`CachePolicy::thread_members`](crate::CachePolicy::thread_members)
    /// is on).
    pub thread_members: usize,
    /// Members.
    pub members: usize,
    /// Users (shared by all guilds).
    pub users: usize,
    /// Voice states.
    pub voice_states: usize,
    /// Presences (0 unless
    /// [`CachePolicy::presences`](crate::CachePolicy::presences) is on).
    pub presences: usize,
    /// Bans (0 unless [`CachePolicy::bans`](crate::CachePolicy::bans) is
    /// on).
    pub bans: usize,
    /// Invites (0 unless
    /// [`CachePolicy::invites`](crate::CachePolicy::invites) is on).
    pub invites: usize,
    /// Entitlements (shared by all guilds).
    pub entitlements: usize,
    /// Subscriptions (shared by all guilds).
    pub subscriptions: usize,
    /// DM channels (0 unless
    /// [`CachePolicy::dm_channels`](crate::CachePolicy::dm_channels) is
    /// on).
    pub dm_channels: usize,
    /// Messages (0 unless
    /// [`CachePolicy::messages`](crate::CachePolicy::messages) is set).
    pub messages: usize,
    /// The estimated size of those messages in bytes, which the message
    /// policy's byte budget bounds.
    pub message_bytes: u64,
    /// Channels and threads with a message list.
    pub message_channels: usize,
    /// Soundboard sounds (0 unless
    /// [`CachePolicy::soundboard_sounds`](crate::CachePolicy::soundboard_sounds)
    /// is on).
    pub soundboard_sounds: usize,
    /// Auto moderation rules (0 unless
    /// [`CachePolicy::automod_rules`](crate::CachePolicy::automod_rules)
    /// is on).
    pub automod_rules: usize,
    /// Integrations (0 unless
    /// [`CachePolicy::integrations`](crate::CachePolicy::integrations) is
    /// on).
    pub integrations: usize,
    /// Guilds per [`GuildCacheState`], indexed by its number; read with
    /// [`guilds_in`](Self::guilds_in).
    pub(crate) guild_states: [usize; GuildCacheState::COUNT],
}

impl CacheStats {
    /// How many of the cached guilds are in `state`. The counts of all
    /// states add up to [`guilds`](Self::guilds).
    ///
    /// Each guild is counted in the state it had when
    /// [`Cache::stats`] visited it; a guild that changes state during
    /// the count is counted once, in one of its states.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::{Cache, GuildCacheState};
    ///
    /// let stats = Cache::new().stats();
    /// assert_eq!(stats.guilds_in(GuildCacheState::Ready), 0);
    /// ```
    pub fn guilds_in(&self, state: GuildCacheState) -> usize {
        self.guild_states[usize::from(state.to_u8())]
    }
}

/// How many entities the cache removed by itself, per resource: by its
/// sweepers, and by the limits of its policy (the message cache's byte
/// budget and per-channel limit). Shared with the message store, whose
/// evictions happen inside it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Evictions(Arc<[AtomicU64; CacheResource::ALL.len()]>);

impl Evictions {
    /// Counts `count` removed entities of `resource`.
    pub(crate) fn add(&self, resource: CacheResource, count: usize) {
        if count == 0 {
            return;
        }
        if let Some(slot) = self.slot(resource) {
            slot.fetch_add(count as u64, Ordering::Relaxed);
        }
    }

    /// How many entities of `resource` were removed so far.
    pub(crate) fn get(&self, resource: CacheResource) -> u64 {
        self.slot(resource)
            .map_or(0, |slot| slot.load(Ordering::Relaxed))
    }

    fn slot(&self, resource: CacheResource) -> Option<&AtomicU64> {
        let index = CacheResource::ALL
            .iter()
            .position(|&known| known == resource)?;
        self.0.get(index)
    }
}

impl Cache {
    /// The sweepers this cache needs, each with how often to run it:
    /// [`Sweeper::defaults`] plus the sweepers of the resources its
    /// [`CachePolicy`](crate::CachePolicy) turned on, as changed by
    /// [`CachePolicy::sweep`](crate::CachePolicy::sweep) (a sweeper set to
    /// [`Sweep::off`](crate::Sweep::off) is left out). With a member policy
    /// that keeps every member, [`Sweeper::Members`] is left out too: it
    /// would look at each of them and remove none. The framework runs
    /// these on a timer.
    pub fn sweepers(&self) -> Vec<(Sweeper, Duration)> {
        let policy = &self.policy;
        let optional = [
            (CacheResource::Presences, policy.presences),
            (CacheResource::Invites, policy.invites),
            (CacheResource::ThreadMembers, policy.thread_members),
            (CacheResource::DmChannels, policy.dm_channels),
            (CacheResource::Messages, policy.messages.is_some()),
            (CacheResource::Emojis, policy.emoji_sweep.is_some()),
            (CacheResource::Stickers, policy.sticker_sweep.is_some()),
            (
                CacheResource::Bans,
                policy.bans && policy.ban_sweep.is_some(),
            ),
        ];
        let optional = optional
            .into_iter()
            .filter(|(_, on)| *on)
            .filter_map(|(resource, _)| {
                let interval = match (resource, &policy.messages) {
                    (CacheResource::Messages, Some(messages)) => {
                        messages.sweep_interval(DEFAULT_INTERVAL)
                    }
                    _ => DEFAULT_INTERVAL,
                };
                Some((resource.sweeper()?, interval))
            });
        Sweeper::defaults()
            .into_iter()
            .filter(|(sweeper, _)| *sweeper != Sweeper::Members || !policy.members.keeps_everyone())
            .chain(optional)
            .filter(|(sweeper, _)| policy.fills(sweeper.resource()))
            .filter_map(|(sweeper, interval)| {
                let Some(sweep) = policy.sweep_of(sweeper.resource()) else {
                    return Some((sweeper, interval));
                };
                let sweeper = sweep
                    .lifetime()
                    .and_then(|lifetime| sweeper.with_lifetime(lifetime))
                    .unwrap_or(sweeper);
                // A maximum age is a promise to the people who wrote the
                // messages: no other setting may make it take longer.
                let needed = match (sweeper, &policy.messages) {
                    (Sweeper::Messages, Some(messages)) => messages.max_age_interval(),
                    _ => None,
                };
                let interval = match (sweep.interval(), needed) {
                    (Some(interval), Some(needed)) => interval.min(needed),
                    (interval, needed) => interval.or(needed)?,
                };
                Some((sweeper, interval))
            })
            .collect()
    }

    /// Counts what the cache holds. It visits every guild, so call it for
    /// metrics or diagnostics, not on a hot path.
    pub fn stats(&self) -> CacheStats {
        let mut stats = CacheStats {
            users: self.user_count(),
            entitlements: self.entitlement_count(),
            dm_channels: self.dm_channel_count(),
            subscriptions: self.subscription_count(),
            ..CacheStats::default()
        };
        (stats.messages, stats.message_bytes, stats.message_channels) = self.message_stats();
        for (_, cache) in self.guilds.pin().iter() {
            let structure = cache.structure();
            stats.guilds += 1;
            stats.guild_states[usize::from(cache.state().to_u8())] += 1;
            stats.channels += structure.channels.len();
            stats.obfuscated_channels += structure
                .channels
                .values()
                .filter(|channel| channel.visible().is_none())
                .count();
            stats.roles += structure.roles.len();
            stats.emojis += structure.emojis.len();
            stats.stickers += structure.stickers.len();
            stats.stage_instances += structure.stage_instances.len();
            stats.scheduled_events += structure.scheduled_events.len();
            stats.soundboard_sounds += structure.soundboard_sounds.len();
            stats.automod_rules += structure.automod_rules.len();
            stats.integrations += structure.integrations.len();
            {
                let threads = cache.threads.read();
                stats.threads += threads.threads.len();
                stats.thread_members += threads
                    .members
                    .values()
                    .map(|members| members.len())
                    .sum::<usize>();
            }
            stats.members += cache.members.read().len();
            stats.voice_states += cache.voice_states.read().len();
            stats.presences += cache.presences.read().len();
            stats.bans += cache.bans.read().len();
            stats.invites += cache.invites.read().len();
        }
        stats
    }

    /// Runs `sweeper` at time `now`: finds candidates in every guild and
    /// queues them for each guild's writer (see [`CacheCommand::Sweep`]).
    /// Returns how many candidates were queued; guilds whose shard mailbox
    /// is full are skipped until the next run.
    ///
    /// [`Sweeper::ExpiredEntitlements`], [`Sweeper::UnusedUsers`],
    /// [`Sweeper::IdleDmChannels`] and [`Sweeper::Messages`] work on data
    /// no guild owns: they remove right away and return how many.
    ///
    /// The framework runs [`Cache::sweepers`] on a timer; call this
    /// yourself only when you manage the cache directly.
    pub fn sweep(&self, sweeper: Sweeper, now: impl Into<Wall>) -> usize {
        let now = now.into();
        match sweeper {
            Sweeper::ExpiredEntitlements => {
                let entitlements = self.sweep_expired_entitlements(now);
                let subscriptions = self.sweep_ended_subscriptions(now);
                self.evictions
                    .add(CacheResource::Entitlements, entitlements);
                self.evictions
                    .add(CacheResource::Subscriptions, subscriptions);
                return entitlements + subscriptions;
            }
            Sweeper::UnusedUsers => {
                let removed = crate::user::sweep_unused(&self.users);
                self.evictions.add(CacheResource::Users, removed);
                return removed;
            }
            Sweeper::IdleDmChannels { idle_for } => {
                let removed = self.sweep_idle_dm_channels(idle_for, now);
                self.evictions.add(CacheResource::DmChannels, removed);
                return removed;
            }
            // Counts what it removes itself: the IDs of messages already
            // evicted were counted then.
            Sweeper::Messages => return self.sweep_messages(now),
            _ => {}
        }
        let guilds: Vec<_> = self.guilds.pin().values().cloned().collect();
        let mut queued = 0;
        for cache in guilds {
            let ids = sweeper.candidates(self, &cache, now);
            if ids.is_empty() {
                continue;
            }
            let count = ids.len();
            let command = CacheCommand::Sweep {
                guild_id: cache.id(),
                sweeper,
                now,
                ids,
            };
            if self.submit(command).is_ok() {
                queued += count;
            }
        }
        queued
    }

    /// How many entities of `resource` the cache removed by itself since
    /// it was created: those its [sweepers](Sweeper) removed, and those
    /// the limits of its [`CachePolicy`](crate::CachePolicy) pushed out
    /// (messages over the byte budget or over their channel's limit). The
    /// number only grows.
    ///
    /// Removals that follow a Discord event (a deleted message, a member
    /// who left, a guild the bot left) are not evictions and are not
    /// counted. Neither are the IDs [`Sweeper::Messages`] drops from its
    /// per-channel lists: the messages were counted when they were
    /// evicted. [`Sweeper::ArchivedThreadMembers`] counts the thread
    /// memberships it removes, and [`Sweeper::ExpiredEntitlements`]
    /// counts entitlements and subscriptions under their own resources.
    ///
    /// A sweep of guild data is carried out by each guild's writer, so
    /// its removals are counted once the writers ran, not when
    /// [`sweep`](Self::sweep) returns.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::{Cache, CacheResource};
    ///
    /// assert_eq!(Cache::new().evictions(CacheResource::Messages), 0);
    /// ```
    pub fn evictions(&self, resource: CacheResource) -> u64 {
        self.evictions.get(resource)
    }
}
