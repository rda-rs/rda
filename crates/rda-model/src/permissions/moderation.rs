//! Whether a member may kick, ban, time out or manage another member.
//!
//! [`check_moderation`] answers the question command code asks before a
//! moderation action: "can this actor do this to that member?", where the
//! actor is the bot or the moderator who used the command. On a refusal
//! it names the first rule that stands in the way as a
//! [`ModerationBlock`], so the command can tell the user why.
//!
//! Unlike a [preflight](super::preflight), which only avoids requests that
//! are certain to fail, these predicates also answer for a human actor
//! (Discord does not check a moderator's hierarchy for the bot, so a
//! command has to). Both apply the role hierarchy to timeouts as well.
//!
//! # Rules
//!
//! In this order, the first that applies decides:
//!
//! 1. Nobody acts on themselves: [`TargetIsSelf`](ModerationBlock::TargetIsSelf).
//! 2. Nobody acts on the guild owner: [`TargetIsOwner`](ModerationBlock::TargetIsOwner).
//! 3. The actor needs the action's permission guild-wide
//!    ([`ModerationAction::required`]); `ADMINISTRATOR` and owning the
//!    guild grant every permission. A timed out actor keeps almost none:
//!    [`MissingPermission`](ModerationBlock::MissingPermission).
//! 4. A member with `ADMINISTRATOR` cannot be timed out, whoever acts:
//!    [`TargetIsAdministrator`](ModerationBlock::TargetIsAdministrator).
//! 5. Unless the actor owns the guild, the target's highest role must be
//!    strictly below the actor's highest role:
//!    [`RoleHierarchy`](ModerationBlock::RoleHierarchy). Roles are ordered
//!    by position, the greatest first; among roles with the same position
//!    the one with the lower ID ranks higher; `@everyone` ranks lowest and
//!    is the highest role of a member without roles. Two members whose
//!    highest role is the same role do not outrank each other.
//!    `ADMINISTRATOR` does not lift anyone above the hierarchy.
//!
//! # Examples
//!
//! ```
//! use rda_base::time::Wall;
//! use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
//! use rda_model::permissions::moderation::{ModerationAction, ModerationBlock, check_moderation};
//! use rda_model::permissions::{ChannelView, GuildView, MemberView, Permissions, RoleView};
//!
//! /// A guild with @everyone (1), "Mod" (10, position 1, Ban Members) and
//! /// "Senior" (11, position 2).
//! struct Guild;
//!
//! impl GuildView for Guild {
//!     fn id(&self) -> GuildId {
//!         GuildId::new(1).unwrap()
//!     }
//!     fn owner_id(&self) -> Option<UserId> {
//!         UserId::new(99)
//!     }
//!     fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
//!         match role.get() {
//!             1 | 11 => Some(Permissions::empty()),
//!             10 => Some(Permissions::BAN_MEMBERS),
//!             _ => None,
//!         }
//!     }
//!     fn channel(&self, _: ChannelId) -> Option<ChannelView<'_>> {
//!         None
//!     }
//!     fn role(&self, role: RoleId) -> Option<RoleView<'_>> {
//!         match role.get() {
//!             1 => Some(RoleView::new(role, 0, "@everyone")),
//!             10 => Some(RoleView::new(role, 1, "Mod")),
//!             11 => Some(RoleView::new(role, 2, "Senior")),
//!             _ => None,
//!         }
//!     }
//! }
//!
//! let moderator_roles = [RoleId::new(10).unwrap()];
//! let moderator = MemberView::new(UserId::new(5).unwrap(), &moderator_roles);
//! let target_roles = [RoleId::new(11).unwrap()];
//! let target = MemberView::new(UserId::new(6).unwrap(), &target_roles);
//!
//! let block = check_moderation(
//!     &Guild,
//!     &moderator,
//!     &target,
//!     ModerationAction::Ban,
//!     Wall::from_unix_millis(0),
//! )
//! .expect("every role is known");
//! assert!(matches!(block, Some(ModerationBlock::RoleHierarchy { .. })));
//! assert_eq!(
//!     block.unwrap().to_string(),
//!     "the target member's highest role 'Senior' is above the acting member's highest role 'Mod'"
//! );
//! ```

use std::fmt;

use rda_base::time::Wall;

use super::preflight::{RoleName, highest_role, outranks, write_names};
use super::{GuildView, MemberView, Permissions, UnknownReason, guild_permissions};

/// What a moderator (or the bot) wants to do to a member.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ModerationAction {
    /// Kicking the member from the guild (`KICK_MEMBERS`).
    Kick,
    /// Banning the member (`BAN_MEMBERS`).
    Ban,
    /// Timing the member out, or ending their timeout
    /// (`MODERATE_MEMBERS`, shown as "Timeout Members" in the client).
    /// Members with `ADMINISTRATOR` cannot be timed out.
    Timeout,
    /// Managing the member in general: changing their nickname or roles.
    /// Only the owner and role hierarchy rules apply; check the
    /// permission of the concrete change (`MANAGE_NICKNAMES`,
    /// `MANAGE_ROLES` and the roles given) separately.
    Manage,
}

impl ModerationAction {
    /// The guild-wide permission the actor needs; empty for
    /// [`Manage`](Self::Manage).
    pub const fn required(self) -> Permissions {
        // discord: developers/resources/guild.mdx, "Remove Guild Member"
        // (KICK_MEMBERS), "Create Guild Ban" (BAN_MEMBERS), "Modify Guild
        // Member" (communication_disabled_until: MODERATE_MEMBERS)
        match self {
            Self::Kick => Permissions::KICK_MEMBERS,
            Self::Ban => Permissions::BAN_MEMBERS,
            Self::Timeout => Permissions::MODERATE_MEMBERS,
            Self::Manage => Permissions::empty(),
        }
    }
}

/// Why an actor may not do a [`ModerationAction`] to a member: the first
/// rule of the [module docs](self) that stands in the way.
///
/// Its `Display` output is a short English sentence that does not say
/// who the actor is ("the acting member" means the bot or the
/// moderator); match on the variants to word a message of your own, such
/// as "You can't ban the server owner." or "My highest role is below
/// theirs."
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ModerationBlock {
    /// The actor and the target are the same member.
    TargetIsSelf,
    /// The target owns the guild; nobody can kick, ban, time out or
    /// manage them.
    TargetIsOwner,
    /// The actor lacks these guild-wide permissions (all of them, or for a
    /// timed out actor, the ones the timeout took away).
    MissingPermission(Permissions),
    /// The target has `ADMINISTRATOR` and so cannot be timed out.
    TargetIsAdministrator,
    /// The target's highest role is not below the actor's highest role.
    /// When both are the same role, `target_role` and `actor_role` are
    /// equal.
    #[non_exhaustive]
    RoleHierarchy {
        /// The target's highest role.
        target_role: RoleName,
        /// The actor's highest role.
        actor_role: RoleName,
    },
}

impl fmt::Display for ModerationBlock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TargetIsSelf => f.write_str("the target member is the acting member"),
            Self::TargetIsOwner => f.write_str("the target member owns the server"),
            Self::MissingPermission(missing) => {
                f.write_str("the acting member is missing ")?;
                write_names(f, *missing)
            }
            Self::TargetIsAdministrator => {
                f.write_str("the target member has Administrator and cannot be timed out")
            }
            Self::RoleHierarchy {
                target_role,
                actor_role,
            } if target_role.id == actor_role.id => write!(
                f,
                "the target member's highest role '{}' is also the acting member's highest role",
                target_role.name
            ),
            Self::RoleHierarchy {
                target_role,
                actor_role,
            } => write!(
                f,
                "the target member's highest role '{}' is above the acting member's highest role '{}'",
                target_role.name, actor_role.name
            ),
        }
    }
}

/// Whether `actor` may do `action` to `target` in `guild`: `Ok(None)` if
/// no rule of the [module docs](self) stands in the way, `Ok(Some(block))`
/// with the first one that does.
///
/// `now` is the current wall time: a timed out actor keeps almost no
/// permissions until the timeout ends. The target's timeout does not
/// matter.
///
/// `Ok(None)` does not promise that Discord accepts the request: it can
/// still refuse for reasons the guild data does not show (for example
/// the guild's moderation 2FA requirement).
///
/// # Errors
///
/// [`UnknownReason::RolesMissing`] when the guild's `@everyone` role or
/// one of the actor's roles is not known, so the answer could be wrong.
/// Unknown roles of the target (usually deleted roles still listed on the
/// member) are skipped, and so are the actor's when the view has all roles
/// of the guild ([`GuildView::has_all_roles`]).
pub fn check_moderation(
    guild: &impl GuildView,
    actor: &MemberView<'_>,
    target: &MemberView<'_>,
    action: ModerationAction,
    now: impl Into<Wall>,
) -> Result<Option<ModerationBlock>, UnknownReason> {
    let now = now.into();
    if actor.user_id == target.user_id {
        return Ok(Some(ModerationBlock::TargetIsSelf));
    }
    // discord: developers/topics/permissions.mdx, "Permission Hierarchy"
    // (the owner stands above every role) and pseudocode of
    // "compute_base_permissions" (the owner has every permission)
    let owner = guild.owner_id();
    if owner == Some(target.user_id) {
        return Ok(Some(ModerationBlock::TargetIsOwner));
    }
    let missing = action.required() - guild_permissions(guild, actor, now)?;
    if !missing.is_empty() {
        return Ok(Some(ModerationBlock::MissingPermission(missing)));
    }
    // discord: developers/resources/guild.mdx, "Modify Guild Member"
    // (communication_disabled_until: 403 if the user has ADMINISTRATOR or
    // owns the guild)
    if action == ModerationAction::Timeout
        && guild_permissions(guild, target, now)?.contains(Permissions::ADMINISTRATOR)
    {
        return Ok(Some(ModerationBlock::TargetIsAdministrator));
    }
    if owner == Some(actor.user_id) {
        return Ok(None);
    }
    // discord: developers/topics/permissions.mdx, "Permission Hierarchy"
    // (kick, ban and nickname edits need the target's highest role below
    // the bot's). The page does not list timeouts; they are held to the
    // same rule, as discord.js's `GuildMember.moderatable` does.
    let actor_role = highest_role(guild, actor.roles, true)?;
    let target_role = highest_role(guild, target.roles, false)?;
    if outranks(guild, &actor_role, &target_role) {
        Ok(None)
    } else {
        Ok(Some(ModerationBlock::RoleHierarchy {
            target_role: RoleName::of(&target_role),
            actor_role: RoleName::of(&actor_role),
        }))
    }
}

#[cfg(test)]
mod tests;
