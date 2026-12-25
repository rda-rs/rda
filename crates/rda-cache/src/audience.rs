//! Who sees a channel: what a role may do in it, and whether everyone who
//! sees one channel sees another.

use rda_model::channel::{ChannelPermissionOverwrite, ChannelType, PermissionOverwriteType};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::permissions::{ChannelPermissions, MemberView, Permissions, UnknownReason};

use crate::Cache;
use crate::guild::{CachedChannel, GuildCache, GuildStructure};

/// What one role does for a channel's visibility, as bits, so the roles of a
/// member are the bits of each put together.
type Effect = u8;
/// The role has `VIEW_CHANNEL` itself.
const VIEW: Effect = 1;
/// The overwrites of the first channel show it, or hide it, for the role.
const SHOWS_FROM: Effect = 2;
const HIDES_FROM: Effect = 4;
/// The same for the second channel.
const SHOWS_TO: Effect = 8;
const HIDES_TO: Effect = 16;

/// The user of a member who is nobody: an ID that Discord cannot give anyone
/// for centuries.
const NOBODY: UserId = match UserId::new(u64::MAX - 1) {
    Some(id) => id,
    None => panic!("the ID is not zero"),
};

/// Whether a channel is visible: `base` without role overwrites, unless one
/// of the roles' overwrites shows it (which wins) or hides it.
fn visible(roles: Effect, base: bool, shows: Effect, hides: Effect) -> bool {
    roles & shows != 0 || (base && roles & hides == 0)
}

/// A channel whose permissions are known. For a thread this is its parent.
struct Place<'a> {
    overwrites: &'a [ChannelPermissionOverwrite],
    age_restricted: bool,
    private_thread: bool,
}

impl<'a> Place<'a> {
    fn find(
        cache: &GuildCache,
        structure: &'a GuildStructure,
        channel: ChannelId,
    ) -> Result<Self, UnknownReason> {
        let mut private_thread = false;
        let mut found = structure.channel(channel);
        if found.is_none() {
            let thread = cache.thread(channel).ok_or(UnknownReason::ChannelMissing)?;
            private_thread = thread.kind == ChannelType::PrivateThread;
            let parent = thread.parent_id.and_then(|id| structure.channel(id));
            found = Some(parent.ok_or(UnknownReason::ParentMissing)?);
        }
        match found {
            Some(CachedChannel::Visible(channel)) => Ok(Self {
                overwrites: channel.permission_overwrites.as_deref().unwrap_or_default(),
                age_restricted: channel.nsfw == Some(true),
                private_thread,
            }),
            _ => Err(UnknownReason::Obfuscated),
        }
    }

    /// What the overwrite of `role` does: `shows`, `hides` or nothing. An
    /// overwrite that does both shows the channel.
    fn effect(&self, role: RoleId, shows: Effect, hides: Effect) -> Effect {
        let overwrite = self.overwrites.iter().find(|overwrite| {
            overwrite.kind == PermissionOverwriteType::Role && overwrite.id.get() == role.get()
        });
        match overwrite {
            Some(overwrite) if overwrite.allow.contains(Permissions::VIEW_CHANNEL) => shows,
            Some(overwrite) if overwrite.deny.contains(Permissions::VIEW_CHANNEL) => hides,
            _ => 0,
        }
    }

    /// Members with an overwrite of their own, and whether it shows them the
    /// channel.
    fn members(&self) -> impl Iterator<Item = (UserId, bool)> {
        self.overwrites.iter().filter_map(|overwrite| {
            if overwrite.kind != PermissionOverwriteType::Member {
                return None;
            }
            let shows = overwrite.allow.contains(Permissions::VIEW_CHANNEL);
            let hides = overwrite.deny.contains(Permissions::VIEW_CHANNEL);
            (shows || hides).then_some((overwrite.id.cast(), shows))
        })
    }
}

impl Cache {
    /// What someone who has only `role` may do in channel or thread
    /// `channel` of `guild`; with the guild's ID as the role, what everyone
    /// may do there.
    ///
    /// It counts the server's `@everyone` role and the channel's overwrites,
    /// but nothing that needs a member, so a private thread is not known.
    /// To compare who sees two channels, use [`said_in`](Self::said_in):
    /// several roles together can do what none of them can alone.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::Cache;
    /// use rda_model::id::{ChannelId, GuildId};
    /// use rda_model::permissions::Permissions;
    ///
    /// /// Whether every member can see `channel`; no while that is not known.
    /// fn is_public(cache: &Cache, guild: GuildId, channel: ChannelId) -> bool {
    ///     cache
    ///         .role_permissions_in(guild, guild.cast(), channel)
    ///         .contains(Permissions::VIEW_CHANNEL)
    ///         == Some(true)
    /// }
    /// # let _ = is_public;
    /// ```
    pub fn role_permissions_in(
        &self,
        guild: GuildId,
        role: RoleId,
        channel: ChannelId,
    ) -> ChannelPermissions {
        let Some(cache) = self.guild(guild) else {
            return ChannelPermissions::Unknown(UnknownReason::GuildNotReady);
        };
        let roles = [role];
        // No member, so no timeout that the time could end.
        let now = rda_base::time::Wall::from_unix_millis(0);
        cache.permissions_in(&MemberView::new(NOBODY, &roles), channel, now, None)
    }

    /// What was said in the channel or thread `from` of `guild`, to ask with
    /// [`may_show_in`](SaidIn::may_show_in) whether the bot may copy it into
    /// another channel, such as a starboard, a log or a quote.
    ///
    /// Nothing is looked up before that.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::Cache;
    /// use rda_model::id::{ChannelId, GuildId};
    ///
    /// fn may_quote(cache: &Cache, guild: GuildId, from: ChannelId, to: ChannelId) -> bool {
    ///     cache.said_in(guild, from).may_show_in(to).unwrap_or(false)
    /// }
    /// # let _ = may_quote;
    /// ```
    pub const fn said_in(&self, guild: GuildId, from: ChannelId) -> SaidIn<'_> {
        SaidIn {
            cache: self,
            guild,
            from,
        }
    }
}

/// What was said in one channel, from [`Cache::said_in`].
#[derive(Clone, Copy, Debug)]
#[must_use = "ask it with `may_show_in`"]
pub struct SaidIn<'a> {
    cache: &'a Cache,
    guild: GuildId,
    from: ChannelId,
}

impl SaidIn<'_> {
    /// Whether it may be shown in `to`, a channel or thread of the same
    /// guild: whether everyone who can see `to` can see the channel it was
    /// said in as well.
    ///
    /// Every combination of the server's roles counts, whether or not a
    /// member has it, as do the overwrites for single members (a member who
    /// is not cached counts as one who may not). What was said in a private
    /// thread, or in an age-restricted channel unless `to` is one too, may
    /// not be shown. The bot itself, the owner and administrators see every
    /// channel and do not count.
    ///
    /// # Errors
    ///
    /// The [`UnknownReason`] when the guild or a channel is not cached or
    /// hidden from the bot. Treat it as a no.
    pub fn may_show_in(&self, to: ChannelId) -> Result<bool, UnknownReason> {
        let from = self.from;
        let cache = self.cache.structured(self.guild)?;
        let structure = cache.structure();
        let (source, target) = (
            Place::find(&cache, &structure, from)?,
            Place::find(&cache, &structure, to)?,
        );
        if from == to {
            return Ok(true);
        }
        if source.private_thread || (source.age_restricted && !target.age_restricted) {
            return Ok(false);
        }
        let everyone = structure
            .everyone_role()
            .ok_or(UnknownReason::RolesMissing)?;
        let effect = |role: RoleId| {
            source.effect(role, SHOWS_FROM, HIDES_FROM) | target.effect(role, SHOWS_TO, HIDES_TO)
        };
        let of_everyone = effect(everyone.id);
        let everyone_views = everyone.permissions.contains(Permissions::VIEW_CHANNEL);
        // Whether someone whose roles together have `roles` sees each channel.
        // discord: developers/topics/permissions.mdx, "Permission Overwrites":
        // @everyone's overwrite first, then those of all roles, of which one
        // that allows wins.
        let sees = |roles: Effect| {
            let base = everyone_views || roles & VIEW != 0;
            let after = |shows, hides| visible(of_everyone, base, shows, hides);
            (
                visible(roles, after(SHOWS_FROM, HIDES_FROM), SHOWS_FROM, HIDES_FROM),
                visible(roles, after(SHOWS_TO, HIDES_TO), SHOWS_TO, HIDES_TO),
            )
        };

        // The different effects that roles have, at most 32, and from them
        // every combination. Administrators see both channels anyway.
        let mut combinations = [false; 32];
        combinations[0] = true;
        let is_admin = |permissions: Permissions| permissions.contains(Permissions::ADMINISTRATOR);
        if is_admin(everyone.permissions) {
            return Ok(true);
        }
        for role in structure.roles() {
            if role.id == everyone.id || is_admin(role.permissions) {
                continue;
            }
            let mut effect = effect(role.id);
            if role.permissions.contains(Permissions::VIEW_CHANNEL) {
                effect |= VIEW;
            }
            if combinations[usize::from(effect)] {
                continue;
            }
            for had in 0..32_u8 {
                if combinations[usize::from(had)] {
                    combinations[usize::from(had | effect)] = true;
                }
            }
        }
        let hidden_from_some = (0..32_u8)
            .filter(|roles| combinations[usize::from(*roles)])
            .any(|roles| sees(roles) == (false, true));
        if hidden_from_some {
            return Ok(false);
        }

        // Members with overwrites of their own, which win over their roles.
        let mut members: Vec<UserId> = Vec::new();
        members.extend(
            source
                .members()
                .filter(|(_, shows)| !shows)
                .map(|(id, _)| id),
        );
        members.extend(
            target
                .members()
                .filter(|(_, shows)| *shows)
                .map(|(id, _)| id),
        );
        let own = |place: &Place<'_>, user| {
            place
                .members()
                .find(|(id, _)| *id == user)
                .map(|(_, shows)| shows)
        };
        let bot = self.cache.current_user_id();
        Ok(members.into_iter().all(|user| {
            if Some(user) == bot || Some(user) == structure.owner_id() {
                return true;
            }
            let member = cache.member(user);
            let roles = member.as_ref().map(|member| {
                let roles = member.roles.iter().filter_map(|id| structure.role(*id));
                roles.fold((0, false), |(effects, admin), role| {
                    let view = role.permissions.contains(Permissions::VIEW_CHANNEL);
                    let effects = effects | effect(role.id) | if view { VIEW } else { 0 };
                    (effects, admin || is_admin(role.permissions))
                })
            });
            if roles.is_some_and(|(_, admin)| admin) {
                return true;
            }
            let by_roles = roles.map(|(effects, _)| sees(effects));
            let sees_from = own(&source, user).or(by_roles.map(|(from, _)| from));
            let sees_to = own(&target, user).or(by_roles.map(|(_, to)| to));
            sees_from.unwrap_or(false) || !sees_to.unwrap_or(true)
        }))
    }
}
