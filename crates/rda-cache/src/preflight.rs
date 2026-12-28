//! Permission preflight checks against the cache's data.
//!
//! These wrap the pure checks of [`rda_model::permissions::preflight`]
//! with the bot's own cached membership and the cached guild. Whenever the
//! cache cannot be sure (the guild is neither
//! [`Ready`](crate::GuildCacheState::Ready) nor
//! [`Partial`](crate::GuildCacheState::Partial), the bot's membership or a
//! target member is not cached, a channel is obfuscated) the answer is
//! [`Preflight::Unknown`], never [`Preflight::Denied`].

use std::sync::atomic::Ordering;

use rda_base::time::Wall;
use rda_model::channel::Channel;
use rda_model::gateway::DispatchEvent;
use rda_model::id::{ChannelId, GuildId, RoleId};
use rda_model::permissions::moderation::{ModerationAction, ModerationBlock, check_moderation};
use rda_model::permissions::preflight::{
    ChannelAction, GuildAction, MemberAction, RoleAction, Target, check_channel, check_guild,
    check_member, check_role,
};
use rda_model::permissions::{MemberView, Preflight, UnknownReason};

use crate::Cache;
use crate::guild::GuildCache;

/// How many channels `guild_of_channel` remembers at most.
const CHANNEL_HINTS_MAX: usize = 65_536;

/// What `guild_of_channel` remembers of a channel.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ChannelHint {
    /// The guild it was last found in.
    In(GuildId),
    /// No guild had it, as of this count of [`Cache::channels_added`]
    /// (a DM channel, or one of a guild the cache does not have).
    Nowhere(u64),
}

/// Ends the remembered misses of `guild_of_channel` when it is dropped:
/// held while channels or threads are added to the cache, so that a lookup
/// that ran before they were there does not outlive the change.
pub(crate) struct AddsChannels<'a>(pub(crate) &'a Cache);

impl Drop for AddsChannels<'_> {
    fn drop(&mut self) {
        self.0.channels_added.fetch_add(1, Ordering::AcqRel);
    }
}

impl GuildCache {
    /// Whether `channel` is a channel or thread of this guild.
    fn has_channel(&self, channel: ChannelId) -> bool {
        self.structure().channel(channel).is_some()
            || self.threads.read().threads.contains_key(&channel)
    }
}

impl Cache {
    /// The guild that channel or thread `channel` belongs to, if the cache
    /// has the channel.
    ///
    /// The first lookup of a channel looks through every cached guild;
    /// the answer is remembered and checked on later lookups, so repeated
    /// lookups of the same channel are cheap. That a channel is in no
    /// guild, such as a DM channel, is remembered until the cache learns of
    /// a new channel or thread. A guild ID you already have (from an event
    /// or interaction) is still the faster route.
    pub fn guild_of_channel(&self, channel: ChannelId) -> Option<GuildId> {
        let has = |cache: &GuildCache| cache.has_channel(channel);
        // Read before looking: a channel added meanwhile ends the miss.
        let added = self.channels_added.load(Ordering::Acquire);
        let hints = self.channel_guilds.pin();
        match hints.get(&channel).copied() {
            Some(ChannelHint::In(guild)) => {
                if self
                    .guilds
                    .pin()
                    .get(&guild)
                    .is_some_and(|cache| has(cache))
                {
                    return Some(guild);
                }
            }
            Some(ChannelHint::Nowhere(then)) if then == added => return None,
            Some(ChannelHint::Nowhere(_)) | None => {}
        }
        #[cfg(test)]
        tests::SCANS.set(tests::SCANS.get() + 1);
        let found = self
            .guilds
            .pin()
            .iter()
            .find(|(_, cache)| has(cache))
            .map(|(id, _)| *id);
        // Hints of deleted channels are only dropped when looked up again,
        // so the table is bounded by starting over when it grows large.
        if hints.len() >= CHANNEL_HINTS_MAX {
            hints.clear();
        }
        hints.insert(
            channel,
            found.map_or(ChannelHint::Nowhere(added), ChannelHint::In),
        );
        found
    }

    /// Whether `event` brings a channel or thread the cache does not have.
    pub(crate) fn brings_channel(&self, event: &DispatchEvent) -> bool {
        let is_new = |guild: GuildId, channel: ChannelId| {
            self.guild(guild)
                .is_some_and(|cache| !cache.has_channel(channel))
        };
        match event {
            DispatchEvent::GuildCreate(_) | DispatchEvent::ThreadListSync(_) => true,
            DispatchEvent::ChannelCreate(channel) | DispatchEvent::ChannelUpdate(channel) => {
                matches!(&**channel, Channel::Guild(channel) if is_new(channel.guild_id, channel.id))
            }
            DispatchEvent::ThreadCreate(thread) => is_new(thread.guild_id, thread.id),
            DispatchEvent::ThreadUpdate(thread) => is_new(thread.guild_id, thread.id),
            _ => false,
        }
    }

    /// Whether the bot may do `action` in channel or thread `channel` of
    /// `guild`, from the cached guild and the bot's cached membership.
    ///
    /// With `guild` set to `None`, the guild is looked up with
    /// [`guild_of_channel`](Self::guild_of_channel); a channel the cache
    /// does not have gives `Unknown(ChannelMissing)`. `now` is the current
    /// wall time, which decides whether the bot's timeout is over. The
    /// voice channel the bot is connected to may be visible to it without View
    /// Channel, which gives `Unknown(HiddenButConnected)`.
    pub fn preflight_channel(
        &self,
        guild: Option<GuildId>,
        channel: ChannelId,
        action: ChannelAction,
        now: impl Into<Wall>,
    ) -> Preflight {
        let now = now.into();
        let Some(guild) = guild.or_else(|| self.guild_of_channel(channel)) else {
            return Preflight::Unknown(UnknownReason::ChannelMissing);
        };
        self.with_bot(guild, channel, |cache, view, bot| {
            let voice = cache
                .voice_state(bot.user_id)
                .and_then(|state| state.channel_id);
            let bot = bot.view().in_voice(voice);
            check_channel(view, &bot, channel, action, now)
        })
    }

    /// Whether the bot may do the guild-wide `action` in `guild`.
    pub fn preflight_guild(
        &self,
        guild: GuildId,
        action: GuildAction,
        now: impl Into<Wall>,
    ) -> Preflight {
        let now = now.into();
        self.with_bot(guild, guild.cast(), |_, view, bot| {
            check_guild(view, &bot.view(), action, now)
        })
    }

    /// Whether the bot may do `action` to `target` in `guild`.
    ///
    /// A [`Target::Unknown`] user is looked up among the cached members
    /// (by default only the bot's own membership is cached, see
    /// [`MemberPolicy`](crate::MemberPolicy)); pass a
    /// [`Target::Member`] built from data you have, such as the resolved
    /// member of an interaction, to check the role hierarchy without
    /// caching members.
    pub fn preflight_member(
        &self,
        guild: GuildId,
        target: Target<'_>,
        action: MemberAction,
        now: impl Into<Wall>,
    ) -> Preflight {
        let now = now.into();
        self.with_bot(guild, guild.cast(), |cache, view, bot| {
            let cached = match target {
                Target::Unknown(user) => cache.member(user),
                _ => None,
            };
            let target = match &cached {
                Some(member) => Target::Member(member.view()),
                None => target,
            };
            check_member(view, &bot.view(), target, action, now)
        })
    }

    /// Whether the bot may do `action` with role `role` of `guild`.
    pub fn preflight_role(
        &self,
        guild: GuildId,
        role: RoleId,
        action: RoleAction,
        now: impl Into<Wall>,
    ) -> Preflight {
        let now = now.into();
        self.with_bot(guild, guild.cast(), |_, view, bot| {
            check_role(view, &bot.view(), role, action, now)
        })
    }

    /// Whether the bot may do `action` to `target` in `guild`, by the
    /// rules of [`check_moderation`]: `Ok(None)` if nothing stands in the
    /// way, otherwise the first [`ModerationBlock`].
    ///
    /// Reads the bot's cached membership (with its timeout, judged at
    /// `now`) and the cached guild's owner and roles. Unlike
    /// [`preflight_member`](Self::preflight_member), it holds timeouts to
    /// the role hierarchy too and refuses an action on the bot itself.
    ///
    /// # Errors
    ///
    /// The [`UnknownReason`] when the answer cannot be trusted:
    /// [`GuildNotReady`](UnknownReason::GuildNotReady) when the guild's
    /// data is not cached (or not current),
    /// [`MemberMissing`](UnknownReason::MemberMissing) when the bot's own
    /// membership is not, [`RolesMissing`](UnknownReason::RolesMissing)
    /// when the guild's roles are not. A role of the bot that the guild
    /// does not have was deleted and is skipped.
    pub fn moderation_by_bot(
        &self,
        guild: GuildId,
        target: &MemberView<'_>,
        action: ModerationAction,
        now: impl Into<Wall>,
    ) -> Result<Option<ModerationBlock>, UnknownReason> {
        let now = now.into();
        let cache = self.structured(guild)?;
        let bot = self
            .current_user_id()
            .and_then(|user| cache.member(user))
            .ok_or(UnknownReason::MemberMissing)?;
        check_moderation(&*cache.structure(), &bot.view(), target, action, now)
    }

    /// Whether member `actor` may do `action` to `target` in `guild`, by
    /// the rules of [`check_moderation`], with the cached guild's owner
    /// and roles: for checking the moderator who used a command, whose
    /// roles (and timeout, judged at `now`) come with the interaction.
    ///
    /// # Errors
    ///
    /// The [`UnknownReason`] when the answer cannot be trusted:
    /// [`GuildNotReady`](UnknownReason::GuildNotReady) when the guild's
    /// data is not cached (or not current),
    /// [`RolesMissing`](UnknownReason::RolesMissing) when the guild's roles
    /// are not. A role of the actor that the guild does not have was
    /// deleted and is skipped.
    pub fn moderation_by(
        &self,
        guild: GuildId,
        actor: &MemberView<'_>,
        target: &MemberView<'_>,
        action: ModerationAction,
        now: impl Into<Wall>,
    ) -> Result<Option<ModerationBlock>, UnknownReason> {
        let now = now.into();
        let cache = self.structured(guild)?;
        check_moderation(&*cache.structure(), actor, target, action, now)
    }

    /// Guild `guild` if the cache has its structure.
    pub(crate) fn structured(
        &self,
        guild: GuildId,
    ) -> Result<std::sync::Arc<GuildCache>, UnknownReason> {
        self.guild(guild)
            .filter(|cache| cache.state().has_structure())
            .ok_or(UnknownReason::GuildNotReady)
    }

    /// Runs `check` with the guild, a view of it that knows `channel` and
    /// the bot's membership; `Unknown` when any of them is missing.
    fn with_bot(
        &self,
        guild: GuildId,
        channel: ChannelId,
        check: impl FnOnce(
            &GuildCache,
            &crate::guild::PermissionView<'_>,
            &crate::member::CachedMember,
        ) -> Preflight,
    ) -> Preflight {
        let Some(cache) = self
            .guild(guild)
            .filter(|cache| cache.state().has_structure())
        else {
            return Preflight::Unknown(UnknownReason::GuildNotReady);
        };
        let current_user = self.current_user_id();
        let Some(bot) = current_user.and_then(|user| cache.member(user)) else {
            return Preflight::Unknown(UnknownReason::MemberMissing);
        };
        cache
            .with_view(channel, current_user, |view| check(&cache, view, &bot))
            .unwrap_or(Preflight::Unknown(UnknownReason::GuildNotReady))
    }
}

#[cfg(test)]
mod tests;
