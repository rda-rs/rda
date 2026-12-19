//! Lookups by name and across guilds: [`Cache::channel`],
//! [`Cache::guild_ids`], [`Cache::mutual_guilds`],
//! [`GuildStructure::channel_named`], [`GuildStructure::emoji_named`],
//! [`GuildStructure::display_color`] and [`GuildCache::member_named`].

use std::sync::Arc;

use rda_model::color::Color;
use rda_model::guild::Emoji;
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};

use crate::Cache;
use crate::guild::{CachedChannel, GuildCache, GuildStructure};
use crate::member::CachedMember;

impl Cache {
    /// Guild channel `id` (visible or obfuscated), found in whichever
    /// cached guild has it: [`guild_of_channel`](Self::guild_of_channel),
    /// then [`GuildStructure::channel`], in one step.
    ///
    /// Threads are not channels here; find their guild with
    /// [`guild_of_channel`](Self::guild_of_channel) and read them with
    /// [`GuildCache::thread`]. DM channels are not in a guild either. A
    /// guild ID you already have is the faster route:
    /// `cache.guild(guild)?.structure().channel(id)`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::Cache;
    /// use rda_model::id::ChannelId;
    ///
    /// fn channel_name(cache: &Cache, id: ChannelId) -> Option<String> {
    ///     let channel = cache.channel(id)?;
    ///     Some(channel.visible()?.name.to_string())
    /// }
    /// # let _ = channel_name;
    /// ```
    pub fn channel(&self, id: ChannelId) -> Option<CachedChannel> {
        let guild = self.guild(self.guild_of_channel(id)?)?;
        guild.structure().channel(id).cloned()
    }

    /// The IDs of every guild the cache knows, in any state, in no
    /// particular order. [`guild_count`](Self::guild_count) counts them
    /// without collecting.
    pub fn guild_ids(&self) -> Vec<GuildId> {
        self.guilds.pin().keys().copied().collect()
    }

    /// The guilds in which `user` is a cached member, in no particular
    /// order: the servers the bot shares with them, as far as the cache
    /// knows.
    ///
    /// Only members the [`MemberPolicy`](crate::MemberPolicy) keeps count.
    /// With the default policy only the bot's own memberships are cached,
    /// so for anyone else this is empty; with members cached as they are
    /// seen, it misses servers where the user has not shown up yet.
    /// A complete answer needs all members of every guild cached, which
    /// takes the `GUILD_MEMBERS` intent and a policy that keeps everyone.
    /// An empty result therefore never proves the bot shares no server
    /// with the user.
    pub fn mutual_guilds(&self, user: UserId) -> Vec<GuildId> {
        self.guilds
            .pin()
            .iter()
            .filter(|(_, guild)| guild.members.read().contains_key(&user))
            .map(|(id, _)| *id)
            .collect()
    }
}

impl GuildStructure {
    /// The channel named exactly `name` (case-sensitive, without a
    /// leading `#`), if the guild has one the bot can see. Channel names
    /// are not unique; when several match, the one listed first wins (the
    /// lowest position, then the lowest ID). Categories and voice channels
    /// count too; threads do not (they are not part of the structure).
    ///
    /// Prefer channel IDs in configuration: an admin can rename a channel
    /// at any time.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildStructure;
    /// use rda_model::id::ChannelId;
    ///
    /// fn rules_channel(guild: &GuildStructure) -> Option<ChannelId> {
    ///     guild.channel_named("rules").map(|channel| channel.id())
    /// }
    /// # let _ = rules_channel;
    /// ```
    pub fn channel_named(&self, name: &str) -> Option<&CachedChannel> {
        self.channels
            .values()
            .filter(|channel| {
                channel
                    .visible()
                    .is_some_and(|data| data.name.as_ref() == name)
            })
            .min_by_key(|channel| (channel.position(), channel.id()))
    }

    /// The custom emoji named exactly `name` (case-sensitive, without
    /// colons), if the guild has one. When several share the name, the
    /// oldest (lowest ID) wins.
    pub fn emoji_named(&self, name: &str) -> Option<&Arc<Emoji>> {
        self.emojis
            .values()
            .filter(|emoji| emoji.name.as_ref() == name)
            .min_by_key(|emoji| emoji.id)
    }

    /// The color a member with `roles` is shown in: the primary color of
    /// their highest role that has one. Roles without a color (`0`) are
    /// skipped, so a member whose roles have none is shown in the default
    /// color, `None` here.
    ///
    /// Roles are ordered as in [`highest_role`](Self::highest_role); IDs
    /// the cache does not know are skipped. For a gradient or holographic
    /// role this is its primary color only.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildStructure;
    /// use rda_model::color::Color;
    /// use rda_model::id::RoleId;
    ///
    /// fn embed_color(guild: &GuildStructure, roles: &[RoleId]) -> Color {
    ///     guild.display_color(roles).unwrap_or(Color::BLURPLE)
    /// }
    /// # let _ = embed_color;
    /// ```
    // discord: developers/topics/permissions.mdx, "Role Object": roles
    // without colors (`colors.primary_color == 0`) do not count towards
    // the final computed color in the user list.
    pub fn display_color(&self, roles: &[RoleId]) -> Option<Color> {
        roles
            .iter()
            .filter_map(|id| self.roles.get(id))
            .filter(|role| role.colors.primary_color != 0)
            .max_by_key(|role| self.rank(role))
            .and_then(|role| u32::try_from(role.colors.primary_color).ok())
            .map(Color::new)
    }
}

impl GuildCache {
    /// The cached member called `name`, compared exactly
    /// (case-sensitive). Looked up in this order, the first kind with a
    /// match winning:
    ///
    /// 1. the username, which is unique on Discord,
    /// 2. the server nickname,
    /// 3. the global display name.
    ///
    /// Within a kind, the member with the lowest user ID wins. Only
    /// cached members are searched: with the default
    /// [`MemberPolicy`](crate::MemberPolicy), only the bot. Names are
    /// chosen by users and change; prefer IDs and mentions for anything
    /// lasting.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::GuildCache;
    /// use rda_model::id::UserId;
    ///
    /// fn find(guild: &GuildCache, name: &str) -> Option<UserId> {
    ///     guild.member_named(name).map(|member| member.user_id)
    /// }
    /// # let _ = find;
    /// ```
    pub fn member_named(&self, name: &str) -> Option<Arc<CachedMember>> {
        let members = self.members.read();
        let by = |matches: &dyn Fn(&CachedMember) -> bool| {
            members
                .values()
                .filter(|member| matches(member))
                .min_by_key(|member| member.user_id)
                .cloned()
        };
        by(&|member| member.user().username.as_ref() == name)
            .or_else(|| by(&|member| member.nick.as_deref() == Some(name)))
            .or_else(|| by(&|member| member.user().global_name.as_deref() == Some(name)))
    }
}

#[cfg(test)]
mod tests;
