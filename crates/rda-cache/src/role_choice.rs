//! Whether a role may be handed out, by the bot or by a member.

use std::fmt;

use rda_base::time::Wall;
use rda_model::guild::{Guild, GuildRole};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::permissions::{
    ChannelView, GuildView, MemberView, Permissions, UnknownReason, guild_permissions,
};

use crate::Cache;
use crate::guild::GuildStructure;

/// Why the bot or a member may not give a role to someone, from
/// [`Cache::role_block_for_bot`] and [`Cache::role_block_for`]: the first
/// rule that stands in the way. For a guild that is not in the cache, such
/// as one fetched from Discord, use [`in_guild_for_bot`](Self::in_guild_for_bot)
/// and [`in_guild_for`](Self::in_guild_for).
///
/// Its `Display` output is a short English sentence that does not say who
/// would give the role; match on the variants to word a message of your
/// own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RoleBlock {
    /// The server has no such role (any more).
    Unknown,
    /// Nobody can give this role: `@everyone`, which every member has, or
    /// a role that Discord or an app manages, such as the one of server
    /// boosters or a bot's own.
    Managed,
    /// The `MANAGE_ROLES` permission is missing.
    MissingPermission,
    /// The role is not below their highest role.
    RoleHierarchy,
    /// The role has these permissions, which the member does not have.
    /// Whoever may only choose a role for the bot to give could otherwise
    /// give themselves more than they were given. Discord does not hold
    /// bots to this rule.
    GrantsMore(Permissions),
}

impl RoleBlock {
    /// Whether the bot, as the member `bot` of `guild`, can give `role` to
    /// members: as [`Cache::role_block_for_bot`], from a guild you have.
    ///
    /// # Errors
    ///
    /// The [`UnknownReason`] when `guild` lacks its `@everyone` role.
    pub fn in_guild_for_bot(
        guild: &Guild,
        bot: &MemberView<'_>,
        role: RoleId,
        now: impl Into<Wall>,
    ) -> Result<Option<Self>, UnknownReason> {
        let now = now.into();
        role_block(&Whole(guild), bot, role, now, false)
    }

    /// Whether `member` of `guild` could give `role` to others themselves:
    /// as [`Cache::role_block_for`], from a guild you have.
    ///
    /// # Errors
    ///
    /// The [`UnknownReason`] when `guild` lacks its `@everyone` role.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_base::time::Wall;
    /// use rda_cache::RoleBlock;
    /// use rda_model::guild::Guild;
    /// use rda_model::id::RoleId;
    /// use rda_model::permissions::MemberView;
    ///
    /// /// Whether `member` could give `role`; no while that is not known.
    /// fn may_give(guild: &Guild, member: &MemberView<'_>, role: RoleId, now: Wall) -> bool {
    ///     RoleBlock::in_guild_for(guild, member, role, now) == Ok(None)
    /// }
    /// # let _ = may_give;
    /// ```
    pub fn in_guild_for(
        guild: &Guild,
        member: &MemberView<'_>,
        role: RoleId,
        now: impl Into<Wall>,
    ) -> Result<Option<Self>, UnknownReason> {
        let now = now.into();
        role_block(&Whole(guild), member, role, now, true)
    }
}

impl fmt::Display for RoleBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => f.write_str("the role does not exist"),
            Self::Managed => f.write_str("the role is managed by Discord or an app"),
            Self::MissingPermission => f.write_str("the Manage Roles permission is missing"),
            Self::RoleHierarchy => f.write_str("the role is not below their highest role"),
            Self::GrantsMore(more) => {
                write!(f, "the role has permissions they lack: {}", more.names())
            }
        }
    }
}

impl std::error::Error for RoleBlock {}

impl Cache {
    /// What the roles of `member` allow in the whole guild `guild`, without
    /// the exceptions that channels make (see
    /// [`permissions_in`](Self::permissions_in) for those). The owner and
    /// administrators have every permission; a timeout, judged at `now`,
    /// leaves almost none.
    ///
    /// # Errors
    ///
    /// The [`UnknownReason`] when the guild's roles are not cached (or not
    /// current).
    pub fn permissions(
        &self,
        guild: GuildId,
        member: &MemberView<'_>,
        now: impl Into<Wall>,
    ) -> Result<Permissions, UnknownReason> {
        guild_permissions(&*self.structured(guild)?.structure(), member, now.into())
    }

    /// What the bot may do in the whole guild `guild`: as
    /// [`permissions`](Self::permissions) for its own membership.
    ///
    /// # Errors
    ///
    /// The [`UnknownReason`] when the guild's roles or the bot's membership
    /// are not cached (or not current).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::Cache;
    /// use rda_model::id::GuildId;
    /// use rda_model::permissions::Permissions;
    /// use rda_model::timestamp::Timestamp;
    ///
    /// /// Whether the bot can read the audit log; no while that is not known.
    /// fn reads_audit_log(cache: &Cache, guild: GuildId, now: Timestamp) -> bool {
    ///     cache
    ///         .bot_permissions(guild, now)
    ///         .is_ok_and(|may| may.contains(Permissions::VIEW_AUDIT_LOG))
    /// }
    /// # let _ = reads_audit_log;
    /// ```
    pub fn bot_permissions(
        &self,
        guild: GuildId,
        now: impl Into<Wall>,
    ) -> Result<Permissions, UnknownReason> {
        let cache = self.structured(guild)?;
        let bot = self.current_user_id().and_then(|user| cache.member(user));
        let bot = bot.ok_or(UnknownReason::MemberMissing)?;
        guild_permissions(&*cache.structure(), &bot.view(), now.into())
    }

    /// Whether the bot can give `role` of `guild` to members: `Ok(None)` if
    /// nothing stands in the way, otherwise the first [`RoleBlock`]. Never
    /// [`GrantsMore`](RoleBlock::GrantsMore).
    ///
    /// # Errors
    ///
    /// The [`UnknownReason`] when the guild's roles or the bot's membership
    /// are not cached (or not current).
    pub fn role_block_for_bot(
        &self,
        guild: GuildId,
        role: RoleId,
        now: impl Into<Wall>,
    ) -> Result<Option<RoleBlock>, UnknownReason> {
        let cache = self.structured(guild)?;
        let bot = self.current_user_id().and_then(|user| cache.member(user));
        let bot = bot.ok_or(UnknownReason::MemberMissing)?;
        role_block(&*cache.structure(), &bot.view(), role, now.into(), false)
    }

    /// Whether `member` could give `role` of `guild` to others themselves:
    /// `Ok(None)` if nothing stands in the way, otherwise the first
    /// [`RoleBlock`].
    ///
    /// Ask it whenever someone chooses a role that the bot will give, for a
    /// role menu, new members or a level. Discord checks only the bot then,
    /// so without this someone who may change the bot's settings could give
    /// themselves any role below the bot's.
    ///
    /// # Errors
    ///
    /// The [`UnknownReason`] when the guild's roles are not cached (or not
    /// current).
    pub fn role_block_for(
        &self,
        guild: GuildId,
        member: &MemberView<'_>,
        role: RoleId,
        now: impl Into<Wall>,
    ) -> Result<Option<RoleBlock>, UnknownReason> {
        role_block(
            &*self.structured(guild)?.structure(),
            member,
            role,
            now.into(),
            true,
        )
    }
}

/// A guild whose roles can be looked up as Discord sent them.
trait Roles: GuildView {
    fn find(&self, role: RoleId) -> Option<&GuildRole>;
}

impl Roles for GuildStructure {
    fn find(&self, role: RoleId) -> Option<&GuildRole> {
        self.role(role).map(|role| &**role)
    }
}

/// A guild that did not come from the cache.
struct Whole<'a>(&'a Guild);

impl GuildView for Whole<'_> {
    fn id(&self) -> GuildId {
        self.0.id
    }

    fn owner_id(&self) -> Option<UserId> {
        Some(self.0.owner_id)
    }

    fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
        Some(self.find(role)?.permissions)
    }

    fn channel(&self, _: ChannelId) -> Option<ChannelView<'_>> {
        None
    }
}

impl Roles for Whole<'_> {
    fn find(&self, role: RoleId) -> Option<&GuildRole> {
        self.0.roles.iter().find(|known| known.id == role)
    }
}

// discord: developers/topics/permissions.mdx, "Permission Hierarchy" (a
// member manages only roles below their highest one, and a person grants
// only permissions they have); developers/topics/permissions.mdx, "Role
// Object" (`managed`: by an integration).
fn role_block(
    guild: &impl Roles,
    member: &MemberView<'_>,
    role: RoleId,
    now: Wall,
    person: bool,
) -> Result<Option<RoleBlock>, UnknownReason> {
    let has = guild_permissions(guild, member, now)?;
    let Some(found) = guild.find(role) else {
        return Ok(Some(RoleBlock::Unknown));
    };
    // Of two roles at one position the one with the lower ID is higher.
    let rank = |role: &GuildRole| (role.position, std::cmp::Reverse(role.id));
    let highest = || {
        let theirs = member.roles.iter().filter_map(|role| guild.find(*role));
        theirs.map(rank).max()
    };
    let block = if found.managed || role == guild.id().everyone_role() {
        RoleBlock::Managed
    } else if !has.contains(Permissions::MANAGE_ROLES) {
        RoleBlock::MissingPermission
    } else if guild.owner_id() == Some(member.user_id) {
        return Ok(None);
    } else if highest() <= Some(rank(found)) {
        RoleBlock::RoleHierarchy
    // An administrator has every permission, also one Discord added after
    // this version was made, which `has` cannot name.
    } else if person
        && !has.contains(Permissions::ADMINISTRATOR)
        && !has.contains(found.permissions)
    {
        RoleBlock::GrantsMore(found.permissions - has)
    } else {
        return Ok(None);
    };
    Ok(Some(block))
}
