//! Checking whether the bot may do something before asking Discord.
//!
//! A *preflight* answers "would Discord refuse this request for lack of
//! permissions?" from data the bot already has, so a request that is
//! certain to fail is not sent (each refused request counts against the
//! bot's invalid request limit) and the user gets a clear explanation
//! instead of a bare `403`. The answer has three states:
//!
//! - [`Preflight::Allowed`]: everything the check knows about is in place.
//!   Discord can still refuse for reasons the check does not cover.
//! - [`Preflight::Denied`]: a required permission is known to be missing,
//!   or the role hierarchy is known to forbid the action. The [`Denial`]
//!   names what is missing and renders a message such as
//!   `Manage Roles missing; target role 'Mod' is above the bot's highest
//!   role 'Bot'`.
//! - [`Preflight::Unknown`]: the data needed for an answer is missing (the
//!   channel is obfuscated, a role or member is not known, ...). Send the
//!   request and let Discord decide.
//!
//! A preflight **never grants** anything: `Allowed` only means "not known
//! to fail". Never use it to authorize what a *user* may do; read the
//! user's permissions from the interaction instead.
//!
//! The functions here are pure: they read a [`GuildView`] and the bot's
//! [`MemberView`], like [`permissions_in`]. The cache wraps them with its
//! own data.
//!
//! # Rules
//!
//! - Channel actions need `VIEW_CHANNEL` plus the action's permissions in
//!   the channel, computed with [`permissions_in`] (overwrites, threads,
//!   timeout and implicit rules included). Sending needs `SEND_MESSAGES`,
//!   or `SEND_MESSAGES_IN_THREADS` in a thread.
//! - Guild actions need guild-wide permissions ([`guild_permissions`]).
//!   Creating emoji, stickers and soundboard sounds needs
//!   `CREATE_GUILD_EXPRESSIONS` and creating scheduled events
//!   `CREATE_EVENTS`; `MANAGE_GUILD_EXPRESSIONS` / `MANAGE_EVENTS` are not
//!   enough for creation.
//! - Kicking, banning, timing out and editing another member's nickname
//!   need the target's highest role to be below the bot's highest role,
//!   unless the bot owns the guild. The guild owner cannot be the target.
//! - Timing a member out is also refused for members with
//!   `ADMINISTRATOR`, whoever the bot is.
//! - Assigning, removing, editing or deleting a role needs `MANAGE_ROLES`
//!   and the role to be below the bot's highest role, unless the bot owns
//!   the guild.
//! - A member's highest role is the role with the greatest position;
//!   roles with the same position are ordered by ID, the lower ID ranking
//!   higher. `@everyone` (position 0) ranks lowest. A member without roles
//!   has `@everyone` as its highest role. `ADMINISTRATOR` does not lift
//!   the bot above the hierarchy.
//!
//! # Examples
//!
//! ```
//! use rda_base::time::Wall;
//! use rda_model::channel::ChannelType;
//! use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
//! use rda_model::permissions::preflight::{MemberAction, Target, check_member};
//! use rda_model::permissions::{
//!     ChannelView, GuildView, MemberView, Permissions, Preflight, RoleView,
//! };
//!
//! /// A guild with @everyone (1), "Bot" (10, position 1) and "Mod" (11,
//! /// position 2).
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
//!             1 => Some(Permissions::VIEW_CHANNEL),
//!             10 => Some(Permissions::BAN_MEMBERS),
//!             11 => Some(Permissions::empty()),
//!             _ => None,
//!         }
//!     }
//!     fn channel(&self, _: ChannelId) -> Option<ChannelView<'_>> {
//!         None
//!     }
//!     fn role(&self, role: RoleId) -> Option<RoleView<'_>> {
//!         match role.get() {
//!             1 => Some(RoleView::new(role, 0, "@everyone")),
//!             10 => Some(RoleView::new(role, 1, "Bot")),
//!             11 => Some(RoleView::new(role, 2, "Mod")),
//!             _ => None,
//!         }
//!     }
//! }
//!
//! let bot_roles = [RoleId::new(10).unwrap()];
//! let bot = MemberView::new(UserId::new(5).unwrap(), &bot_roles);
//! let target_roles = [RoleId::new(11).unwrap()];
//! let target = MemberView::new(UserId::new(6).unwrap(), &target_roles);
//!
//! let result = check_member(
//!     &Guild,
//!     &bot,
//!     Target::Member(target),
//!     MemberAction::Ban,
//!     Wall::from_unix_millis(0),
//! );
//! let Preflight::Denied(denial) = result else {
//!     panic!("Mod is above Bot");
//! };
//! assert_eq!(
//!     denial.to_string(),
//!     "target member's highest role 'Mod' is above the bot's highest role 'Bot'"
//! );
//! ```

use std::cmp::Reverse;
use std::fmt;

use rda_base::time::Wall;

use super::{
    ChannelPermissions, ChannelView, GuildView, MemberView, Permissions, UnknownReason,
    guild_permissions, permissions_in,
};
use crate::id::{ChannelId, RoleId, UserId};

/// The answer of a preflight check. See the [module docs](self).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Preflight {
    /// Nothing the check knows about stands in the way. Discord can still
    /// refuse the request; this never grants permission.
    Allowed,
    /// The request is known to fail; the [`Denial`] says why.
    Denied(Denial),
    /// The data needed for an answer is missing. Send the request anyway
    /// and let Discord decide; [`UnknownReason::likely_missing`] may hint
    /// at the cause.
    Unknown(UnknownReason),
}

impl Preflight {
    /// Whether the check found nothing in the way.
    pub const fn is_allowed(&self) -> bool {
        matches!(self, Self::Allowed)
    }

    /// Whether the request is known to fail.
    pub const fn is_denied(&self) -> bool {
        matches!(self, Self::Denied(_))
    }

    /// The reason, if the request is known to fail.
    pub const fn denial(&self) -> Option<&Denial> {
        match self {
            Self::Denied(denial) => Some(denial),
            _ => None,
        }
    }

    /// Combines two checks that must both pass: `Denied` if either is
    /// (the first denial wins), otherwise `Unknown` if either is,
    /// otherwise `Allowed`.
    #[must_use]
    pub fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Denied(denial), _) | (_, Self::Denied(denial)) => Self::Denied(denial),
            (Self::Unknown(reason), _) | (_, Self::Unknown(reason)) => Self::Unknown(reason),
            (Self::Allowed, Self::Allowed) => Self::Allowed,
        }
    }
}

/// Why a request is known to fail: missing permissions, a role hierarchy
/// problem, or both.
///
/// Its `Display` output is a short English sentence meant to be shown to
/// the person who asked the bot to act, for example `Ban Members missing;
/// target member's highest role 'Mod' is above the bot's highest role
/// 'Bot'`. A missing permission in a channel names the channel as a
/// mention (`<#123>`), which Discord renders as a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Denial {
    missing: Permissions,
    channel: Option<ChannelId>,
    obstacle: Option<Obstacle>,
}

impl Denial {
    /// A denial for `missing` permissions, in `channel` if the check was
    /// for one, with an optional hierarchy `obstacle`.
    ///
    /// For code that runs its own checks and wants the same message
    /// format; the check functions build denials themselves.
    pub const fn new(
        missing: Permissions,
        channel: Option<ChannelId>,
        obstacle: Option<Obstacle>,
    ) -> Self {
        Self {
            missing,
            channel,
            obstacle,
        }
    }

    /// The required permissions the bot lacks; empty if only the role
    /// hierarchy is in the way.
    pub const fn missing(&self) -> Permissions {
        self.missing
    }

    /// The channel the permissions are missing in, for a channel check.
    pub const fn channel(&self) -> Option<ChannelId> {
        self.channel
    }

    /// What besides permissions is in the way, if anything.
    pub const fn obstacle(&self) -> Option<&Obstacle> {
        self.obstacle.as_ref()
    }
}

impl fmt::Display for Denial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if !self.missing.is_empty() {
            write_names(f, self.missing)?;
            f.write_str(" missing")?;
            if let Some(channel) = self.channel {
                write!(f, " in <#{channel}>")?;
            }
        }
        if let Some(obstacle) = &self.obstacle {
            if !self.missing.is_empty() {
                f.write_str("; ")?;
            }
            write!(f, "{obstacle}")?;
        }
        Ok(())
    }
}

/// A role, by ID and name, as named in a [`Denial`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RoleName {
    /// The role's ID.
    pub id: RoleId,
    /// The role's name when the check ran.
    pub name: String,
}

impl RoleName {
    pub(super) fn of(role: &RoleView<'_>) -> Self {
        Self {
            id: role.id,
            name: role.name.to_owned(),
        }
    }
}

/// What besides missing permissions makes Discord refuse an action.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Obstacle {
    /// The target member owns the guild; nobody can kick, ban, time out or
    /// rename them.
    TargetIsOwner,
    /// The target member has `ADMINISTRATOR`, so they cannot be timed out.
    TargetIsAdministrator,
    /// The target member's highest role is not below the bot's highest
    /// role.
    #[non_exhaustive]
    MemberNotBelow {
        /// The target member's highest role.
        target_role: RoleName,
        /// The bot's highest role.
        bot_role: RoleName,
    },
    /// The role acted on is not below the bot's highest role.
    #[non_exhaustive]
    RoleNotBelow {
        /// The role acted on.
        role: RoleName,
        /// The bot's highest role.
        bot_role: RoleName,
    },
}

impl fmt::Display for Obstacle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TargetIsOwner => f.write_str("the target member owns the server"),
            Self::TargetIsAdministrator => {
                f.write_str("the target member has Administrator and cannot be timed out")
            }
            Self::MemberNotBelow {
                target_role,
                bot_role,
            } if target_role.id == bot_role.id => write!(
                f,
                "target member's highest role '{}' is also the bot's highest role",
                target_role.name
            ),
            Self::MemberNotBelow {
                target_role,
                bot_role,
            } => write!(
                f,
                "target member's highest role '{}' is above the bot's highest role '{}'",
                target_role.name, bot_role.name
            ),
            Self::RoleNotBelow { role, bot_role } if role.id == bot_role.id => {
                write!(f, "target role '{}' is the bot's highest role", role.name)
            }
            Self::RoleNotBelow { role, bot_role } => write!(
                f,
                "target role '{}' is above the bot's highest role '{}'",
                role.name, bot_role.name
            ),
        }
    }
}

/// A role as the hierarchy checks see it: its ID, position and name.
#[derive(Copy, Clone, Debug)]
#[non_exhaustive]
pub struct RoleView<'a> {
    /// The role's ID.
    pub id: RoleId,
    /// The role's position; `@everyone` is 0.
    pub position: i64,
    /// The role's name, used in denial messages.
    pub name: &'a str,
}

impl<'a> RoleView<'a> {
    /// Role `id` at `position` named `name`.
    pub const fn new(id: RoleId, position: i64, name: &'a str) -> Self {
        Self { id, position, name }
    }
}

/// Something the bot does in one channel.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChannelAction {
    /// Sending a message: `SEND_MESSAGES`, or `SEND_MESSAGES_IN_THREADS`
    /// in a thread.
    SendMessage,
    /// Anything that needs these permissions in the channel (for example
    /// `PIN_MESSAGES` to pin).
    Require(Permissions),
}

/// Something the bot does to the guild as a whole.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GuildAction {
    /// Anything that needs all of these guild-wide permissions (for
    /// example `BAN_MEMBERS | MANAGE_GUILD` for a bulk ban).
    Require(Permissions),
    /// Creating a custom emoji, sticker or soundboard sound
    /// (`CREATE_GUILD_EXPRESSIONS`).
    CreateExpression,
    /// Editing or deleting an emoji, sticker or soundboard sound:
    /// `MANAGE_GUILD_EXPRESSIONS`, or `CREATE_GUILD_EXPRESSIONS` if the bot
    /// created it.
    EditExpression {
        /// Whether the bot created it.
        created_by_bot: bool,
    },
    /// Creating a scheduled event (`CREATE_EVENTS`).
    ///
    /// For an event in a voice or stage channel, Discord can also apply
    /// the channel's overwrites, which a guild check does not see.
    CreateEvent,
    /// Editing or deleting a scheduled event: `MANAGE_EVENTS`, or
    /// `CREATE_EVENTS` if the bot created it.
    EditEvent {
        /// Whether the bot created it.
        created_by_bot: bool,
    },
}

impl GuildAction {
    /// The permissions of which the bot needs at least one (for
    /// [`Require`](Self::Require), all of them).
    fn accepted(self) -> (Permissions, bool) {
        // discord: developers/topics/permissions.mdx, "Bitwise Permission
        // Flags" (CREATE_GUILD_EXPRESSIONS, CREATE_EVENTS,
        // MANAGE_GUILD_EXPRESSIONS, MANAGE_EVENTS); change-log.mdx,
        // "Permission Changes Going into Effect February 2026": the MANAGE_*
        // bits alone no longer allow creating.
        let own = |created_by_bot: bool, create: Permissions| {
            if created_by_bot {
                create
            } else {
                Permissions::empty()
            }
        };
        match self {
            Self::Require(permissions) => (permissions, true),
            Self::CreateExpression => (Permissions::CREATE_GUILD_EXPRESSIONS, true),
            Self::EditExpression { created_by_bot } => (
                Permissions::MANAGE_GUILD_EXPRESSIONS
                    | own(created_by_bot, Permissions::CREATE_GUILD_EXPRESSIONS),
                false,
            ),
            Self::CreateEvent => (Permissions::CREATE_EVENTS, true),
            Self::EditEvent { created_by_bot } => (
                Permissions::MANAGE_EVENTS | own(created_by_bot, Permissions::CREATE_EVENTS),
                false,
            ),
        }
    }
}

/// Something the bot does to another member.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MemberAction {
    /// Kicking (`KICK_MEMBERS`, role hierarchy).
    Kick,
    /// Banning (`BAN_MEMBERS`, role hierarchy for members; any user can be
    /// banned, members or not).
    Ban,
    /// Timing out (`MODERATE_MEMBERS`, role hierarchy; not the owner,
    /// not an administrator).
    Timeout,
    /// Changing another member's nickname (`MANAGE_NICKNAMES`, role
    /// hierarchy).
    EditNickname,
}

impl MemberAction {
    // discord: developers/resources/guild.mdx, "Remove Guild Member"
    // (KICK_MEMBERS), "Create Guild Ban" (BAN_MEMBERS), "Modify Guild
    // Member" (nick: MANAGE_NICKNAMES, communication_disabled_until:
    // MODERATE_MEMBERS)
    const fn required(self) -> Permissions {
        match self {
            Self::Kick => Permissions::KICK_MEMBERS,
            Self::Ban => Permissions::BAN_MEMBERS,
            Self::Timeout => Permissions::MODERATE_MEMBERS,
            Self::EditNickname => Permissions::MANAGE_NICKNAMES,
        }
    }
}

/// The member a [`MemberAction`] is aimed at.
#[derive(Copy, Clone, Debug)]
#[non_exhaustive]
pub enum Target<'a> {
    /// A member whose roles (and timeout) are known.
    Member(MemberView<'a>),
    /// A user known not to be a member of the guild (only a ban makes
    /// sense then; no hierarchy applies).
    NotMember(UserId),
    /// A user whose membership and roles are not known. Hierarchy rules
    /// then make the answer `Unknown`, unless a permission is missing
    /// anyway.
    Unknown(UserId),
}

impl Target<'_> {
    /// The target's user ID.
    pub const fn user_id(&self) -> UserId {
        match self {
            Self::Member(member) => member.user_id,
            Self::NotMember(user) | Self::Unknown(user) => *user,
        }
    }
}

/// Something the bot does with a role.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RoleAction {
    /// Giving the role to a member.
    Assign,
    /// Taking the role from a member.
    Remove,
    /// Editing the role. Discord also refuses to grant the role
    /// permissions the bot does not have, which this check does not see.
    Edit,
    /// Deleting the role.
    Delete,
}

/// Whether the bot (`bot`) may do `action` in channel or thread `channel`.
///
/// `now` is the current wall time, which decides whether the bot's own
/// timeout is over. The answer is `Unknown` whenever [`permissions_in`]
/// is.
pub fn check_channel(
    guild: &impl GuildView,
    bot: &MemberView<'_>,
    channel: ChannelId,
    action: ChannelAction,
    now: impl Into<Wall>,
) -> Preflight {
    let now = now.into();
    let granted = match permissions_in(guild, bot, channel, now) {
        ChannelPermissions::Known(granted) => granted,
        ChannelPermissions::Unknown(reason) => return Preflight::Unknown(reason),
    };
    let required = Permissions::VIEW_CHANNEL
        | match action {
            // discord: developers/resources/message.mdx, "Create Message",
            // Limitations; developers/topics/threads.mdx (sending in a
            // thread needs SEND_MESSAGES_IN_THREADS)
            ChannelAction::SendMessage => match guild.channel(channel) {
                Some(ChannelView::Visible(view)) if view.kind.is_thread() => {
                    Permissions::SEND_MESSAGES_IN_THREADS
                }
                _ => Permissions::SEND_MESSAGES,
            },
            ChannelAction::Require(permissions) => permissions,
        };
    let missing = required - granted;
    if missing.is_empty() {
        Preflight::Allowed
    } else {
        Preflight::Denied(Denial::new(missing, Some(channel), None))
    }
}

/// Whether the bot (`bot`) may do the guild-wide `action`.
///
/// `now` is the current wall time (a bot in timeout keeps almost no
/// permissions).
pub fn check_guild(
    guild: &impl GuildView,
    bot: &MemberView<'_>,
    action: GuildAction,
    now: impl Into<Wall>,
) -> Preflight {
    let now = now.into();
    let granted = match guild_permissions(guild, bot, now) {
        Ok(granted) => granted,
        Err(reason) => return Preflight::Unknown(reason),
    };
    let (accepted, all) = action.accepted();
    let passes = if all {
        granted.contains(accepted)
    } else {
        granted.intersects(accepted)
    };
    if passes {
        Preflight::Allowed
    } else {
        Preflight::Denied(Denial::new(accepted - granted, None, None))
    }
}

/// Whether the bot (`bot`) may do `action` to `target`: the required
/// permission plus the owner, administrator and role hierarchy rules (see
/// the [module docs](self)).
///
/// A target that is the bot itself skips the hierarchy rules: Discord
/// decides those requests. A missing permission is reported even when the
/// hierarchy cannot be checked.
pub fn check_member(
    guild: &impl GuildView,
    bot: &MemberView<'_>,
    target: Target<'_>,
    action: MemberAction,
    now: impl Into<Wall>,
) -> Preflight {
    let now = now.into();
    let granted = match guild_permissions(guild, bot, now) {
        Ok(granted) => granted,
        Err(reason) => return Preflight::Unknown(reason),
    };
    let missing = action.required() - granted;
    let obstacle = member_obstacle(guild, bot, &target, action, now);
    decide(missing, obstacle)
}

/// Whether the bot (`bot`) may do `action` with role `role`:
/// `MANAGE_ROLES` and the role below the bot's highest role (unless the
/// bot owns the guild).
pub fn check_role(
    guild: &impl GuildView,
    bot: &MemberView<'_>,
    role: RoleId,
    action: RoleAction,
    now: impl Into<Wall>,
) -> Preflight {
    let now = now.into();
    // discord: developers/resources/guild.mdx, "Add Guild Member Role",
    // "Remove Guild Member Role", "Modify Guild Role", "Delete Guild Role"
    // (all need MANAGE_ROLES)
    let _ = action;
    let granted = match guild_permissions(guild, bot, now) {
        Ok(granted) => granted,
        Err(reason) => return Preflight::Unknown(reason),
    };
    let missing = Permissions::MANAGE_ROLES - granted;
    let obstacle = role_obstacle(guild, bot, role);
    decide(missing, obstacle)
}

/// The answer from what is missing and what the hierarchy says.
fn decide(missing: Permissions, obstacle: Result<Option<Obstacle>, UnknownReason>) -> Preflight {
    match obstacle {
        Ok(None) if missing.is_empty() => Preflight::Allowed,
        Ok(obstacle) => Preflight::Denied(Denial::new(missing, None, obstacle)),
        Err(_) if !missing.is_empty() => Preflight::Denied(Denial::new(missing, None, None)),
        Err(reason) => Preflight::Unknown(reason),
    }
}

fn member_obstacle(
    guild: &impl GuildView,
    bot: &MemberView<'_>,
    target: &Target<'_>,
    action: MemberAction,
    now: Wall,
) -> Result<Option<Obstacle>, UnknownReason> {
    let user = target.user_id();
    if user == bot.user_id {
        return Ok(None);
    }
    let owner = guild.owner_id();
    // discord: developers/resources/guild.mdx, "Modify Guild Member"
    // (communication_disabled_until: 403 for the owner or a member with
    // ADMINISTRATOR); developers/topics/permissions.mdx, "Permission
    // Hierarchy" (kick, ban and nickname need the target below the bot; the
    // owner stands above every role)
    if owner == Some(user) {
        return Ok(Some(Obstacle::TargetIsOwner));
    }
    let member = match target {
        Target::Member(member) => member,
        Target::NotMember(_) => return Ok(None),
        Target::Unknown(_) => return Err(UnknownReason::MemberMissing),
    };
    if action == MemberAction::Timeout
        && guild_permissions(guild, member, now)?.contains(Permissions::ADMINISTRATOR)
    {
        return Ok(Some(Obstacle::TargetIsAdministrator));
    }
    if owner == Some(bot.user_id) {
        return Ok(None);
    }
    // discord: developers/topics/permissions.mdx, "Permission Hierarchy"
    // lists kick, ban and nickname edits. The page does not list timeouts;
    // they are held to the same rule, as discord.js's
    // `GuildMember.moderatable` does and as the moderation predicates
    // (`super::moderation`) do, so both answer alike.
    let bot_role = highest_role(guild, bot.roles, true)?;
    let target_role = highest_role(guild, member.roles, false)?;
    Ok(
        (!outranks(guild, &bot_role, &target_role)).then(|| Obstacle::MemberNotBelow {
            target_role: RoleName::of(&target_role),
            bot_role: RoleName::of(&bot_role),
        }),
    )
}

fn role_obstacle(
    guild: &impl GuildView,
    bot: &MemberView<'_>,
    role: RoleId,
) -> Result<Option<Obstacle>, UnknownReason> {
    // discord: developers/topics/permissions.mdx, "Permission Hierarchy"
    // (roles can be granted, edited and sorted only below the bot's
    // highest role)
    if guild.owner_id() == Some(bot.user_id) {
        return Ok(None);
    }
    let target = guild.role(role).ok_or(UnknownReason::RolesMissing)?;
    let bot_role = highest_role(guild, bot.roles, true)?;
    Ok(
        (!outranks(guild, &bot_role, &target)).then(|| Obstacle::RoleNotBelow {
            role: RoleName::of(&target),
            bot_role: RoleName::of(&bot_role),
        }),
    )
}

/// The highest of `roles` and `@everyone`.
///
/// With `strict`, a role the guild view does not know makes the answer
/// unknown: for the bot, ignoring a role could only make it look lower
/// and deny a request that would work. Unless the view has all roles
/// ([`GuildView::has_all_roles`]): the role was deleted then, and ranks
/// nobody. For a target, unknown roles (usually deleted roles still listed
/// on the member) are skipped, which can only make the target look lower
/// and let a request through.
pub(super) fn highest_role<'g>(
    guild: &'g impl GuildView,
    roles: &[RoleId],
    strict: bool,
) -> Result<RoleView<'g>, UnknownReason> {
    let mut highest = guild
        .role(guild.id().cast())
        .ok_or(UnknownReason::RolesMissing)?;
    for &id in roles {
        match guild.role(id) {
            Some(role) if outranks(guild, &role, &highest) => highest = role,
            Some(_) => {}
            None if strict && !guild.has_all_roles() => return Err(UnknownReason::RolesMissing),
            None => {}
        }
    }
    Ok(highest)
}

/// Whether role `a` ranks above role `b`.
// discord: developers/topics/permissions.mdx, "Permission Hierarchy" (the
// greatest position is highest, @everyone starts at 0) and "Role Object"
// (roles with the same position are sorted by ID; the lower ID ranks
// higher, as the clients order them)
pub(super) fn outranks(guild: &impl GuildView, a: &RoleView<'_>, b: &RoleView<'_>) -> bool {
    let everyone = guild.id().get();
    let rank = |role: &RoleView<'_>| (role.id.get() != everyone, role.position, Reverse(role.id));
    rank(a) > rank(b)
}

impl UnknownReason {
    /// The permission the bot most likely lacks, when the reason hints at
    /// one: `VIEW_CHANNEL` for an [obfuscated](Self::Obfuscated) channel
    /// (Discord obfuscates channels the bot cannot view, and voice
    /// channels it is not connected to). Only a hint: the cache can lag
    /// behind a change that revealed the channel, so the answer stays
    /// unknown.
    pub const fn likely_missing(self) -> Option<Permissions> {
        // discord: developers/resources/channel.mdx, "Obfuscated Channels"
        match self {
            Self::Obfuscated => Some(Permissions::VIEW_CHANNEL),
            _ => None,
        }
    }
}

impl fmt::Display for UnknownReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Obfuscated => {
                "the channel is obfuscated, so its permissions are hidden (View Channel is likely missing)"
            }
            Self::ChannelMissing => "the channel is not known",
            Self::ParentMissing => "the thread's parent channel is not known",
            Self::RolesMissing => "a needed role is not known",
            Self::ThreadMembershipMissing => "membership of the private thread is not known",
            Self::HiddenButConnected => {
                "the member is connected to a voice channel they lack View Channel in"
            }
            Self::MemberMissing => "the member is not known",
            Self::GuildNotReady => "the server's data is incomplete or out of date",
        })
    }
}

/// Writes the names of `permissions` as Discord's client shows them,
/// joined by commas, with unknown bits in hex.
pub(super) fn write_names(f: &mut fmt::Formatter<'_>, permissions: Permissions) -> fmt::Result {
    let mut first = true;
    let mut separator = |f: &mut fmt::Formatter<'_>| {
        if !std::mem::take(&mut first) {
            f.write_str(", ")?;
        }
        Ok::<(), fmt::Error>(())
    };
    for (name, flag) in permissions.iter_names() {
        separator(f)?;
        match client_name(flag) {
            Some(name) => f.write_str(name)?,
            None => write_title_case(f, name)?,
        }
    }
    let unknown = permissions.bits() & !Permissions::all().bits();
    if unknown != 0 {
        separator(f)?;
        write!(f, "unknown permission {unknown:#x}")?;
    }
    Ok(())
}

/// The client's name for a permission whose name differs from its flag.
// discord: developers/topics/permissions.mdx, note below "Bitwise Permission
// Flags" (MODERATE_MEMBERS is "Timeout Members", USE_VAD is "Use Voice
// Activity"); discord.com/community/permissions-on-discord-discord (Manage
// Server, Mention @everyone, @here, and All Roles, Use External Emoji);
// support.discord.com, "Server Insights FAQ" (View Server Insights);
// discord.com/blog/how-to-set-up-your-servers-roles-for-members-mods-admins
// (Manage Expressions, Create Expressions)
fn client_name(flag: Permissions) -> Option<&'static str> {
    const NAMES: [(Permissions, &str); 8] = [
        (Permissions::MODERATE_MEMBERS, "Timeout Members"),
        (Permissions::USE_VAD, "Use Voice Activity"),
        (Permissions::MANAGE_GUILD, "Manage Server"),
        (
            Permissions::MENTION_EVERYONE,
            "Mention @everyone, @here, and All Roles",
        ),
        (Permissions::USE_EXTERNAL_EMOJIS, "Use External Emoji"),
        (Permissions::VIEW_GUILD_INSIGHTS, "View Server Insights"),
        (Permissions::MANAGE_GUILD_EXPRESSIONS, "Manage Expressions"),
        (Permissions::CREATE_GUILD_EXPRESSIONS, "Create Expressions"),
    ];
    NAMES
        .iter()
        .find(|(named, _)| *named == flag)
        .map(|(_, name)| *name)
}

/// `BAN_MEMBERS` as `Ban Members`.
fn write_title_case(f: &mut fmt::Formatter<'_>, name: &str) -> fmt::Result {
    for (index, word) in name.split('_').enumerate() {
        if index > 0 {
            f.write_str(" ")?;
        }
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            write!(f, "{first}")?;
            for rest in chars {
                write!(f, "{}", rest.to_ascii_lowercase())?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
