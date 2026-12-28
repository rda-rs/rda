//! Applying gateway events to the cache.

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use hashbrown::{HashMap, HashSet};
use rda_base::time::Wall;
use rda_model::automod::AutoModerationRule;
use rda_model::channel::{Channel, ChannelType, StageInstance, Thread};
use rda_model::gateway::{
    ChannelPinsUpdate, DispatchEvent, GatewayIntegration, GuildCreate, InviteCreate, Presence,
    Ready, ThreadListSync, ThreadMembersUpdate,
};
use rda_model::guild::{Guild, GuildChannel, SoundboardSound};
use rda_model::id::{
    AutoModerationRuleId, ChannelId, GuildId, IntegrationId, RoleId, ScheduledEventId,
    SoundboardSoundId, UserId,
};
use rda_model::permissions::{MemberView, Permissions};
use rda_model::scheduled_event::AnyScheduledEvent;
use rda_model::user::User;
use rda_model::voice::VoiceState;

use crate::command::GuildRefresh;
use crate::guild::{CachedChannel, GuildCache, GuildCacheState, GuildStructure, Threads};
use crate::member::{CachedMember, CachedThreadMember};
use crate::model::{ModelMap, ModelValue};
use crate::policy::MemberFacts;
use crate::user::{self, UserEntry};
use crate::{Cache, CacheEvent, EventPosition, OldValue};

impl Cache {
    /// Updates the cache from a gateway event.
    ///
    /// Call it for every event of a shard, in the order Discord sent them,
    /// from one task per shard (a guild belongs to one shard, so each guild
    /// has a single writer). Events the cache does not keep are ignored, as
    /// are changes to guilds it does not know.
    ///
    /// Returns a [`CacheEvent`] when the event changed something the
    /// gateway event itself would describe badly (a channel becoming hidden
    /// or visible); deliver that to handlers instead of `event`.
    pub fn apply(&self, event: &DispatchEvent) -> Option<CacheEvent> {
        let _added = self
            .brings_channel(event)
            .then(|| crate::preflight::AddsChannels(self));
        // Before the change, so a change that panics half-way still counts.
        if let Some(cache) =
            refreshed_guild(event, self.current_user_id()).and_then(|id| self.guild(id))
        {
            cache.set_version(self.versions.fetch_add(1, Ordering::AcqRel) + 1);
        }
        match event {
            DispatchEvent::Ready(ready) => self.ready(ready),
            DispatchEvent::GuildCreate(guild) => self.guild_create(guild),
            DispatchEvent::GuildUpdate(guild) => self.with_guild(guild.id, |cache| {
                let former = cache.owner_id();
                // Discord sends the full role, emoji and sticker lists here.
                cache.update(|structure| {
                    structure.set_guild(Guild::clone(guild));
                    self.policy.leave_out(structure);
                });
                // A policy may have kept the former owner for owning the
                // guild. The new one comes with their next member event.
                if let Some(former) = former.filter(|former| *former != guild.owner_id) {
                    self.judge_again(cache, former, cache.in_voice(former));
                }
            }),
            DispatchEvent::GuildDelete(guild) => {
                // discord: developers/events/gateway-events.mdx, "Guild
                // Delete": `unavailable` set means an outage; unset means
                // the bot left or was removed.
                if guild.unavailable == Some(true) {
                    self.with_guild(guild.id, |cache| {
                        cache.set_state(GuildCacheState::Unavailable);
                    });
                } else {
                    self.remove_guild(guild.id);
                }
            }
            DispatchEvent::ChannelCreate(channel) => {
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
            DispatchEvent::ChannelUpdate(channel) => {
                if let Channel::Guild(channel) = &**channel {
                    return self
                        .guild(channel.guild_id)
                        .and_then(|cache| channel_update(self, &cache, channel));
                }
            }
            DispatchEvent::ChannelDelete(channel) => {
                if let Channel::Guild(channel) = &**channel {
                    self.with_guild(channel.guild_id, |cache| {
                        cache.update(|structure| {
                            structure.channels.remove(&channel.id);
                        });
                        cache.tombstone(channel.id);
                        // Its invites stop working; Discord may not send
                        // an `INVITE_DELETE` for each.
                        cache
                            .invites
                            .write()
                            .retain(|_, invite| invite.channel_id != channel.id);
                        // The channel's threads and messages go with it.
                        self.forget_channel_messages(channel.id);
                        let threads = cache.threads.write().remove_children(channel.id);
                        for thread in threads {
                            cache.tombstone(thread);
                            self.forget_channel_messages(thread);
                        }
                    });
                }
            }
            DispatchEvent::ChannelPinsUpdate(pins) => {
                if let Some(guild) = pins.guild_id {
                    self.with_guild(guild, |cache| pins_update(cache, pins));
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
            DispatchEvent::GuildEmojisUpdate(_) if !self.policy.emojis => {}
            DispatchEvent::GuildStickersUpdate(_) if !self.policy.stickers => {}
            DispatchEvent::StageInstanceCreate(_) | DispatchEvent::StageInstanceUpdate(_)
                if !self.policy.stage_instances => {}
            DispatchEvent::GuildScheduledEventCreate(_)
            | DispatchEvent::GuildScheduledEventUpdate(_)
                if !self.policy.scheduled_events => {}
            DispatchEvent::GuildEmojisUpdate(event) => self.with_guild(event.guild_id, |cache| {
                cache.update(|structure| {
                    structure.emojis = event
                        .emojis
                        .iter()
                        .map(|emoji| (emoji.id, Arc::new(emoji.clone())))
                        .collect();
                });
            }),
            DispatchEvent::GuildStickersUpdate(event) => self.with_guild(event.guild_id, |cache| {
                cache.update(|structure| {
                    structure.stickers = event
                        .stickers
                        .iter()
                        .map(|sticker| (sticker.id, Arc::new(sticker.clone())))
                        .collect();
                });
            }),
            DispatchEvent::StageInstanceCreate(stage)
            | DispatchEvent::StageInstanceUpdate(stage) => {
                self.with_guild(stage.guild_id, |cache| {
                    cache.update(|structure| {
                        structure
                            .stage_instances
                            .insert(stage.id, Arc::new(StageInstance::clone(stage)));
                    });
                });
            }
            DispatchEvent::StageInstanceDelete(stage) => self.with_guild(stage.guild_id, |cache| {
                cache.update(|structure| {
                    structure.stage_instances.remove(&stage.id);
                });
            }),
            DispatchEvent::GuildScheduledEventCreate(event)
            | DispatchEvent::GuildScheduledEventUpdate(event) => {
                if let Some((guild, id)) = scheduled_event_ids(event) {
                    self.with_guild(guild, |cache| {
                        cache.update(|structure| {
                            structure
                                .scheduled_events
                                .insert(id, Arc::new(AnyScheduledEvent::clone(event)));
                        });
                    });
                }
            }
            DispatchEvent::GuildScheduledEventDelete(event) => {
                if let Some((guild, id)) = scheduled_event_ids(event) {
                    self.with_guild(guild, |cache| {
                        cache.update(|structure| {
                            structure.scheduled_events.remove(&id);
                        });
                    });
                }
            }
            DispatchEvent::GuildRoleDelete(event) => self.with_guild(event.guild_id, |cache| {
                cache.update(|structure| {
                    structure.roles.remove(&event.role_id);
                });
                cache.tombstone(event.role_id);
                self.forget_own_role(cache, event.role_id);
            }),
            DispatchEvent::ThreadCreate(thread) => self.with_guild(thread.guild_id, |cache| {
                let mut threads = cache.threads.write();
                // discord: developers/events/gateway-events.mdx, "Thread
                // Create": also sent when the bot is added to a thread, then
                // with the bot's thread member.
                if thread.member.is_some() {
                    threads.joined.insert(thread.id);
                }
                threads
                    .threads
                    .insert(thread.id, Arc::new(Thread::from(&**thread)));
            }),
            DispatchEvent::ThreadUpdate(thread) => self.with_guild(thread.guild_id, |cache| {
                let mut threads = cache.threads.write();
                threads
                    .threads
                    .insert(thread.id, Arc::new(Thread::clone(thread)));
            }),
            DispatchEvent::ThreadDelete(thread) => self.with_guild(thread.guild_id, |cache| {
                cache.threads.write().remove(thread.id);
                cache.tombstone(thread.id);
                self.forget_channel_messages(thread.id);
            }),
            DispatchEvent::ThreadListSync(sync) => {
                self.with_guild(sync.guild_id, |cache| thread_list_sync(cache, sync));
            }
            DispatchEvent::ThreadMemberUpdate(member) => {
                // discord: developers/events/gateway-events.mdx, "Thread
                // Member Update": always the bot's own thread member.
                self.with_guild(member.guild_id, |cache| {
                    cache.threads.write().joined.insert(member.id);
                });
            }
            DispatchEvent::ThreadMembersUpdate(update) => {
                let current_user = self.current_user_id();
                self.with_guild(update.guild_id, |cache| {
                    thread_members_update(cache, update, current_user, self.policy.thread_members);
                    if removes(update, current_user) && self.lost_thread(cache, update.id) {
                        cache.threads.write().remove(update.id);
                        self.forget_channel_messages(update.id);
                    }
                });
            }
            DispatchEvent::GuildMemberAdd(member) => self.with_guild(member.guild_id, |cache| {
                let owner = cache.owner_id();
                let in_voice = cache.in_voice(member.user.id);
                // discord: developers/events/gateway-events.mdx, "Guild
                // Member Add": "may also be sent for users who are already
                // members of the guild".
                let joined = !cache.has_member(member.user.id);
                let admitted = self.admit(&member.user, owner, in_voice, None, |user| {
                    CachedMember::from_add(member, user)
                });
                self.store(cache, member.user.id, admitted);
                if joined {
                    cache.count_member(true);
                }
            }),
            DispatchEvent::GuildMemberUpdate(update) => self.with_guild(update.guild_id, |cache| {
                let owner = cache.owner_id();
                let old = cache.member(update.user.id);
                let in_voice = cache.in_voice(update.user.id);
                let admitted = self.admit(&update.user, owner, in_voice, old.as_deref(), |user| {
                    CachedMember::from_update(update, old.as_deref(), user)
                });
                self.store(cache, update.user.id, admitted);
                self.renames.told(&update.user);
            }),
            DispatchEvent::GuildMemberRemove(member) => self.with_guild(member.guild_id, |cache| {
                self.member_left(cache, member.user.id);
                cache.count_member(false);
            }),
            DispatchEvent::VoiceStateUpdate(state) => {
                if let Some(guild) = state.guild_id {
                    self.with_guild(guild, |cache| self.voice_state_update(cache, state));
                }
            }
            DispatchEvent::GuildMembersChunk(chunk) => self.with_guild(chunk.guild_id, |cache| {
                let owner = cache.owner_id();
                for member in &chunk.members {
                    let in_voice = cache.in_voice(member.user.id);
                    let admitted = self.admit(&member.user, owner, in_voice, None, |user| {
                        CachedMember::from_member(member, user)
                    });
                    // A chunk only adds: members it does not select stay.
                    if let Some(values) = admitted.models {
                        self.store_models(cache, member.user.id, values, false);
                    }
                    if admitted.member.is_some() {
                        self.store_member(cache, member.user.id, admitted.member);
                    }
                }
                // Only a request that asks for presences gets them.
                for presence in chunk.presences.iter().flatten() {
                    self.presence_user(presence);
                    self.store_presence(cache, presence);
                }
            }),
            DispatchEvent::GuildSoundboardSoundCreate(sound)
            | DispatchEvent::GuildSoundboardSoundUpdate(sound) => {
                if let Some(guild) = sound.guild_id.filter(|_| self.policy.soundboard_sounds) {
                    self.with_guild(guild, |cache| {
                        cache.update(|structure| {
                            structure
                                .soundboard_sounds
                                .insert(sound.sound_id, Arc::new(SoundboardSound::clone(sound)));
                        });
                    });
                }
            }
            DispatchEvent::GuildSoundboardSoundDelete(sound) => {
                self.with_guild(sound.guild_id, |cache| {
                    if cache.structure().soundboard_sound(sound.sound_id).is_some() {
                        cache.update(|structure| {
                            structure.soundboard_sounds.remove(&sound.sound_id);
                        });
                    }
                });
            }
            // discord: developers/events/gateway-events.mdx, "Guild
            // Soundboard Sounds Update" carries the sounds that changed;
            // "Soundboard Sounds" (the reply to a request) the whole list.
            DispatchEvent::GuildSoundboardSoundsUpdate(update) if self.policy.soundboard_sounds => {
                self.with_guild(update.guild_id, |cache| {
                    cache.update(|structure| {
                        for sound in &update.soundboard_sounds {
                            structure
                                .soundboard_sounds
                                .insert(sound.sound_id, Arc::new(sound.clone()));
                        }
                    });
                });
            }
            DispatchEvent::SoundboardSounds(list) if self.policy.soundboard_sounds => {
                self.with_guild(list.guild_id, |cache| {
                    cache.update(|structure| {
                        structure.soundboard_sounds = sound_map(&list.soundboard_sounds);
                    });
                });
            }
            DispatchEvent::AutoModerationRuleCreate(rule)
            | DispatchEvent::AutoModerationRuleUpdate(rule)
                if self.policy.automod_rules =>
            {
                if let Some((guild, id)) = automod_rule_ids(rule) {
                    self.with_guild(guild, |cache| {
                        cache.update(|structure| {
                            structure
                                .automod_rules
                                .insert(id, Arc::new(AutoModerationRule::clone(rule)));
                        });
                    });
                }
            }
            DispatchEvent::AutoModerationRuleDelete(rule) => {
                if let Some((guild, id)) = automod_rule_ids(rule) {
                    self.with_guild(guild, |cache| {
                        if cache.structure().automod_rule(id).is_some() {
                            cache.update(|structure| {
                                structure.automod_rules.remove(&id);
                            });
                        }
                    });
                }
            }
            DispatchEvent::IntegrationCreate(integration)
            | DispatchEvent::IntegrationUpdate(integration)
                if self.policy.integrations =>
            {
                if let Some((guild, id)) = integration_ids(integration) {
                    self.with_guild(guild, |cache| {
                        cache.update(|structure| {
                            structure
                                .integrations
                                .insert(id, Arc::new(GatewayIntegration::clone(integration)));
                        });
                    });
                }
            }
            DispatchEvent::IntegrationDelete(integration) => {
                self.with_guild(integration.guild_id, |cache| {
                    if cache.structure().integration(integration.id).is_some() {
                        cache.update(|structure| {
                            structure.integrations.remove(&integration.id);
                        });
                    }
                });
            }
            DispatchEvent::PresenceUpdate(presence) => {
                self.presence_user(presence);
                if let Some(guild) = presence.guild_id {
                    self.with_guild(guild, |cache| self.store_presence(cache, presence));
                }
            }
            // discord: developers/events/gateway-events.mdx, "User Update":
            // always the bot's own user. A member update may tell the same
            // change, before or after this.
            DispatchEvent::UserUpdate(bot) => {
                if let Some((before, after)) = user::replace_known(&self.users, bot) {
                    self.renames.remember(before, after);
                }
            }
            DispatchEvent::GuildBanAdd(ban) => self.with_guild(ban.guild_id, |cache| {
                if self.policy.bans {
                    cache
                        .bans
                        .write()
                        .insert(ban.user.id, Arc::new(ban.user.clone()));
                }
                // The member itself goes with the `GUILD_MEMBER_REMOVE`,
                // which has it as its old value then. Without the
                // `GUILD_MEMBERS` intent none comes, but neither are
                // members kept then that voice states do not remove.
                self.traces_left(cache, ban.user.id);
            }),
            DispatchEvent::GuildBanRemove(ban) => self.with_guild(ban.guild_id, |cache| {
                cache.bans.write().remove(&ban.user.id);
            }),
            DispatchEvent::InviteCreate(invite) if self.policy.invites => {
                if let Some(guild) = invite.guild_id {
                    self.with_guild(guild, |cache| {
                        cache
                            .invites
                            .write()
                            .insert(invite.code.clone(), Arc::new(InviteCreate::clone(invite)));
                    });
                }
            }
            DispatchEvent::InviteDelete(invite) => {
                if let Some(guild) = invite.guild_id {
                    self.with_guild(guild, |cache| {
                        cache.invites.write().remove(&*invite.code);
                    });
                }
            }
            DispatchEvent::MessageCreate(message) => {
                self.dm_message(message);
                self.message_upsert(message);
            }
            DispatchEvent::MessageUpdate(message) => self.message_upsert(message),
            DispatchEvent::MessageDelete(message) => {
                self.message_remove(message.channel_id, &[message.id]);
            }
            DispatchEvent::MessageDeleteBulk(messages) => {
                self.message_remove(messages.channel_id, &messages.ids);
            }
            DispatchEvent::MessageReactionAdd(reaction) => self.message_reaction(
                reaction.message_id,
                &reaction.emoji,
                reaction.user_id,
                reaction.burst,
                true,
            ),
            DispatchEvent::MessageReactionRemove(reaction) => self.message_reaction(
                reaction.message_id,
                &reaction.emoji,
                reaction.user_id,
                reaction.burst,
                false,
            ),
            DispatchEvent::MessageReactionRemoveAll(reaction) => {
                self.message_reactions_cleared(reaction.message_id, None);
            }
            DispatchEvent::MessageReactionRemoveEmoji(reaction) => {
                self.message_reactions_cleared(reaction.message_id, Some(&reaction.emoji));
            }
            DispatchEvent::MessagePollVoteAdd(vote) => {
                self.message_poll_vote(vote.message_id, vote.answer_id, vote.user_id, true);
            }
            DispatchEvent::MessagePollVoteRemove(vote) => {
                self.message_poll_vote(vote.message_id, vote.answer_id, vote.user_id, false);
            }
            DispatchEvent::SubscriptionCreate(subscription)
            | DispatchEvent::SubscriptionUpdate(subscription) => {
                self.subscription_upsert(subscription);
            }
            DispatchEvent::SubscriptionDelete(subscription) => {
                self.subscription_remove(subscription);
            }
            DispatchEvent::EntitlementCreate(entitlement)
            | DispatchEvent::EntitlementUpdate(entitlement) => {
                self.entitlement_upsert(entitlement);
            }
            DispatchEvent::EntitlementDelete(entitlement) => self.entitlement_remove(entitlement),
            _ => {}
        }
        None
    }

    /// Like [`apply`](Self::apply), for an event at position `at` in its
    /// shard's stream: an event of a guild is skipped (returning `None`) if
    /// the guild already applied one at `at` or later, and otherwise
    /// recorded as the guild's [`applied`](GuildCache::applied) position.
    ///
    /// Use it when the same events may be delivered twice, for example a
    /// replay after a restart. Events without a guild are always applied.
    ///
    /// Entitlement and subscription events are always applied too and never
    /// move a guild's position, even when an entitlement names a guild:
    /// Discord sends them on shard 0 only, so their position belongs to
    /// shard 0's stream and says nothing about the order of a guild on
    /// another shard. Applying them twice is harmless, they replace the
    /// stored value.
    pub fn apply_at(&self, event: &DispatchEvent, at: EventPosition) -> Option<CacheEvent> {
        let Some(guild) = ordered_guild(event) else {
            return self.apply(event);
        };
        let known = self.guild(guild);
        if known
            .as_ref()
            .and_then(|cache| cache.applied())
            .is_some_and(|applied| applied >= at)
        {
            return None;
        }
        let produced = self.apply(event);
        // The event may have added the guild. If it removed the guild, its
        // entry gets the position too, which changes nothing.
        if let Some(cache) = known.or_else(|| self.guild(guild)) {
            cache.set_applied(at);
        }
        produced
    }

    /// The cached value that `event` will replace or remove: call it just
    /// before [`apply`](Self::apply) or [`apply_at`](Self::apply_at) to give
    /// handlers the state before the change. For an update event it is the
    /// value before the update; for a delete event (`MESSAGE_DELETE`,
    /// `GUILD_MEMBER_REMOVE`, `CHANNEL_DELETE` and the others) the value
    /// being deleted, its last known state. See [`OldValue`] for the events
    /// that have one.
    ///
    /// `None` when the cache does not keep that kind of value, does not
    /// have this one (for example a channel the bot could not see, or a
    /// message older than the message cache), or when `at` is given and
    /// the guild already applied an event at or after it: a repeated event
    /// changes nothing, so it has no old value. As in
    /// [`apply_at`](Self::apply_at), `at` is not compared for entitlement
    /// and subscription events.
    pub fn old_value(&self, event: &DispatchEvent, at: Option<EventPosition>) -> Option<OldValue> {
        let guild = event.guild_id().and_then(|guild| self.guild(guild));
        if let (Some(at), Some(guild)) = (at, &guild)
            && ordered_guild(event).is_some()
            && guild.applied().is_some_and(|applied| applied >= at)
        {
            return None;
        }
        // Not guild data: DMs have messages too, and entitlements and
        // subscriptions belong to the application.
        match event {
            DispatchEvent::MessageUpdate(message) => {
                return self.old_message(message.id).map(OldValue::Message);
            }
            DispatchEvent::MessageDelete(message) => {
                return self.old_message(message.id).map(OldValue::Message);
            }
            DispatchEvent::MessageDeleteBulk(messages) => {
                let old: Vec<_> = messages
                    .ids
                    .iter()
                    .filter_map(|id| self.old_message(*id))
                    .collect();
                return (!old.is_empty()).then(|| OldValue::Messages(Arc::new(old)));
            }
            // The message with its reactions before the removal.
            DispatchEvent::MessageReactionRemove(reaction) => {
                return self.old_message(reaction.message_id).map(OldValue::Message);
            }
            DispatchEvent::MessageReactionRemoveAll(reaction) => {
                return self.old_message(reaction.message_id).map(OldValue::Message);
            }
            DispatchEvent::MessageReactionRemoveEmoji(reaction) => {
                return self.old_message(reaction.message_id).map(OldValue::Message);
            }
            DispatchEvent::EntitlementUpdate(entitlement)
            | DispatchEvent::EntitlementDelete(entitlement) => {
                return self.entitlement(entitlement.id).map(OldValue::Entitlement);
            }
            DispatchEvent::SubscriptionUpdate(subscription)
            | DispatchEvent::SubscriptionDelete(subscription) => {
                return self
                    .subscription(subscription.id)
                    .map(OldValue::Subscription);
            }
            _ => {}
        }
        let guild = guild?;
        let structure = guild.structure();
        match event {
            // An outage keeps the guild cached, a removal drops it; either
            // way this is its last known state.
            DispatchEvent::GuildUpdate(_) | DispatchEvent::GuildDelete(_) => {
                structure.guild().cloned().map(OldValue::Guild)
            }
            DispatchEvent::ChannelUpdate(channel) => match &**channel {
                Channel::Guild(channel) => structure
                    .channel(channel.id)
                    .and_then(CachedChannel::visible)
                    .cloned()
                    .map(OldValue::Channel),
                _ => None,
            },
            // A channel the bot could not see is deleted too; its last
            // known state is then the few fields the cache kept.
            DispatchEvent::ChannelDelete(channel) => match &**channel {
                Channel::Guild(channel) => match structure.channel(channel.id)? {
                    CachedChannel::Visible(visible) => Some(OldValue::Channel(Arc::clone(visible))),
                    CachedChannel::Obfuscated(hidden) => {
                        Some(OldValue::ObfuscatedChannel(Arc::new(*hidden)))
                    }
                },
                _ => None,
            },
            DispatchEvent::ThreadUpdate(thread) => guild.thread(thread.id).map(OldValue::Thread),
            DispatchEvent::ThreadDelete(thread) => guild.thread(thread.id).map(OldValue::Thread),
            DispatchEvent::GuildRoleUpdate(role) => {
                structure.role(role.role.id).cloned().map(OldValue::Role)
            }
            DispatchEvent::GuildRoleDelete(role) => {
                structure.role(role.role_id).cloned().map(OldValue::Role)
            }
            DispatchEvent::GuildMemberUpdate(member) => {
                let old = guild.member(member.user.id)?;
                let user = self.renames.before(&member.user);
                Some(old_member(&old, user))
            }
            DispatchEvent::GuildMemberRemove(member) => guild
                .member(member.user.id)
                .map(|member| old_member(&member, None)),
            DispatchEvent::GuildBanAdd(ban) => guild
                .member(ban.user.id)
                .map(|member| old_member(&member, None)),
            DispatchEvent::VoiceStateUpdate(state) => {
                guild.voice_state(state.user_id).map(OldValue::VoiceState)
            }
            DispatchEvent::GuildEmojisUpdate(_) if !self.policy.emojis => None,
            DispatchEvent::GuildStickersUpdate(_) if !self.policy.stickers => None,
            // Without the guild's data (still loading, or unavailable) the
            // lists are empty rather than known, so there is no old list.
            DispatchEvent::GuildEmojisUpdate(_) => structure.guild().map(|_| {
                let mut emojis: Vec<_> = structure.emojis().cloned().collect();
                emojis.sort_unstable_by_key(|emoji| emoji.id);
                OldValue::Emojis(Arc::new(emojis))
            }),
            DispatchEvent::GuildStickersUpdate(_) => structure.guild().map(|_| {
                let mut stickers: Vec<_> = structure.stickers().cloned().collect();
                stickers.sort_unstable_by_key(|sticker| sticker.id);
                OldValue::Stickers(Arc::new(stickers))
            }),
            DispatchEvent::StageInstanceUpdate(stage)
            | DispatchEvent::StageInstanceDelete(stage) => structure
                .stage_instance(stage.id)
                .cloned()
                .map(OldValue::StageInstance),
            DispatchEvent::GuildSoundboardSoundUpdate(sound) => structure
                .soundboard_sound(sound.sound_id)
                .cloned()
                .map(OldValue::SoundboardSound),
            DispatchEvent::GuildSoundboardSoundDelete(sound) => structure
                .soundboard_sound(sound.sound_id)
                .cloned()
                .map(OldValue::SoundboardSound),
            DispatchEvent::AutoModerationRuleUpdate(rule)
            | DispatchEvent::AutoModerationRuleDelete(rule) => structure
                .automod_rule(automod_rule_ids(rule)?.1)
                .cloned()
                .map(OldValue::AutoModerationRule),
            DispatchEvent::IntegrationUpdate(integration) => structure
                .integration(integration_ids(integration)?.1)
                .cloned()
                .map(OldValue::Integration),
            DispatchEvent::IntegrationDelete(integration) => structure
                .integration(integration.id)
                .cloned()
                .map(OldValue::Integration),
            DispatchEvent::PresenceUpdate(presence) => {
                guild.presence(presence.user.id).map(OldValue::Presence)
            }
            DispatchEvent::InviteDelete(invite) => guild.invite(&invite.code).map(OldValue::Invite),
            DispatchEvent::GuildScheduledEventUpdate(event)
            | DispatchEvent::GuildScheduledEventDelete(event) => {
                let (_, id) = scheduled_event_ids(event)?;
                structure
                    .scheduled_event(id)
                    .cloned()
                    .map(OldValue::ScheduledEvent)
            }
            _ => None,
        }
    }

    /// Applies the guild list of a new session of shard `shard.0` of
    /// `shard.1` (the guilds its `READY` named) to the cached guilds
    /// `include` selects, and records `user` as the bot's user: what
    /// `READY` does, limited to a part of the shard's guilds.
    ///
    /// Selected guilds of the shard that the list does not name are
    /// removed; listed guilds the cache has become
    /// [`Stale`](GuildCacheState::Stale) until their `GUILD_CREATE`, and
    /// listed guilds it lacks are added as
    /// [`Loading`](GuildCacheState::Loading). Pass only the listed guilds
    /// that `include` selects; others are ignored.
    ///
    /// `at` is the list's position in the guilds' event order, if known: a
    /// guild that applied an event at `at` or later is newer than the list
    /// and left as it is (it came from a snapshot taken after the list).
    ///
    /// For a worker of an event broker, which receives the guilds of some
    /// partitions only: applying the whole `READY` there would add every
    /// guild of the shard and remove none of another worker's.
    pub fn sync_shard_guilds(
        &self,
        user: UserId,
        shard: (u32, u32),
        guilds: &[GuildId],
        at: Option<EventPosition>,
        include: impl Fn(GuildId) -> bool,
    ) {
        self.current_user.store(user.get(), Ordering::Release);
        let total = NonZeroU32::new(shard.1).unwrap_or(NonZeroU32::MIN);
        self.set_shard_total(total);
        self.list_guilds(shard.0, total, guilds, at, include);
    }

    /// Prepares the cache for shard `shard.0` of `shard.1`, which connected
    /// but does not serve yet because other shards still do: like
    /// [`sync_shard_guilds`](Self::sync_shard_guilds), but
    /// [commands](Self::submit) keep going to the shards that serve now.
    ///
    /// Let `include` leave out the guilds that a running shard of this
    /// process keeps current: they stay as they are. Once the new shards take
    /// over, call [`set_shard_total`](Self::set_shard_total).
    pub fn expect_shard_guilds(
        &self,
        shard: (u32, u32),
        guilds: &[GuildId],
        include: impl Fn(GuildId) -> bool,
    ) {
        let total = NonZeroU32::new(shard.1).unwrap_or(NonZeroU32::MIN);
        self.list_guilds(shard.0, total, guilds, None, include);
    }

    /// Sets the bot's shard count, by which [`submit`](Self::submit) finds
    /// the shard of a command's guild. A `READY` sets it as well; call this
    /// when shards take over whose `READY` was only
    /// [prepared for](Self::expect_shard_guilds).
    pub fn set_shard_total(&self, total: NonZeroU32) {
        self.shard_total
            .store(u64::from(total.get()), Ordering::Release);
    }

    /// Applies the guild list of a new session of shard `number` of `total`
    /// to the cached guilds `include` selects; see
    /// [`sync_shard_guilds`](Self::sync_shard_guilds).
    fn list_guilds(
        &self,
        number: u32,
        total: NonZeroU32,
        guilds: &[GuildId],
        at: Option<EventPosition>,
        include: impl Fn(GuildId) -> bool,
    ) {
        let listed: HashSet<GuildId> = guilds.iter().copied().filter(|id| include(*id)).collect();
        let newer = |cache: &GuildCache| {
            at.is_some_and(|at| cache.applied().is_some_and(|applied| applied >= at))
        };
        let cached = self.guilds.pin();
        for (id, cache) in cached.iter() {
            if newer(cache) {
                continue;
            }
            if listed.contains(id) {
                cache.set_state(GuildCacheState::Stale);
            } else if id.shard_id(total) == number
                && include(*id)
                && let Some(cache) = cached.remove(id)
            {
                self.release_members(cache);
                self.forget_guild_messages(*id);
            }
        }
        for id in listed {
            if !cached.contains_key(&id) {
                cached.insert(
                    id,
                    self.new_guild_entry(GuildStructure::empty(id), GuildCacheState::Loading),
                );
            }
        }
    }

    /// A new session: the guilds `READY` lists are loading (or stale, if the
    /// cache has them from an earlier session), and guilds of the same shard
    /// that it does not list are gone.
    fn ready(&self, ready: &Ready) {
        self.current_user
            .store(ready.user.id.get(), Ordering::Release);
        let total = ready.shard.map_or(1, |[_, total]| total.max(1));
        self.shard_total.store(u64::from(total), Ordering::Release);
        let listed: HashSet<GuildId> = ready.guilds.iter().map(|guild| guild.id).collect();
        let shard = ready
            .shard
            .and_then(|[number, total]| Some((number, NonZeroU32::new(total)?)));
        let guilds = self.guilds.pin();
        for (id, cache) in guilds.iter() {
            if listed.contains(id) {
                cache.set_state(GuildCacheState::Stale);
            } else if shard.is_none_or(|(number, total)| id.shard_id(total) == number)
                && let Some(cache) = guilds.remove(id)
            {
                self.release_members(cache);
                self.forget_guild_messages(*id);
            }
        }
        for id in listed {
            if !guilds.contains_key(&id) {
                guilds.insert(
                    id,
                    self.new_guild_entry(GuildStructure::empty(id), GuildCacheState::Loading),
                );
            }
        }
    }

    fn guild_create(&self, guild: &GuildCreate) {
        match guild {
            GuildCreate::Available(guild) => {
                // As large as it will get: a map that grows hashes its
                // entries again each time.
                let mut channels = HashMap::with_capacity(guild.channels.len());
                channels.extend(guild.channels.iter().filter_map(|channel| match channel {
                    Channel::Guild(channel) => {
                        Some((channel.id, CachedChannel::from_channel(channel)))
                    }
                    _ => None,
                }));
                let mut structure = GuildStructure::empty(guild.id);
                structure.set_guild(Guild::from(&**guild));
                structure.channels = channels.into();
                structure.stage_instances = guild
                    .stage_instances
                    .iter()
                    .map(|stage| (stage.id, Arc::new(stage.clone())))
                    .collect();
                if self.policy.soundboard_sounds {
                    structure.soundboard_sounds = sound_map(&guild.soundboard_sounds);
                }
                structure.scheduled_events = guild
                    .guild_scheduled_events
                    .iter()
                    .filter_map(|event| {
                        let (_, id) = scheduled_event_ids(event)?;
                        Some((id, Arc::new(event.clone())))
                    })
                    .collect();
                self.policy.leave_out(&mut structure);
                let threads = Threads {
                    members: HashMap::new(),
                    joined: guild
                        .threads
                        .iter()
                        .filter(|thread| thread.member.is_some())
                        .map(|thread| thread.id)
                        .collect(),
                    threads: guild
                        .threads
                        .iter()
                        .map(|thread| (thread.id, Arc::new(thread.clone())))
                        .collect(),
                };
                let current_user = self.current_user_id();
                let voice_states: HashMap<_, _> = guild
                    .voice_states
                    .iter()
                    .filter(|state| state.channel_id.is_some())
                    .filter(|state| self.policy.voice_states || Some(state.user_id) == current_user)
                    .map(|state| (state.user_id, Arc::new(state.clone())))
                    .collect();
                // discord: developers/events/gateway-events.mdx, "Guild
                // Create": on large guilds offline members are left out.
                let presences: HashMap<_, _> = if self.policy.presences {
                    guild
                        .presences
                        .iter()
                        .map(|presence| (presence.user.id, Arc::new(presence.clone())))
                        .collect()
                } else {
                    HashMap::new()
                };
                let in_voice: HashSet<UserId> = guild
                    .voice_states
                    .iter()
                    .filter(|state| state.channel_id.is_some())
                    .map(|state| state.user_id)
                    .collect();
                let member_models = &self.policy.member_models;
                let mut models = ModelMap::for_models(member_models);
                let kept = if self.policy.members.keeps_everyone() {
                    guild.members.len()
                } else {
                    // Only a few are kept, and room for all stays allocated.
                    0
                };
                let mut members = HashMap::with_capacity(kept);
                members.extend(
                    guild
                        .members
                        .iter()
                        .filter_map(|member| {
                            let voice = in_voice.contains(&member.user.id);
                            let admitted = self.admit(
                                &member.user,
                                Some(guild.owner_id),
                                voice,
                                None,
                                |user| CachedMember::from_member(member, user),
                            );
                            for ((map, model), value) in models
                                .iter_mut()
                                .zip(member_models)
                                .zip(admitted.models.into_iter().flatten())
                            {
                                map.set(model, member.user.id, value);
                            }
                            admitted.member
                        })
                        .map(|member| (member.user_id, Arc::new(member))),
                );

                let guilds = self.guilds.pin();
                // A full replacement, not a merge. Readers holding the old
                // entry see the new data too.
                let cache = match guilds.get(&guild.id) {
                    Some(cache) => {
                        cache.replace(structure);
                        cache
                    }
                    None => guilds.get_or_insert(
                        guild.id,
                        self.new_guild_entry(structure, GuildCacheState::Loading),
                    ),
                };
                *cache.threads.write() = threads;
                *cache.voice_states.write() = voice_states;
                *cache.presences.write() = presences;
                // Events about these may have been missed before this
                // `GUILD_CREATE`, and it does not list them.
                cache.bans.write().clear();
                cache.invites.write().clear();
                let old = std::mem::replace(&mut *cache.members.write(), members);
                for member in old.values() {
                    user::release(&self.users, &member.user);
                }
                *cache.models.write() = models;
                // 0 is what a missing count reads as: the bot is a member.
                let count = u64::try_from(guild.member_count).ok();
                cache.set_member_count(count.filter(|count| *count > 0));
                cache.set_state(GuildCacheState::Ready);
            }
            GuildCreate::Unavailable(guild) => {
                let guilds = self.guilds.pin();
                match guilds.get(&guild.id) {
                    Some(cache) => cache.set_state(GuildCacheState::Unavailable),
                    None => {
                        guilds.insert(
                            guild.id,
                            self.new_guild_entry(
                                GuildStructure::empty(guild.id),
                                GuildCacheState::Unavailable,
                            ),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    /// The member `build` makes, if the member policy keeps it, holding a
    /// reference to its user in the global map; and the member's custom
    /// models. `old` is the cached member it is to replace, if the caller
    /// has it at hand.
    fn admit(
        &self,
        user: &User,
        owner: Option<UserId>,
        in_voice: bool,
        old: Option<&CachedMember>,
        build: impl FnOnce(Arc<UserEntry>) -> CachedMember,
    ) -> Admitted {
        let held = old.map(|old| &old.user);
        let policy = &self.policy.members;
        let models = &self.policy.member_models;
        let facts = MemberFacts {
            owner,
            current_user: self.current_user_id(),
            in_voice,
        };
        if policy.needs_member() || !models.is_empty() {
            // Filters and model conversions are user code: they run on a
            // detached copy, outside every lock. Models never take a
            // reference to the global user.
            let mut member = build(UserEntry::detached(user));
            let values = (!models.is_empty()).then(|| {
                models
                    .iter()
                    .map(|model| model.admit(&member, facts))
                    .collect()
            });
            let member = policy.keeps(&member, facts).then(|| {
                member.user = user::acquire(&self.users, user, held);
                member
            });
            Admitted {
                member,
                models: values,
            }
        } else {
            Admitted {
                member: policy
                    .keeps_id(user.id, facts)
                    .then(|| build(user::acquire(&self.users, user, held))),
                models: None,
            }
        }
    }

    /// Stores what [`admit`](Self::admit) decided for member `user_id`:
    /// members and models it does not select are removed.
    fn store(&self, cache: &GuildCache, user_id: UserId, admitted: Admitted) {
        self.store_member(cache, user_id, admitted.member);
        if let Some(values) = admitted.models {
            self.store_models(cache, user_id, values, true);
        }
    }

    /// Stores the custom models of member `user_id`, one value per
    /// registered model; a `None` removes that model when `remove` is set
    /// and leaves it otherwise.
    fn store_models(
        &self,
        cache: &GuildCache,
        user_id: UserId,
        values: Vec<Option<ModelValue>>,
        remove: bool,
    ) {
        let models = &self.policy.member_models;
        let mut maps = cache.models.write();
        if maps.is_empty() {
            if values.iter().all(Option::is_none) {
                return;
            }
            *maps = ModelMap::for_models(models);
        }
        for ((map, model), value) in maps.iter_mut().zip(models).zip(values) {
            if value.is_some() || remove {
                map.set(model, user_id, value);
            }
        }
    }

    /// Removes every custom model of member `user_id`.
    fn remove_models(&self, cache: &GuildCache, user_id: UserId) {
        let models = &self.policy.member_models;
        if models.is_empty() {
            return;
        }
        for (map, model) in cache.models.write().iter_mut().zip(models) {
            map.set(model, user_id, None);
        }
    }

    /// `VOICE_STATE_UPDATE` of a guild member: the voice state, and the
    /// member as the policy now judges it.
    fn voice_state_update(&self, cache: &GuildCache, state: &VoiceState) {
        let in_voice = state.channel_id.is_some();
        let keep_state = self.policy.voice_states || self.current_user_id() == Some(state.user_id);
        {
            let mut states = cache.voice_states.write();
            if in_voice && keep_state {
                states.insert(state.user_id, Arc::new(state.clone()));
            } else {
                states.remove(&state.user_id);
            }
        }
        // Someone who leaves voice may have left the guild before, and the
        // event for that never comes again: only who joins voice is new.
        if let Some(member) = &state.member
            && (in_voice || cache.has_member(state.user_id))
        {
            let owner = cache.owner_id();
            let old = cache.member(state.user_id);
            let admitted = self.admit(&member.user, owner, in_voice, old.as_deref(), |user| {
                CachedMember::from_member(member, user)
            });
            self.store(cache, state.user_id, admitted);
            return;
        }
        // No member data, and the member may have been kept only for being
        // in voice.
        self.judge_again(cache, state.user_id, in_voice);
    }

    /// Judges the cached member `user_id` again, after something other than
    /// its data changed, and removes it if the policy no longer keeps it.
    fn judge_again(&self, cache: &GuildCache, user_id: UserId, in_voice: bool) {
        let facts = MemberFacts {
            owner: cache.owner_id(),
            current_user: self.current_user_id(),
            in_voice,
        };
        if let Some(cached) = cache.member(user_id)
            && !self.policy.members.keeps(&cached, facts)
        {
            self.store_member(cache, user_id, None);
        }
        // Models keep no full member to judge: only what the facts tell.
        let models = &self.policy.member_models;
        if !models.is_empty() {
            for (map, model) in cache.models.write().iter_mut().zip(models) {
                if map.contains(user_id) && !model.select.keeps_by_facts(user_id, facts) {
                    map.set(model, user_id, None);
                }
            }
        }
    }

    /// Takes the user of `presence` into the cache, remembering the one it
    /// replaced for the member update that tells the same change.
    fn presence_user(&self, presence: &Presence) {
        if let Some((before, after)) = user::merge_presence_user(&self.users, &presence.user) {
            self.renames.remember(before, after);
        }
    }

    /// Stores `presence` if the policy keeps presences.
    fn store_presence(&self, cache: &GuildCache, presence: &Presence) {
        if self.policy.presences {
            cache
                .presences
                .write()
                .insert(presence.user.id, Arc::new(Presence::clone(presence)));
        }
    }

    /// Removes the deleted role `role` from the bot's own cached member:
    /// the role hierarchy checks rest on it, and nothing says that Discord
    /// sends a member update for it. Other members keep the ID until their
    /// next event (every lookup skips it): going through all of them would
    /// hold up a large guild's events.
    fn forget_own_role(&self, cache: &GuildCache, role: RoleId) {
        let Some(own) = self.current_user_id().and_then(|user| cache.member(user)) else {
            return;
        };
        if own.roles.contains(&role) {
            let mut member = CachedMember::clone(&own);
            member.roles = own.roles.iter().copied().filter(|id| *id != role).collect();
            // The same user reference moves on to the changed member.
            cache.members.write().insert(own.user_id, Arc::new(member));
        }
    }

    /// Whether the bot, just removed from thread `id`, no longer gets the
    /// thread's events: a private thread, unless the bot may manage threads.
    // discord: developers/topics/threads.mdx, "Gaining Access to Private
    // Threads": "Private threads are only synced to you if you are a member
    // or a moderator"; "Public & Private Threads" (moderator:
    // `MANAGE_THREADS`).
    fn lost_thread(&self, cache: &GuildCache, id: ChannelId) -> bool {
        let Some(thread) = cache.thread(id) else {
            return false;
        };
        if thread.kind != ChannelType::PrivateThread {
            return false;
        }
        let own = self.current_user_id().and_then(|user| cache.member(user));
        let (Some(own), Some(parent)) = (own, thread.parent_id) else {
            return false;
        };
        // A timeout does not take the thread away, so it is left out.
        let member = MemberView::new(own.user_id, &own.roles);
        cache
            .permissions_in(&member, parent, Wall::from_unix_millis(0), None)
            .known()
            .is_some_and(|granted| {
                !granted.intersects(Permissions::MANAGE_THREADS | Permissions::ADMINISTRATOR)
            })
    }

    /// Stores `member` as guild member `user_id`, or removes that member
    /// when `member` is `None`, releasing the user of the one replaced.
    fn store_member(&self, cache: &GuildCache, user_id: UserId, member: Option<CachedMember>) {
        let old = match member {
            Some(member) => cache.members.write().insert(user_id, Arc::new(member)),
            None => cache.members.write().remove(&user_id),
        };
        if let Some(old) = old {
            user::release(&self.users, &old.user);
        }
    }

    /// Executes a [`CacheCommand::Refresh`](crate::CacheCommand::Refresh);
    /// returns whether it replaced the guild's data and made it `Partial`
    /// (rather than only filling gaps, or doing nothing for a guild that
    /// was `Ready` or `Partial` already).
    pub(crate) fn refresh(&self, cache: &GuildCache, refresh: GuildRefresh) -> bool {
        // Events keep the structure of both current; a REST copy is never
        // newer.
        if cache.state().has_structure() {
            return false;
        }
        // Unchanged since the fetch began: the REST copy is the newest data.
        // Otherwise events after the fetch are newer than parts of it, and
        // it may only fill gaps.
        let current = refresh.base_version == Some(cache.version());
        let GuildRefresh {
            guild,
            channels,
            threads,
            thread_members,
            current_member,
            current_voice_state,
            ..
        } = refresh;
        let owner = Some(guild.owner_id);
        let channels = channels.iter().filter_map(|channel| match channel {
            Channel::Guild(channel) if !cache.is_tombstoned(channel.id) => Some(channel),
            _ => None,
        });
        let threads = threads
            .into_iter()
            .filter(|thread| !cache.is_tombstoned(thread.id));
        cache.update(|structure| {
            if current {
                // Hidden channels are never in a REST response; keep them.
                structure
                    .channels
                    .retain(|_, channel| channel.visible().is_none());
                for channel in channels {
                    structure
                        .channels
                        .insert(channel.id, CachedChannel::from_channel(channel));
                }
                structure.set_guild(guild);
                self.policy.leave_out(structure);
                structure.roles.retain(|id, _| !cache.is_tombstoned(*id));
                return;
            }
            for channel in channels {
                structure
                    .channels
                    .entry(channel.id)
                    .or_insert_with(|| CachedChannel::from_channel(channel));
            }
            if structure.guild.is_none() {
                structure.set_guild(guild);
                self.policy.leave_out(structure);
                structure.roles.retain(|id, _| !cache.is_tombstoned(*id));
            } else {
                for role in guild.roles {
                    if !cache.is_tombstoned(role.id) {
                        structure
                            .roles
                            .entry(role.id)
                            .or_insert_with(|| Arc::new(role));
                    }
                }
            }
        });
        // discord: developers/resources/guild.mdx, "List Active Guild
        // Threads": the members carry their thread's `id`; one without it
        // cannot be placed and is skipped.
        let mut joined: HashSet<ChannelId> = thread_members
            .iter()
            .filter_map(|member| member.id)
            .collect();
        {
            let mut cached = cache.threads.write();
            if current {
                *cached = Threads {
                    members: HashMap::new(),
                    joined,
                    threads: threads
                        .map(|thread| (thread.id, Arc::new(thread)))
                        .collect(),
                };
            } else {
                let cached = &mut *cached;
                for thread in threads {
                    if let hashbrown::hash_map::Entry::Vacant(entry) =
                        cached.threads.entry(thread.id)
                    {
                        if joined.remove(&thread.id) {
                            cached.joined.insert(thread.id);
                        }
                        entry.insert(Arc::new(thread));
                    }
                }
            }
        }
        // Before the member: whether the bot is in voice counts when the
        // member policy judges it.
        // Only a current copy: the bot's voice state updates move the
        // version, so otherwise an event may have changed it since, and
        // an absent entry cannot tell "left voice" from "never known".
        if current && let (Some(state), Some(user)) = (current_voice_state, self.current_user_id())
        {
            let mut states = cache.voice_states.write();
            match state {
                Some(state) if state.user_id == user && state.channel_id.is_some() => {
                    states.insert(user, Arc::new(state));
                }
                _ => {
                    states.remove(&user);
                }
            }
        }
        if let Some(member) = current_member
            && (current || cache.member(member.user.id).is_none())
        {
            let in_voice = cache.in_voice(member.user.id);
            let admitted = self.admit(&member.user, owner, in_voice, None, |user| {
                CachedMember::from_member(&member, user)
            });
            self.store(cache, member.user.id, admitted);
        }
        // Only a `GUILD_CREATE` brings the members, voice states and
        // presences that make a guild `Ready`.
        if current {
            cache.set_state(GuildCacheState::Partial);
        }
        current
    }

    /// Guild member `user_id` left or was kicked: its member, presence and
    /// thread memberships go.
    fn member_left(&self, cache: &GuildCache, user_id: UserId) {
        self.store_member(cache, user_id, None);
        self.traces_left(cache, user_id);
    }

    /// Removes what the cache keeps of `user_id` besides the member, for a
    /// user who left the guild. Discord sends no presence or thread member
    /// event for them, so these would otherwise show the user online and in
    /// threads until the next `GUILD_CREATE`.
    fn traces_left(&self, cache: &GuildCache, user_id: UserId) {
        self.remove_models(cache, user_id);
        cache.presences.write().remove(&user_id);
        let mut threads = cache.threads.write();
        for members in threads.members.values_mut() {
            members.remove(&user_id);
        }
    }

    /// Removes guild member `user_id`, releasing its user.
    pub(crate) fn remove_member(&self, cache: &GuildCache, user_id: UserId) {
        self.store_member(cache, user_id, None);
    }

    /// Removes every cached guild that `remove` selects, with its members,
    /// threads, voice states and cached messages; returns how many were
    /// removed. No events are produced.
    ///
    /// For a worker of an event broker that stops receiving a partition:
    /// the partition's guilds would go stale.
    pub fn remove_guilds(&self, remove: impl Fn(GuildId) -> bool) -> usize {
        let guilds = self.guilds.pin();
        let mut removed = 0;
        for id in guilds.keys() {
            if remove(*id)
                && let Some(cache) = guilds.remove(id)
            {
                self.release_members(cache);
                self.forget_guild_messages(*id);
                removed += 1;
            }
        }
        removed
    }

    /// Releases the users of a guild leaving the cache.
    pub(crate) fn release_members(&self, cache: &GuildCache) {
        let members = std::mem::take(&mut *cache.members.write());
        for member in members.values() {
            user::release(&self.users, &member.user);
        }
        cache.models.write().clear();
    }

    /// A new cache entry for a guild, with a fresh
    /// [`version`](GuildCache::version): an entry that replaces a removed
    /// one never shares its version, so a command guarded by the old
    /// entry's version cannot act on the new one.
    pub(crate) fn new_guild_entry(
        &self,
        structure: GuildStructure,
        state: GuildCacheState,
    ) -> Arc<GuildCache> {
        let cache = Arc::new(GuildCache::new(structure, state));
        cache.set_version(self.versions.fetch_add(1, Ordering::AcqRel) + 1);
        cache
    }

    /// Removes guild `id` as a `GUILD_DELETE` for a guild the bot left
    /// does: its members release their users and its messages are
    /// forgotten. Does nothing for a guild the cache does not know.
    pub(crate) fn remove_guild(&self, id: GuildId) {
        if let Some(cache) = self.guilds.pin().remove(&id) {
            self.release_members(cache);
            self.forget_guild_messages(id);
        }
    }

    fn with_guild(&self, id: GuildId, change: impl FnOnce(&GuildCache)) {
        if let Some(cache) = self.guilds.pin().get(&id) {
            change(cache);
        }
    }
}

/// The guild whose [`GuildCache::version`] `event` moves: events that
/// change data a [`CacheCommand::Refresh`](crate::CacheCommand::Refresh)
/// replaces (metadata, roles, emojis, stickers, channels, threads, the
/// bot's own membership and its own voice state) or say that the guild is
/// away. `None` for every other
/// event.
fn refreshed_guild(event: &DispatchEvent, current_user: Option<UserId>) -> Option<GuildId> {
    let own = |user: UserId| Some(user) == current_user;
    match event {
        // An outage too: a refresh fetched before it must not make the guild
        // look available.
        DispatchEvent::GuildDelete(guild) => Some(guild.id),
        DispatchEvent::GuildCreate(_)
        | DispatchEvent::GuildUpdate(_)
        | DispatchEvent::ChannelCreate(_)
        | DispatchEvent::ChannelUpdate(_)
        | DispatchEvent::ChannelDelete(_)
        | DispatchEvent::ChannelPinsUpdate(_)
        | DispatchEvent::GuildRoleCreate(_)
        | DispatchEvent::GuildRoleUpdate(_)
        | DispatchEvent::GuildRoleDelete(_)
        | DispatchEvent::GuildEmojisUpdate(_)
        | DispatchEvent::GuildStickersUpdate(_)
        | DispatchEvent::ThreadCreate(_)
        | DispatchEvent::ThreadUpdate(_)
        | DispatchEvent::ThreadDelete(_)
        | DispatchEvent::ThreadListSync(_)
        | DispatchEvent::ThreadMemberUpdate(_)
        | DispatchEvent::ThreadMembersUpdate(_) => event.guild_id(),
        DispatchEvent::GuildMemberAdd(member) if own(member.user.id) => Some(member.guild_id),
        DispatchEvent::GuildMemberUpdate(member) if own(member.user.id) => Some(member.guild_id),
        DispatchEvent::VoiceStateUpdate(state) if own(state.user_id) => state.guild_id,
        _ => None,
    }
}

/// The guild whose [`applied`](GuildCache::applied) position orders `event`:
/// its guild if Discord sends it on that guild's shard, `None` otherwise.
///
/// An [`EventPosition`] is only comparable within one shard's stream.
/// Entitlement and subscription events come on shard 0 only, even when an
/// entitlement belongs to a guild routed to another shard, so comparing or
/// storing their position on that guild would mix two streams.
// discord: developers/events/gateway.mdx, Sharding ("Gateway events that do
// not contain a guild_id will only be sent to the first shard ... This
// includes Direct Message (DM), subscription and entitlement events.")
fn ordered_guild(event: &DispatchEvent) -> Option<GuildId> {
    match event {
        DispatchEvent::EntitlementCreate(_)
        | DispatchEvent::EntitlementUpdate(_)
        | DispatchEvent::EntitlementDelete(_)
        | DispatchEvent::SubscriptionCreate(_)
        | DispatchEvent::SubscriptionUpdate(_)
        | DispatchEvent::SubscriptionDelete(_) => None,
        _ => event.guild_id(),
    }
}

/// `CHANNEL_PINS_UPDATE` of a guild channel or thread: the time of its newest
/// pin, none when no pin is left.
// discord: developers/events/gateway-events.mdx, "Channel Pins Update".
fn pins_update(cache: &GuildCache, pins: &ChannelPinsUpdate) {
    let id = pins.channel_id;
    if let Some(thread) = cache.threads.write().threads.get_mut(&id) {
        Arc::make_mut(thread).last_pin_timestamp = pins.last_pin_timestamp;
        return;
    }
    // Looked at first: a change copies the map of channels.
    let structure = cache.structure();
    if structure
        .channel(id)
        .and_then(CachedChannel::visible)
        .is_none()
    {
        return;
    }
    cache.update(|structure| {
        if let Some(CachedChannel::Visible(channel)) = structure.channels.get_mut(&id) {
            Arc::make_mut(channel).last_pin_timestamp = pins.last_pin_timestamp;
        }
    });
}

/// `CHANNEL_UPDATE` of a guild channel, noticing visibility changes.
fn channel_update(owner: &Cache, cache: &GuildCache, channel: &GuildChannel) -> Option<CacheEvent> {
    let new = CachedChannel::from_channel(channel);
    let old = cache.structure().channel(channel.id).cloned();
    let event = match (&old, &new) {
        (Some(CachedChannel::Obfuscated(_)), CachedChannel::Visible(visible)) => {
            Some(CacheEvent::ChannelRevealed {
                channel: visible.clone(),
            })
        }
        // A hidden channel whose position or parent changed is an ordinary
        // update.
        (Some(CachedChannel::Obfuscated(_)), CachedChannel::Obfuscated(_)) => None,
        (old, CachedChannel::Obfuscated(_)) => Some(CacheEvent::ChannelHidden {
            guild_id: channel.guild_id,
            id: channel.id,
            last_known: old.as_ref().and_then(|old| old.visible().cloned()),
        }),
        (_, CachedChannel::Visible(_)) => None,
    };
    cache.update(|structure| {
        structure.channels.insert(channel.id, new);
    });
    if matches!(event, Some(CacheEvent::ChannelHidden { .. })) {
        // discord: developers/resources/channel.mdx, "Obfuscated Channels":
        // no more events arrive for what the bot cannot see.
        owner.forget_channel_messages(channel.id);
        for thread in cache.threads.write().remove_children(channel.id) {
            owner.forget_channel_messages(thread);
        }
    }
    event
}

/// `THREAD_LIST_SYNC`: the active threads of some parent channels (or of the
/// whole guild) are replaced.
fn thread_list_sync(cache: &GuildCache, sync: &ThreadListSync) {
    let mut threads = cache.threads.write();
    // discord: developers/events/gateway-events.mdx, "Thread List Sync":
    // without `channel_ids`, the threads of the whole guild are synced.
    let synced = |thread: &Thread| match (&sync.channel_ids, thread.parent_id) {
        (None, _) => true,
        (Some(parents), Some(parent)) => parents.contains(&parent),
        (Some(_), None) => false,
    };
    let stale: Vec<ChannelId> = threads
        .threads
        .values()
        .filter(|thread| !thread.thread_metadata.archived && synced(thread))
        .map(|thread| thread.id)
        .collect();
    for id in stale {
        threads.remove(id);
    }
    for thread in &sync.threads {
        threads.joined.remove(&thread.id);
        threads.threads.insert(thread.id, Arc::new(thread.clone()));
    }
    // discord: developers/events/gateway-events.mdx, "Thread List Sync":
    // the members name their thread; one without `id` cannot be placed.
    for member in &sync.members {
        if let Some(thread) = member.id {
            threads.joined.insert(thread);
        }
    }
}

/// `THREAD_MEMBERS_UPDATE`: the member count, and the bot's membership if
/// the bot was added or removed.
fn thread_members_update(
    cache: &GuildCache,
    update: &ThreadMembersUpdate,
    current_user: Option<UserId>,
    keep_members: bool,
) {
    let mut threads = cache.threads.write();
    if let Some(thread) = threads.threads.get_mut(&update.id) {
        Arc::make_mut(thread).member_count = update.member_count;
        if keep_members {
            let members = threads.members.entry(update.id).or_default();
            for member in update.added_members.iter().flatten() {
                members.insert(
                    member.user_id,
                    CachedThreadMember {
                        thread_id: update.id,
                        user_id: member.user_id,
                        join_timestamp: member.join_timestamp,
                        flags: member.flags,
                    },
                );
            }
            for user in update.removed_member_ids.iter().flatten() {
                members.remove(user);
            }
        }
    }
    let Some(current_user) = current_user else {
        return;
    };
    let added = update
        .added_members
        .iter()
        .flatten()
        .any(|member| member.user_id == current_user);
    if added {
        threads.joined.insert(update.id);
    } else if removes(update, Some(current_user)) {
        threads.joined.remove(&update.id);
    }
}

/// Whether `update` removes `user` from its thread.
fn removes(update: &ThreadMembersUpdate, user: Option<UserId>) -> bool {
    let mut removed = update.removed_member_ids.iter().flatten();
    user.is_some_and(|user| removed.any(|id| *id == user))
}

/// `member` as an old value: with its user of now, or with `user`, the one
/// from before a change the cache has already. The shared user would show
/// the event's own change by the time a handler looks.
fn old_member(member: &CachedMember, user: Option<Arc<User>>) -> OldValue {
    let user = user.unwrap_or_else(|| member.user());
    OldValue::Member(Arc::new(member.frozen(user)))
}

/// The guild and ID of an auto moderation rule of a known trigger type.
pub(crate) fn automod_rule_ids(
    rule: &AutoModerationRule,
) -> Option<(GuildId, AutoModerationRuleId)> {
    Some(match rule {
        AutoModerationRule::DefaultKeywordList(rule) => (rule.guild_id, rule.id),
        AutoModerationRule::Keyword(rule) => (rule.guild_id, rule.id),
        AutoModerationRule::MlSpam(rule) => (rule.guild_id, rule.id),
        AutoModerationRule::MentionSpam(rule) => (rule.guild_id, rule.id),
        // The API description types this ID loosely; it is a rule ID.
        AutoModerationRule::UserProfile(rule) => (rule.guild_id, rule.id),
        _ => return None,
    })
}

/// The guild and ID of an integration of a known type.
pub(crate) fn integration_ids(
    integration: &GatewayIntegration,
) -> Option<(GuildId, IntegrationId)> {
    Some(match integration {
        GatewayIntegration::Discord(integration) => (integration.guild_id, integration.id),
        GatewayIntegration::GuildSubscription(integration) => {
            (integration.guild_id, integration.id)
        }
        GatewayIntegration::ExternalConnection(integration) => {
            (integration.guild_id, integration.id)
        }
        _ => return None,
    })
}

/// Soundboard sounds keyed by their IDs.
fn sound_map(sounds: &[SoundboardSound]) -> HashMap<SoundboardSoundId, Arc<SoundboardSound>> {
    sounds
        .iter()
        .map(|sound| (sound.sound_id, Arc::new(sound.clone())))
        .collect()
}

/// The guild and ID of a scheduled event of a known kind.
pub(crate) fn scheduled_event_ids(
    event: &AnyScheduledEvent,
) -> Option<(GuildId, ScheduledEventId)> {
    match event {
        AnyScheduledEvent::External(event) => Some((event.guild_id, event.id)),
        AnyScheduledEvent::StageInstance(event) => Some((event.guild_id, event.id)),
        AnyScheduledEvent::Voice(event) => Some((event.guild_id, event.id)),
        _ => None,
    }
}

/// What [`Cache::admit`] decided for one member event.
struct Admitted {
    /// The full member to store, if the member policy keeps it.
    member: Option<CachedMember>,
    /// One value per custom model (`None`: not selected); `None` when no
    /// model is registered.
    models: Option<Vec<Option<ModelValue>>>,
}
