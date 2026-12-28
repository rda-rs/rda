//! Cached guild members.

use std::sync::Arc;

use rda_model::cdn::CdnUrl;
use rda_model::flags::MemberFlags;
use rda_model::format::{Mention, Mentionable};
use rda_model::gateway::{GuildMemberAdd, GuildMemberUpdate};
use rda_model::guild::GuildMember;
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::image_hash::ImageHash;
use rda_model::permissions::MemberView;
use rda_model::str::Str;
use rda_model::timestamp::Timestamp;
use rda_model::user::User;

use crate::user::UserEntry;

/// A cached guild member: the member's guild-specific data, plus a shared
/// handle to its user (users are kept once for all guilds, so an update to
/// a user shows in every membership).
///
/// Which members are cached is decided by the
/// [`MemberPolicy`](crate::MemberPolicy); by default only the bot's own.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CachedMember {
    /// The member's user ID.
    pub user_id: UserId,
    /// The member's nickname in the guild.
    pub nick: Option<Str>,
    /// The member's guild avatar.
    pub avatar: Option<ImageHash>,
    /// The member's roles, without the @everyone role. A role deleted since
    /// the member's last event can still be listed (not for the bot itself):
    /// the guild no longer has it, and lookups and permission checks skip it.
    pub roles: Box<[RoleId]>,
    /// When the member joined; `None` for a member invited as a guest, which
    /// has no join time, or when Discord left it out of an update to a
    /// member the cache did not have.
    pub joined_at: Option<Timestamp>,
    /// When the member started boosting the guild.
    pub premium_since: Option<Timestamp>,
    /// Until when the member is timed out. A past time means no timeout.
    pub communication_disabled_until: Option<Timestamp>,
    /// Whether the member has not yet passed the guild's membership
    /// screening.
    pub pending: bool,
    /// Whether the member is deafened in voice channels.
    pub deaf: bool,
    /// Whether the member is muted in voice channels.
    pub mute: bool,
    /// The member's flags.
    pub flags: MemberFlags,
    pub(crate) user: Arc<UserEntry>,
}

impl rda_model::guild::MemberData for CachedMember {
    fn id(&self) -> UserId {
        self.user_id
    }

    fn roles(&self) -> &[RoleId] {
        &self.roles
    }

    fn nick(&self) -> Option<&str> {
        self.nick.as_deref()
    }

    fn joined_at(&self) -> Option<Timestamp> {
        self.joined_at
    }

    fn communication_disabled_until(&self) -> Option<Timestamp> {
        self.communication_disabled_until
    }

    /// The nickname, borrowed; otherwise the user's display name or
    /// username, copied from the shared user.
    fn display_name(&self) -> std::borrow::Cow<'_, str> {
        match &self.nick {
            Some(nick) => std::borrow::Cow::Borrowed(nick),
            None => std::borrow::Cow::Owned(self.user().display_name().to_owned()),
        }
    }

    fn avatar(&self) -> Option<&ImageHash> {
        self.avatar.as_ref()
    }

    fn display_avatar_url(&self, guild: GuildId) -> CdnUrl {
        match &self.avatar {
            Some(hash) => CdnUrl::guild_member_avatar(guild, self.user_id, hash),
            None => self.user().display_avatar_url(),
        }
    }

    fn premium_since(&self) -> Option<Timestamp> {
        self.premium_since
    }

    fn is_pending(&self) -> bool {
        self.pending
    }
}

impl From<&CachedMember> for UserId {
    /// The ID of the member's user.
    fn from(member: &CachedMember) -> Self {
        member.user_id
    }
}

impl Mentionable for CachedMember {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}

impl CachedMember {
    /// The member's mention, `<@id>`, by [`user_id`](Self::user_id).
    /// Discord shows it with the member's server nickname.
    pub fn mention(&self) -> Mention {
        self.user_id.mention()
    }

    /// The member's user, as last seen in any guild. A member that is the
    /// [old value](crate::OldValue::Member) of an event keeps the user from
    /// before the event.
    pub fn user(&self) -> Arc<User> {
        self.user.user()
    }

    /// Which of the member's names is exactly `name`; the first if several
    /// are.
    #[inline]
    pub(crate) fn name_kind(&self, name: &str) -> Option<NameKind> {
        self.user.read(|user| {
            if user.username.as_ref() == name {
                Some(NameKind::Username)
            } else if self.nick.as_deref() == Some(name) {
                Some(NameKind::Nickname)
            } else if user.global_name.as_deref() == Some(name) {
                Some(NameKind::GlobalName)
            } else {
                None
            }
        })
    }

    /// This member with `user`, which later changes of the shared user do
    /// not reach.
    pub(crate) fn frozen(&self, user: Arc<User>) -> Self {
        Self {
            user: UserEntry::frozen(user),
            ..self.clone()
        }
    }

    /// The member as the permission computation sees it, without a voice
    /// channel: add one with [`MemberView::in_voice`] when it matters
    /// ([`Cache::current_permissions_in`](crate::Cache::current_permissions_in)
    /// does so for the bot).
    pub fn view(&self) -> MemberView<'_> {
        MemberView::new(self.user_id, &self.roles)
            .timed_out_until(self.communication_disabled_until)
    }

    pub(crate) fn from_member(member: &GuildMember, user: Arc<UserEntry>) -> Self {
        Self {
            user_id: member.user.id,
            nick: member.nick.clone(),
            avatar: member.avatar.clone(),
            roles: member.roles.clone().into_boxed_slice(),
            joined_at: member.joined_at,
            premium_since: member.premium_since,
            communication_disabled_until: member.communication_disabled_until,
            pending: member.pending,
            deaf: member.deaf,
            mute: member.mute,
            flags: member.flags,
            user,
        }
    }

    pub(crate) fn from_add(member: &GuildMemberAdd, user: Arc<UserEntry>) -> Self {
        Self {
            user_id: member.user.id,
            nick: member.nick.clone(),
            avatar: member.avatar.clone(),
            roles: member.roles.clone().into_boxed_slice(),
            joined_at: member.joined_at,
            premium_since: member.premium_since,
            communication_disabled_until: member.communication_disabled_until,
            pending: member.pending,
            deaf: member.deaf,
            mute: member.mute,
            flags: member.flags,
            user,
        }
    }

    /// The member after `update`. `joined_at`, `deaf`, `mute`, `pending`
    /// and `flags` are kept from `old` when the update leaves them out
    /// (false and no flags if there is no `old`).
    pub(crate) fn from_update(
        update: &GuildMemberUpdate,
        old: Option<&Self>,
        user: Arc<UserEntry>,
    ) -> Self {
        Self {
            user_id: update.user.id,
            nick: update.nick.clone(),
            avatar: update.avatar.clone(),
            roles: update.roles.clone().into_boxed_slice(),
            joined_at: update
                .joined_at
                .or_else(|| old.and_then(|old| old.joined_at)),
            premium_since: update.premium_since,
            communication_disabled_until: update.communication_disabled_until,
            pending: update
                .pending
                .unwrap_or_else(|| old.is_some_and(|old| old.pending)),
            deaf: update
                .deaf
                .unwrap_or_else(|| old.is_some_and(|old| old.deaf)),
            mute: update
                .mute
                .unwrap_or_else(|| old.is_some_and(|old| old.mute)),
            flags: update
                .flags
                .unwrap_or_else(|| old.map_or(MemberFlags::empty(), |old| old.flags)),
            user,
        }
    }
}

/// The kinds of name a member has, in the order a lookup by name prefers
/// them.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum NameKind {
    Username,
    Nickname,
    GlobalName,
}

/// A member of a thread, as the cache keeps it with
/// [`CachePolicy::thread_members`](crate::CachePolicy::thread_members) on.
/// The member's guild data is not repeated here; see
/// [`GuildCache::member`](crate::GuildCache::member).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CachedThreadMember {
    /// The thread.
    pub thread_id: ChannelId,
    /// The member's user ID.
    pub user_id: UserId,
    /// When the user last joined the thread.
    pub join_timestamp: Timestamp,
    /// The membership's flags (notification settings), as Discord's raw
    /// bit field.
    pub flags: i64,
}
