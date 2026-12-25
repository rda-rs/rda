//! Merging edits into a channel's permission overwrite.
//!
//! A channel permission overwrite allows some permissions and denies
//! others for one role or member; every permission it does not mention is
//! inherited from the guild-level roles. Discord's endpoint replaces the
//! whole overwrite, so changing one permission means reading the current
//! overwrite and sending it back with the change. An [`OverwriteEdit`]
//! describes the change (allow these, deny those, inherit the rest as
//! before) and [`OverwriteEdit::apply`] merges it into the current
//! allow and deny sets.
//!
//! The helper [`ChannelIdExt::edit_overwrite`] reads the overwrite,
//! merges and sends it in one call; it returns the request builder
//! `EditOverwrite` from this module (feature `framework`).
//!
#![cfg_attr(
    feature = "framework",
    doc = "[`ChannelIdExt::edit_overwrite`]: crate::ext::ChannelIdExt::edit_overwrite"
)]
#![cfg_attr(
    not(feature = "framework"),
    doc = "[`ChannelIdExt::edit_overwrite`]: crate#feature-flags"
)]
//!
//! # Examples
//!
//! ```
//! use rda::helpers::overwrites::OverwriteEdit;
//! use rda::model::permissions::Permissions;
//!
//! // The overwrite allows sending messages and denies embedding links.
//! let allow = Permissions::SEND_MESSAGES;
//! let deny = Permissions::EMBED_LINKS;
//!
//! let edit = OverwriteEdit::new()
//!     .deny(Permissions::ATTACH_FILES)
//!     .inherit(Permissions::EMBED_LINKS);
//! let merged = edit.apply(allow, deny);
//!
//! assert_eq!(merged.allow, Permissions::SEND_MESSAGES);
//! assert_eq!(merged.deny, Permissions::ATTACH_FILES);
//! ```

use rda_model::channel::{ChannelPermissionOverwrite, PermissionOverwriteType};
use rda_model::id::marker::GenericMarker;
use rda_model::id::{Id, RoleId, UserId};
use rda_model::permissions::Permissions;

// The request builders the extension traits return; they need the
// framework (the permission preflight and outgoing middleware).
#[cfg(feature = "framework")]
mod request;
#[cfg(feature = "framework")]
pub use self::request::EditOverwrite;

/// Whose overwrite to edit: a role's or a member's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OverwriteTarget {
    /// The overwrite of a role (the guild's ID for `@everyone`).
    Role(RoleId),
    /// The overwrite of one member.
    Member(UserId),
}

impl OverwriteTarget {
    /// Whose overwrite `overwrite` of a channel is; `None` for a kind that
    /// this version of RDA does not know.
    ///
    /// With `OverwriteEdit::from(overwrite)`, which holds what it allows and
    /// denies, an overwrite read from one channel can be set in another.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::helpers::overwrites::{OverwriteEdit, OverwriteTarget};
    /// use rda::model::guild::GuildChannel;
    ///
    /// fn overwrites(channel: &GuildChannel) -> Vec<(OverwriteTarget, OverwriteEdit)> {
    ///     let overwrites = channel.permission_overwrites.iter().flatten();
    ///     overwrites
    ///         .filter_map(|one| Some((OverwriteTarget::of(one)?, one.into())))
    ///         .collect()
    /// }
    /// # let _ = overwrites;
    /// ```
    pub fn of(overwrite: &ChannelPermissionOverwrite) -> Option<Self> {
        match overwrite.kind {
            PermissionOverwriteType::Role => Some(Self::Role(overwrite.id.cast())),
            PermissionOverwriteType::Member => Some(Self::Member(overwrite.id.cast())),
            _ => None,
        }
    }

    /// The overwrite's ID: the role's or the user's.
    pub const fn id(self) -> Id<GenericMarker> {
        match self {
            Self::Role(id) => id.cast(),
            Self::Member(id) => id.cast(),
        }
    }

    /// The overwrite's type.
    // discord: developers/resources/channel.mdx, "Overwrite Object" (type
    // 0 is a role, 1 a member)
    pub const fn kind(self) -> PermissionOverwriteType {
        match self {
            Self::Role(_) => PermissionOverwriteType::Role,
            Self::Member(_) => PermissionOverwriteType::Member,
        }
    }
}

impl From<RoleId> for OverwriteTarget {
    fn from(role: RoleId) -> Self {
        Self::Role(role)
    }
}

impl From<UserId> for OverwriteTarget {
    fn from(user: UserId) -> Self {
        Self::Member(user)
    }
}

/// A change to one permission overwrite: permissions to allow, to deny,
/// and to reset to inherited. Everything it does not mention keeps its
/// current state.
///
/// Each permission ends up in at most one of the three sets: a later call
/// wins, so `.allow(X).deny(X)` denies `X`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[must_use]
pub struct OverwriteEdit {
    allow: Permissions,
    deny: Permissions,
    inherit: Permissions,
}

impl OverwriteEdit {
    /// An edit that changes nothing.
    pub const fn new() -> Self {
        Self {
            allow: Permissions::empty(),
            deny: Permissions::empty(),
            inherit: Permissions::empty(),
        }
    }

    /// Explicitly allows `permissions`.
    pub const fn allow(self, permissions: Permissions) -> Self {
        Self {
            allow: self.allow.union(permissions),
            deny: self.deny.difference(permissions),
            inherit: self.inherit.difference(permissions),
        }
    }

    /// Explicitly denies `permissions`.
    pub const fn deny(self, permissions: Permissions) -> Self {
        Self {
            allow: self.allow.difference(permissions),
            deny: self.deny.union(permissions),
            inherit: self.inherit.difference(permissions),
        }
    }

    /// Removes `permissions` from the overwrite, so they are inherited
    /// from the guild-level roles again (the neutral setting in the
    /// Discord client).
    pub const fn inherit(self, permissions: Permissions) -> Self {
        Self {
            allow: self.allow.difference(permissions),
            deny: self.deny.difference(permissions),
            inherit: self.inherit.union(permissions),
        }
    }

    /// Whether the edit changes nothing.
    pub const fn is_empty(self) -> bool {
        self.allow.is_empty() && self.deny.is_empty() && self.inherit.is_empty()
    }

    /// Merges the edit into an overwrite that allows `allow` and denies
    /// `deny` (both empty for a target without an overwrite):
    /// `allow' = (allow ∪ A) ∖ D ∖ I` and `deny' = (deny ∪ D) ∖ A ∖ I`,
    /// where `A`, `D` and `I` are the edit's sets. Permissions the edit
    /// does not mention keep their state.
    pub const fn apply(self, allow: Permissions, deny: Permissions) -> MergedOverwrite {
        // The three sets are disjoint, so removing everything the edit
        // mentions and adding its allows and denies back is the formula
        // above.
        let changed = self.allow.union(self.deny).union(self.inherit);
        MergedOverwrite {
            allow: allow.difference(changed).union(self.allow),
            deny: deny.difference(changed).union(self.deny),
        }
    }
}

/// An edit that sets everything `overwrite` allows and denies, to give
/// another channel the same.
impl From<&ChannelPermissionOverwrite> for OverwriteEdit {
    fn from(overwrite: &ChannelPermissionOverwrite) -> Self {
        Self::new().allow(overwrite.allow).deny(overwrite.deny)
    }
}

/// An overwrite's allow and deny sets after an [`OverwriteEdit`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct MergedOverwrite {
    /// The permissions the overwrite allows.
    pub allow: Permissions,
    /// The permissions the overwrite denies.
    pub deny: Permissions,
}

impl MergedOverwrite {
    /// Whether the overwrite allows and denies nothing, so it has no
    /// effect and can be removed.
    pub const fn is_empty(self) -> bool {
        self.allow.is_empty() && self.deny.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEND: Permissions = Permissions::SEND_MESSAGES;
    const EMBED: Permissions = Permissions::EMBED_LINKS;
    const ATTACH: Permissions = Permissions::ATTACH_FILES;
    const VIEW: Permissions = Permissions::VIEW_CHANNEL;

    #[test]
    fn edits_merge_with_what_the_overwrite_has() {
        let merged = OverwriteEdit::new()
            .allow(SEND)
            .deny(EMBED)
            .inherit(ATTACH)
            .apply(VIEW | ATTACH, EMBED | SEND);
        assert_eq!(merged.allow, VIEW | SEND, "untouched allows stay");
        assert_eq!(merged.deny, EMBED);
    }

    #[test]
    fn the_last_call_for_a_permission_wins() {
        let edit = OverwriteEdit::new().allow(SEND).deny(SEND);
        assert_eq!(edit.apply(SEND, Permissions::empty()).deny, SEND);
        let edit = OverwriteEdit::new().deny(SEND | EMBED).inherit(EMBED);
        assert_eq!(edit.apply(Permissions::empty(), EMBED).deny, SEND);
        assert!(OverwriteEdit::new().is_empty());
        assert!(!edit.is_empty());
    }

    #[test]
    fn inheriting_everything_empties_the_overwrite() {
        let merged = OverwriteEdit::new()
            .inherit(SEND | EMBED)
            .apply(SEND, EMBED);
        assert!(merged.is_empty());
    }

    #[test]
    fn targets_carry_their_id_and_type() {
        let role = OverwriteTarget::from(RoleId::new(5).unwrap());
        assert_eq!(role.id().get(), 5);
        assert_eq!(role.kind(), PermissionOverwriteType::Role);
        let member = OverwriteTarget::from(UserId::new(6).unwrap());
        assert_eq!(member.kind(), PermissionOverwriteType::Member);
    }
}
