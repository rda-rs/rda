//! Planning role and channel moves: the smallest set of `{id, position}`
//! entries that moves one role or channel to a new place.
//!
//! Discord reorders roles and channels with one bulk `PATCH` of
//! `{id, position}` entries. Writing that list by hand is error-prone:
//! positions have gaps and ties, ties are broken by ID (differently for
//! roles and channels), channels are only ordered within their group, and
//! a bot can only sort roles below its own highest role. The planners here
//! take the current list (from the cache or from REST), work out the new
//! order and return only the entries whose position has to change, ready
//! for [`Api::bulk_update_guild_roles`](rda_http::client::Api::bulk_update_guild_roles) or
//! [`Api::bulk_update_guild_channels`](rda_http::client::Api::bulk_update_guild_channels).
//!
//! Both planners are pure functions: they send nothing and read no cache.
//! The helpers [`GuildIdExt::set_role_position`] and
//! [`ChannelIdExt::set_position`] fetch the list, plan and send in one
//! call; they return the request builders `SetRolePosition` and
//! `SetChannelPosition` from this module (feature `framework`).
//!
//! [`Api::bulk_update_guild_roles`]: rda_http::client::Api::bulk_update_guild_roles
//! [`Api::bulk_update_guild_channels`]: rda_http::client::Api::bulk_update_guild_channels
#![cfg_attr(
    feature = "framework",
    doc = "[`GuildIdExt::set_role_position`]: crate::ext::GuildIdExt::set_role_position"
)]
#![cfg_attr(
    not(feature = "framework"),
    doc = "[`GuildIdExt::set_role_position`]: crate#feature-flags"
)]
#![cfg_attr(
    feature = "framework",
    doc = "[`ChannelIdExt::set_position`]: crate::ext::ChannelIdExt::set_position"
)]
#![cfg_attr(
    not(feature = "framework"),
    doc = "[`ChannelIdExt::set_position`]: crate#feature-flags"
)]
//!
//! # Order
//!
//! Every placement is in the order the Discord client shows the list,
//! top first: the highest role first, the topmost channel first. So
//! [`Placement::Above`] always means "shown above", and a negative
//! [`Placement::Offset`] always moves up, for roles and channels alike.
//!
//! # Examples
//!
//! Moving the "Moderator" role (ID 3) above the "Helper" role (ID 2):
//!
//! ```
//! use rda::helpers::positions::{Placement, RoleCeiling, plan_role_move};
//! use rda::model::id::{GuildId, RoleId};
//!
//! let guild = GuildId::new(1).unwrap();
//! let role = |id| RoleId::new(id).unwrap();
//! // @everyone (the guild's ID) at 0, Moderator at 1, Helper at 2.
//! let roles = [(role(1), 0), (role(3), 1), (role(2), 2)];
//!
//! let plan = plan_role_move(
//!     guild,
//!     roles,
//!     role(3),
//!     Placement::Above(role(2)),
//!     RoleCeiling::Unlimited,
//! )?;
//! // Moderator takes position 2 and Helper position 1.
//! assert_eq!(plan.len(), 2);
//! # Ok::<(), rda::helpers::positions::PositionError>(())
//! ```

use std::cmp::Reverse;
use std::fmt;

use rda_http::positions::{ChannelPosition, RolePosition};
use rda_model::channel::ChannelType;
use rda_model::guild::GuildChannel;
use rda_model::id::marker::{ChannelMarker, RoleMarker};
use rda_model::id::{ChannelId, GuildId, Id, RoleId};

// The request builders the extension traits return; they need the
// framework (the permission preflight and outgoing middleware).
#[cfg(feature = "framework")]
mod request;
#[cfg(feature = "framework")]
pub use self::request::{SetChannelPosition, SetRolePosition};

/// Where to move a role or channel, in the order the Discord client shows
/// the list (top first; see the [module docs](self#order)).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Placement<T> {
    /// Directly above this role or channel. A channel must be in the same
    /// group (see [`plan_channel_move`]).
    Above(Id<T>),
    /// Directly below this role or channel. A channel must be in the same
    /// group.
    Below(Id<T>),
    /// At this index of the list, counted from the top from 0. For roles
    /// the list leaves out `@everyone`, which cannot move; for channels it
    /// is the channel's group.
    Index(usize),
    /// This many places down (positive) or up (negative) from where it is
    /// now, stopping at the top or bottom of the list.
    Offset(i64),
}

/// The bot's role hierarchy limit for [`plan_role_move`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RoleCeiling<'a> {
    /// No limit: the bot owns the guild, or the caller checks the hierarchy
    /// itself.
    Unlimited,
    /// The bot holds these roles. It can only sort roles below the highest
    /// of them, so every role whose position would change must be below
    /// it. Roles not in the guild's list (deleted roles) are ignored.
    HighestOf(&'a [RoleId]),
}

/// Why a move could not be planned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PositionError {
    /// The role to move, or the one to place it next to, is not in the list.
    RoleNotFound(RoleId),
    /// The channel to move, or the one to place it next to, is not in the
    /// list.
    ChannelNotFound(ChannelId),
    /// `@everyone` cannot move, and nothing can go below it.
    Everyone,
    /// The channel to place next to is in another group or category than
    /// the channel that moves; moving it there needs a parent change.
    OtherGroup(ChannelId),
    /// [`Placement::Index`] is past the end of the list.
    #[non_exhaustive]
    IndexOutOfRange {
        /// The index asked for.
        index: usize,
        /// How many entries the list has.
        len: usize,
    },
    /// The move would change the position of a role that is not below the
    /// bot's highest role, which Discord refuses.
    #[non_exhaustive]
    NotBelowBotRole {
        /// The role whose position would change.
        role: RoleId,
        /// The bot's highest role.
        bot_role: RoleId,
    },
}

impl fmt::Display for PositionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RoleNotFound(id) => write!(f, "role {id} is not in the guild's list"),
            Self::ChannelNotFound(id) => write!(f, "channel {id} is not in the guild's list"),
            Self::Everyone => f.write_str("@everyone cannot move and nothing can go below it"),
            Self::OtherGroup(id) => write!(
                f,
                "channel {id} is in another category or group; move the channel to its parent first"
            ),
            Self::IndexOutOfRange { index, len } => {
                write!(f, "index {index} is past the end of a list of {len}")
            }
            Self::NotBelowBotRole { role, bot_role } => write!(
                f,
                "role {role} is not below the bot's highest role {bot_role}; \
                 move the bot's role higher first"
            ),
        }
    }
}

impl std::error::Error for PositionError {}

/// Plans moving `role` to `placement` among the guild's `roles` (each
/// role's ID and current position, in any order; `@everyone` has the
/// guild's ID).
///
/// Returns the entries for [`Api::bulk_update_guild_roles`]: only the
/// roles whose position changes, lowest first. An empty list means the
/// role is already there and nothing needs sending.
///
/// Roles are ordered as Discord orders them: by position, and on equal
/// positions the lower ID ranks higher. Existing positions are kept where
/// they still fit, so a move usually touches only the roles it passes.
///
/// [`Api::bulk_update_guild_roles`]: rda_http::client::Api::bulk_update_guild_roles
///
/// # Errors
///
/// [`PositionError::RoleNotFound`] when `role` or the role of the placement is
/// not in `roles`; [`PositionError::Everyone`] when either is
/// `@everyone`; [`PositionError::IndexOutOfRange`] for an index past the
/// end; [`PositionError::NotBelowBotRole`] when `ceiling` limits the bot
/// and a role whose position would change is not below its highest role.
pub fn plan_role_move(
    guild: GuildId,
    roles: impl IntoIterator<Item = (RoleId, i64)>,
    role: RoleId,
    placement: Placement<RoleMarker>,
    ceiling: RoleCeiling<'_>,
) -> Result<Vec<RolePosition>, PositionError> {
    let everyone: RoleId = guild.cast();
    if role == everyone {
        return Err(PositionError::Everyone);
    }
    // discord: developers/topics/permissions.mdx, "Role Object" (roles with
    // the same position are sorted by ID) and "Permission Hierarchy" (the
    // greatest position is highest, @everyone starts at 0); the lower ID
    // ranks higher, as the clients order them.
    let mut all: Vec<(RoleId, i64)> = roles.into_iter().collect();
    all.sort_by_key(|&(id, position)| (id != everyone, position, Reverse(id)));
    let floor = all
        .iter()
        .find(|(id, _)| *id == everyone)
        .map_or(-1, |&(_, position)| position);
    let ascending: Vec<Slot> = all
        .iter()
        .filter(|(id, _)| *id != everyone)
        .map(|&(id, position)| Slot {
            id: id.get(),
            position,
        })
        .collect();
    let anchor = match placement {
        Placement::Above(id) | Placement::Below(id) if id == everyone => {
            if matches!(placement, Placement::Below(_)) {
                return Err(PositionError::Everyone);
            }
            // Directly above @everyone is the bottom of the list.
            Target::Index(0)
        }
        // Roles are listed bottom first, so "above" is later in the list.
        Placement::Above(id) => Target::After(id.get()),
        Placement::Below(id) => Target::Before(id.get()),
        Placement::Index(index) => {
            if index >= ascending.len() {
                return Err(PositionError::IndexOutOfRange {
                    index,
                    len: ascending.len(),
                });
            }
            Target::Index(ascending.len() - 1 - index)
        }
        Placement::Offset(offset) => Target::Offset(offset.saturating_neg()),
    };
    let changes = plan(&ascending, role.get(), anchor, floor)
        .map_err(|id| PositionError::RoleNotFound(id_of(id)))?;
    if let RoleCeiling::HighestOf(bot_roles) = ceiling {
        // The bot's highest role: its rank in `ascending`, or none when it
        // holds no role above @everyone.
        let bot = ascending
            .iter()
            .enumerate()
            .rev()
            .find(|(_, slot)| bot_roles.iter().any(|id| id.get() == slot.id));
        for change in &changes {
            if bot.is_none_or(|(rank, _)| change.rank >= rank) {
                return Err(PositionError::NotBelowBotRole {
                    role: id_of(change.id),
                    bot_role: bot.map_or(everyone, |(_, slot)| id_of(slot.id)),
                });
            }
        }
    }
    Ok(changes
        .into_iter()
        .map(|change| RolePosition::new(id_of(change.id), change.position))
        .collect())
}

/// A guild channel as [`plan_channel_move`] needs it: only the fields that
/// order it, all of which are reliable even for an obfuscated channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ChannelSlot {
    /// The channel.
    pub id: ChannelId,
    /// Its type, which decides its group.
    pub kind: ChannelType,
    /// Its current position.
    pub position: i64,
    /// Its category, if any.
    pub parent_id: Option<ChannelId>,
}

impl ChannelSlot {
    /// A slot with these fields.
    pub const fn new(
        id: ChannelId,
        kind: ChannelType,
        position: i64,
        parent_id: Option<ChannelId>,
    ) -> Self {
        Self {
            id,
            kind,
            position,
            parent_id,
        }
    }
}

impl From<&GuildChannel> for ChannelSlot {
    fn from(channel: &GuildChannel) -> Self {
        Self::new(
            channel.id,
            channel.kind,
            channel.position,
            channel.parent_id,
        )
    }
}

#[cfg(feature = "cache")]
impl From<&rda_cache::CachedChannel> for ChannelSlot {
    /// Visible and obfuscated channels alike: position, type and parent are
    /// reliable for both, and leaving obfuscated channels out would pick
    /// the wrong neighbours.
    fn from(channel: &rda_cache::CachedChannel) -> Self {
        Self::new(
            channel.id(),
            channel.kind(),
            channel.position(),
            channel.parent_id(),
        )
    }
}

/// Plans moving `channel` to `placement` among the guild's `channels` (in
/// any order; threads are ignored).
///
/// Channels are only ordered within their group: categories among the
/// guild's categories, and other channels among channels of the same kind
/// in the same category, where text, announcement, forum and media
/// channels form one kind and voice and stage channels another. Include
/// obfuscated channels (channels the bot cannot view): their position,
/// type and parent are reliable, and leaving them out would place the
/// channel next to the wrong neighbour.
///
/// Returns the entries for [`Api::bulk_update_guild_channels`]: only the
/// channels whose position changes, topmost first. An empty list means
/// the channel is already there. Channels with equal positions are
/// ordered by ID, the lower ID first.
///
/// [`Api::bulk_update_guild_channels`]: rda_http::client::Api::bulk_update_guild_channels
///
/// # Errors
///
/// [`PositionError::ChannelNotFound`] when `channel` or the channel of the
/// placement is not in `channels`; [`PositionError::OtherGroup`] when the
/// channel of the placement is in another group or category;
/// [`PositionError::IndexOutOfRange`] for an index past the end of the
/// group.
pub fn plan_channel_move(
    channels: impl IntoIterator<Item = ChannelSlot>,
    channel: ChannelId,
    placement: Placement<ChannelMarker>,
) -> Result<Vec<ChannelPosition>, PositionError> {
    let all: Vec<ChannelSlot> = channels
        .into_iter()
        .filter(|slot| !slot.kind.is_thread())
        .collect();
    let moving = *all
        .iter()
        .find(|slot| slot.id == channel)
        .ok_or(PositionError::ChannelNotFound(channel))?;
    let group = sort_group(moving.kind);
    let category = moving.kind == ChannelType::GuildCategory;
    let same_group = |slot: &ChannelSlot| {
        sort_group(slot.kind) == group && (category || slot.parent_id == moving.parent_id)
    };
    let mut members: Vec<&ChannelSlot> = all.iter().filter(|slot| same_group(slot)).collect();
    // discord: developers/resources/guild.mdx, "Modify Guild Channel
    // Positions" (channels with the same position are sorted by ID).
    members.sort_by_key(|slot| (slot.position, slot.id));
    let ascending: Vec<Slot> = members
        .iter()
        .map(|slot| Slot {
            id: slot.id.get(),
            position: slot.position,
        })
        .collect();
    let anchor = match placement {
        Placement::Above(id) | Placement::Below(id) => {
            let found = all
                .iter()
                .find(|slot| slot.id == id)
                .ok_or(PositionError::ChannelNotFound(id))?;
            if !same_group(found) {
                return Err(PositionError::OtherGroup(id));
            }
            match placement {
                Placement::Above(_) => Target::Before(id.get()),
                _ => Target::After(id.get()),
            }
        }
        Placement::Index(index) => {
            if index >= ascending.len() {
                return Err(PositionError::IndexOutOfRange {
                    index,
                    len: ascending.len(),
                });
            }
            Target::Index(index)
        }
        Placement::Offset(offset) => Target::Offset(offset),
    };
    let changes = plan(&ascending, channel.get(), anchor, -1)
        .map_err(|id| PositionError::ChannelNotFound(id_of(id)))?;
    Ok(changes
        .into_iter()
        .map(|change| ChannelPosition::new(id_of(change.id)).position(change.position))
        .collect())
}

/// The sortable group of a channel type: channels only order against
/// channels of the same group.
// The grouping is how the Discord client lays out a category (text-like
// channels above voice-like ones); it is not in the API docs. discord.js
// (`getSortableGroupTypes`) and discord.py (`_sorting_bucket`) group the
// same way.
fn sort_group(kind: ChannelType) -> i64 {
    match kind {
        ChannelType::GuildText
        | ChannelType::GuildAnnouncement
        | ChannelType::GuildForum
        | ChannelType::GuildMedia => ChannelType::GuildText.value(),
        ChannelType::GuildVoice | ChannelType::GuildStageVoice => ChannelType::GuildVoice.value(),
        other => other.value(),
    }
}

fn id_of<T>(raw: u64) -> Id<T> {
    // The planners only hand back IDs they were given, which are non-zero.
    Id::new(raw).unwrap_or_else(|| unreachable!("IDs from the list are non-zero"))
}

/// One entry of a list in ascending position order.
#[derive(Clone, Copy, Debug)]
struct Slot {
    id: u64,
    position: i64,
}

/// Where the moving entry goes, in ascending list terms.
#[derive(Clone, Copy, Debug)]
enum Target {
    /// Right before (lower position than) this entry.
    Before(u64),
    /// Right after (higher position than) this entry.
    After(u64),
    /// At this index of the list.
    Index(usize),
    /// This many places towards higher positions (negative: lower),
    /// clamped to the list.
    Offset(i64),
}

/// A planned position change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Change {
    id: u64,
    position: i64,
    /// The entry's index in the old ascending list.
    rank: usize,
}

/// Moves entry `id` of `ascending` (sorted by Discord's order, lowest
/// position first) to `target` and returns the position changes, lowest
/// first. `floor` is the position the first entry must stay above (the
/// `@everyone` role's, or -1).
///
/// Only the window between the old and the new index is renumbered: it
/// reuses its own positions in the new order, raised where needed so that
/// positions strictly increase, and entries after the window are raised
/// only while they would otherwise tie or fall below.
///
/// The error is the ID that is not in the list: `id` or the target's.
fn plan(ascending: &[Slot], id: u64, target: Target, floor: i64) -> Result<Vec<Change>, u64> {
    let from = ascending.iter().position(|slot| slot.id == id).ok_or(id)?;
    let last = ascending.len() - 1;
    let index_of = |anchor: u64| {
        ascending
            .iter()
            .position(|slot| slot.id == anchor)
            .ok_or(anchor)
    };
    // The index in the list without the moving entry, which is also its
    // index in the new list.
    let to = match target {
        Target::Before(anchor) | Target::After(anchor) if anchor == id => from,
        Target::Before(anchor) => {
            let at = index_of(anchor)?;
            if at > from { at - 1 } else { at }
        }
        Target::After(anchor) => {
            let at = index_of(anchor)?;
            if at > from { at } else { at + 1 }
        }
        Target::Index(index) => index.min(last),
        Target::Offset(offset) => {
            let wanted = i64::try_from(from)
                .unwrap_or(i64::MAX)
                .saturating_add(offset);
            usize::try_from(wanted.max(0))
                .unwrap_or(usize::MAX)
                .min(last)
        }
    };
    if to == from {
        return Ok(Vec::new());
    }
    // The new order, as indexes into `ascending`.
    let mut order: Vec<usize> = (0..ascending.len()).filter(|&i| i != from).collect();
    order.insert(to, from);
    let (low, high) = (from.min(to), from.max(to));
    let mut previous = if low == 0 {
        floor
    } else {
        ascending[low - 1].position
    };
    let mut changes = Vec::new();
    for (index, &old) in order.iter().enumerate().skip(low) {
        let slot = ascending[old];
        let reused = if index <= high {
            ascending[index].position
        } else {
            slot.position
        };
        if index > high && reused > previous {
            break;
        }
        let position = reused.max(previous.saturating_add(1));
        if position != slot.position {
            changes.push(Change {
                id: slot.id,
                position,
                rank: old,
            });
        }
        previous = position;
    }
    Ok(changes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guild() -> GuildId {
        GuildId::new(1).unwrap()
    }

    fn role(id: u64) -> RoleId {
        RoleId::new(id).unwrap()
    }

    fn channel(id: u64) -> ChannelId {
        ChannelId::new(id).unwrap()
    }

    fn roles_plan(
        roles: &[(u64, i64)],
        moving: u64,
        placement: Placement<RoleMarker>,
        ceiling: RoleCeiling<'_>,
    ) -> Result<Vec<(u64, i64)>, PositionError> {
        let roles = roles.iter().map(|&(id, position)| (role(id), position));
        plan_role_move(guild(), roles, role(moving), placement, ceiling).map(|plan| {
            plan.iter()
                .map(|entry| (entry.id().get(), entry.position().unwrap()))
                .collect()
        })
    }

    /// @everyone, then roles 10 (pos 1), 11 (pos 2), 12 (pos 3), 13 (pos 4).
    const ROLES: &[(u64, i64)] = &[(1, 0), (10, 1), (11, 2), (12, 3), (13, 4)];

    #[test]
    fn moving_a_role_up_swaps_only_the_roles_it_passes() {
        let plan = roles_plan(
            ROLES,
            10,
            Placement::Above(role(12)),
            RoleCeiling::Unlimited,
        );
        assert_eq!(plan.unwrap(), [(11, 1), (12, 2), (10, 3)]);
        let plan = roles_plan(
            ROLES,
            10,
            Placement::Above(role(11)),
            RoleCeiling::Unlimited,
        );
        assert_eq!(plan.unwrap(), [(11, 1), (10, 2)]);
    }

    #[test]
    fn index_and_offset_count_from_the_top() {
        let top = roles_plan(ROLES, 11, Placement::Index(0), RoleCeiling::Unlimited);
        assert_eq!(top.unwrap(), [(12, 2), (13, 3), (11, 4)]);
        let up = roles_plan(ROLES, 11, Placement::Offset(-1), RoleCeiling::Unlimited);
        assert_eq!(up.unwrap(), [(12, 2), (11, 3)]);
        let clamped = roles_plan(ROLES, 11, Placement::Offset(50), RoleCeiling::Unlimited);
        assert_eq!(clamped.unwrap(), [(11, 1), (10, 2)]);
        let here = roles_plan(
            ROLES,
            11,
            Placement::Below(role(12)),
            RoleCeiling::Unlimited,
        );
        assert_eq!(here.unwrap(), [], "already there: nothing to send");
    }

    #[test]
    fn gaps_are_kept_and_ties_are_resolved_with_the_lower_id_higher() {
        let gaps = [(1, 0), (10, 2), (11, 5), (12, 9)];
        let plan = roles_plan(
            &gaps,
            12,
            Placement::Below(role(10)),
            RoleCeiling::Unlimited,
        );
        assert_eq!(plan.unwrap(), [(12, 2), (10, 5), (11, 9)]);
        // 20 and 21 share position 1; 20 (lower ID) ranks higher.
        let ties = [(1, 0), (21, 1), (20, 1), (30, 2)];
        let plan = roles_plan(
            &ties,
            21,
            Placement::Above(role(20)),
            RoleCeiling::Unlimited,
        );
        assert_eq!(plan.unwrap(), [(21, 2), (30, 3)], "20 keeps its position");
    }

    #[test]
    fn the_bot_cannot_sort_roles_at_or_above_its_own() {
        let bot = [role(12)];
        let ceiling = RoleCeiling::HighestOf(&bot);
        let below = roles_plan(ROLES, 10, Placement::Above(role(11)), ceiling);
        assert_eq!(below.unwrap(), [(11, 1), (10, 2)]);
        let above = roles_plan(ROLES, 10, Placement::Above(role(12)), ceiling);
        assert_eq!(
            above.unwrap_err(),
            PositionError::NotBelowBotRole {
                role: role(12),
                bot_role: role(12)
            }
        );
        let own = roles_plan(ROLES, 13, Placement::Index(3), ceiling);
        assert!(matches!(own, Err(PositionError::NotBelowBotRole { .. })));
        let none = roles_plan(
            ROLES,
            10,
            Placement::Above(role(11)),
            RoleCeiling::HighestOf(&[]),
        );
        assert!(matches!(none, Err(PositionError::NotBelowBotRole { .. })));
    }

    #[test]
    fn everyone_and_unknown_roles_are_refused() {
        let everyone = roles_plan(ROLES, 1, Placement::Index(0), RoleCeiling::Unlimited);
        assert_eq!(everyone.unwrap_err(), PositionError::Everyone);
        let below = roles_plan(ROLES, 12, Placement::Below(role(1)), RoleCeiling::Unlimited);
        assert_eq!(below.unwrap_err(), PositionError::Everyone);
        let bottom = roles_plan(ROLES, 12, Placement::Above(role(1)), RoleCeiling::Unlimited);
        assert_eq!(bottom.unwrap(), [(12, 1), (10, 2), (11, 3)]);
        let unknown = roles_plan(ROLES, 99, Placement::Index(0), RoleCeiling::Unlimited);
        assert_eq!(
            unknown.unwrap_err(),
            PositionError::RoleNotFound(RoleId::new(99).unwrap())
        );
        let out = roles_plan(ROLES, 10, Placement::Index(4), RoleCeiling::Unlimited);
        assert_eq!(
            out.unwrap_err(),
            PositionError::IndexOutOfRange { index: 4, len: 4 }
        );
    }

    fn slot(id: u64, kind: ChannelType, position: i64, parent: Option<u64>) -> ChannelSlot {
        ChannelSlot::new(channel(id), kind, position, parent.map(channel))
    }

    fn channels_plan(
        channels: &[ChannelSlot],
        moving: u64,
        placement: Placement<ChannelMarker>,
    ) -> Result<Vec<(u64, i64)>, PositionError> {
        plan_channel_move(channels.iter().copied(), channel(moving), placement).map(|plan| {
            plan.iter()
                .map(|entry| (entry.id().get(), entry.new_position().unwrap()))
                .collect()
        })
    }

    #[test]
    fn channels_move_within_their_group_and_category() {
        use ChannelType::{GuildCategory, GuildForum, GuildText, GuildVoice};
        let channels = [
            slot(1, GuildCategory, 0, None),
            slot(2, GuildCategory, 1, None),
            slot(10, GuildText, 0, Some(1)),
            slot(11, GuildForum, 1, Some(1)),
            slot(12, GuildText, 2, Some(1)),
            // Voice channels share positions with text channels but order
            // only among themselves.
            slot(20, GuildVoice, 0, Some(1)),
            slot(21, GuildVoice, 1, Some(1)),
            slot(30, GuildText, 0, Some(2)),
        ];
        let plan = channels_plan(&channels, 12, Placement::Above(channel(10)));
        assert_eq!(plan.unwrap(), [(12, 0), (10, 1), (11, 2)]);
        let plan = channels_plan(&channels, 20, Placement::Offset(1));
        assert_eq!(plan.unwrap(), [(21, 0), (20, 1)]);
        let plan = channels_plan(&channels, 2, Placement::Index(0));
        assert_eq!(plan.unwrap(), [(2, 0), (1, 1)]);
        let other = channels_plan(&channels, 12, Placement::Below(channel(30)));
        assert_eq!(other.unwrap_err(), PositionError::OtherGroup(channel(30)));
        let voice = channels_plan(&channels, 12, Placement::Below(channel(20)));
        assert_eq!(voice.unwrap_err(), PositionError::OtherGroup(channel(20)));
    }

    #[test]
    fn channel_ties_put_the_lower_id_first() {
        use ChannelType::GuildText;
        let channels = [
            slot(11, GuildText, 0, None),
            slot(10, GuildText, 0, None),
            slot(12, GuildText, 1, None),
        ];
        // The order is 10, 11, 12; moving 12 to the top renumbers all.
        let plan = channels_plan(&channels, 12, Placement::Index(0));
        assert_eq!(plan.unwrap(), [(12, 0), (10, 1), (11, 2)]);
    }
}
