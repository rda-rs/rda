//! Computing a member's permissions in a guild and in a channel.
//!
//! The computation is a pure function over plain data views: the cache, an
//! interaction payload or a test fixture implements [`GuildView`], the caller
//! describes the member with a [`MemberView`], and [`permissions_in`] returns
//! what the member may do in a channel. When the data needed for an exact
//! answer is missing, the result is [`ChannelPermissions::Unknown`], never an
//! empty set: "we don't know" and "not allowed" are different answers.
//!
//! # Rules
//!
//! The order follows Discord's documented hierarchy:
//!
//! 1. The guild owner has every permission.
//! 2. Base permissions are the `@everyone` role's permissions combined with
//!    the member's roles. Role IDs the guild no longer has are ignored.
//! 3. `ADMINISTRATOR` grants every permission and skips the overwrites.
//! 4. Channel overwrites apply in order: `@everyone`, then all of the
//!    member's roles together (denies first, then allows), then the member.
//!    A thread uses its parent channel's overwrites.
//! 5. A member in timeout keeps only `VIEW_CHANNEL` and
//!    `READ_MESSAGE_HISTORY`, checked against the time passed in, so the
//!    result is right even if the timeout has just ended.
//! 6. Implicit rules: no `VIEW_CHANNEL` means no permissions; without the
//!    send permission (`SEND_MESSAGES`, or `SEND_MESSAGES_IN_THREADS` in a
//!    thread) the permissions that depend on sending are dropped; without
//!    `CONNECT` the voice permissions of a voice or stage channel are
//!    dropped; a private thread needs membership or `MANAGE_THREADS`; a
//!    locked thread needs `MANAGE_THREADS` to send; and permissions that
//!    belong only to other channel types are cleared.
//!
//! # Examples
//!
//! ```
//! use rda_model::channel::ChannelType;
//! use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
//! use rda_model::permissions::{
//!     ChannelPermissions, ChannelView, GuildView, MemberView, Permissions, VisibleChannel,
//!     permissions_in,
//! };
//! use rda_base::time::Wall;
//!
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
//!         // Only @everyone, whose ID is the guild ID.
//!         (role.get() == 1).then_some(Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES)
//!     }
//!     fn channel(&self, channel: ChannelId) -> Option<ChannelView<'_>> {
//!         Some(ChannelView::Visible(VisibleChannel::new(ChannelType::GuildText, &[])))
//!     }
//! }
//!
//! let member = MemberView::new(UserId::new(5).unwrap(), &[]);
//! let channel = ChannelId::new(10).unwrap();
//! let ChannelPermissions::Known(permissions) =
//!     permissions_in(&Guild, &member, channel, Wall::from_unix_millis(0))
//! else {
//!     panic!("everything needed is known");
//! };
//! assert!(permissions.contains(Permissions::SEND_MESSAGES));
//! ```

use rda_base::time::Wall;

use super::Permissions;
use crate::channel::{ChannelPermissionOverwrite, ChannelType, PermissionOverwriteType};
use crate::id::{ChannelId, GuildId, RoleId, UserId};
use crate::timestamp::Timestamp;

/// The result of a permission computation.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChannelPermissions {
    /// The member's exact permissions.
    Known(Permissions),
    /// The permissions cannot be computed from the data at hand.
    ///
    /// Treat this as "ask Discord", not as "denied": a check that grants
    /// authority must fail closed, and a check that only avoids a doomed
    /// request should still send it.
    Unknown(UnknownReason),
}

impl ChannelPermissions {
    /// The permissions, if they are known.
    pub const fn known(self) -> Option<Permissions> {
        match self {
            Self::Known(permissions) => Some(permissions),
            Self::Unknown(_) => None,
        }
    }

    /// `Some(true)` if every permission in `required` is known to be
    /// granted, `Some(false)` if at least one is known to be missing, `None`
    /// if the permissions are unknown.
    pub const fn contains(self, required: Permissions) -> Option<bool> {
        match self {
            Self::Known(permissions) => Some(permissions.contains(required)),
            Self::Unknown(_) => None,
        }
    }
}

/// Why permissions could not be computed.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum UnknownReason {
    /// Discord hides the channel's details from the bot (it lacks
    /// `VIEW_CHANNEL`), so its overwrites are not real.
    Obfuscated,
    /// The channel is not known.
    ChannelMissing,
    /// The channel is a thread whose parent channel is not known.
    ParentMissing,
    /// The guild's `@everyone` role is not known.
    RolesMissing,
    /// The channel is a private thread, the member lacks `MANAGE_THREADS`,
    /// and whether the member joined the thread is not known.
    ThreadMembershipMissing,
    /// The member lacks `VIEW_CHANNEL` in the voice channel they are
    /// connected to, after somebody moved them there. Being connected makes
    /// the channel visible to them, but Discord does not say which other
    /// permissions count then.
    HiddenButConnected,
    /// The member is not known. Not produced by [`permissions_in`]; for
    /// callers that look the member up first.
    MemberMissing,
    /// The guild's data is incomplete or out of date (still loading,
    /// unavailable or suspected stale). Not produced by [`permissions_in`];
    /// for callers that know the state of their data.
    GuildNotReady,
}

/// Read access to the guild data a permission computation needs.
///
/// Implemented by the cache, by interaction payload data and by test
/// fixtures. Each method answers from one consistent snapshot of the guild
/// where possible; mixing versions can give results that were never true.
pub trait GuildView {
    /// The guild's ID. The `@everyone` role has the same ID.
    fn id(&self) -> GuildId;

    /// The guild owner's user ID, if known. When it is not known the owner
    /// is treated like any other member, which can only under-report.
    fn owner_id(&self) -> Option<UserId>;

    /// The permissions of role `role`, or `None` if the guild has no such
    /// role (or it is not known).
    fn role_permissions(&self, role: RoleId) -> Option<Permissions>;

    /// The channel or thread `channel`, or `None` if it is not known.
    fn channel(&self, channel: ChannelId) -> Option<ChannelView<'_>>;

    /// Whether `user` joined thread `thread`: `None` if not known.
    ///
    /// Only asked for private threads when the member lacks
    /// `MANAGE_THREADS`. The default knows nothing.
    fn is_thread_member(&self, thread: ChannelId, user: UserId) -> Option<bool> {
        let _ = (thread, user);
        None
    }

    /// Role `role` with its position and name, for the role hierarchy
    /// checks of the [preflight](super::preflight) functions; `None` if the
    /// guild has no such role or it is not known.
    ///
    /// The default knows no role, which makes every check that compares
    /// roles [`Unknown`](super::Preflight::Unknown) rather than wrong;
    /// [`permissions_in`] does not use it.
    fn role(&self, role: RoleId) -> Option<super::RoleView<'_>> {
        let _ = role;
        None
    }

    /// Whether the view knows every role the guild has, so a role it does
    /// not have was deleted. The role hierarchy checks then skip such a
    /// role of the bot or the acting member (Discord may leave a deleted
    /// role on its members for a while) instead of giving no answer.
    ///
    /// The default is `false`: an unknown role may exist, and skipping it
    /// could rank the member too low.
    fn has_all_roles(&self) -> bool {
        false
    }
}

/// A channel as seen by the permission computation.
#[derive(Copy, Clone, Debug)]
#[non_exhaustive]
pub enum ChannelView<'a> {
    /// A channel whose details are real.
    Visible(VisibleChannel<'a>),
    /// A channel Discord sent with obfuscated details, because the bot
    /// cannot view it. Its permissions are always unknown.
    Obfuscated,
}

/// The parts of a channel the permission computation reads.
#[derive(Copy, Clone, Debug)]
#[non_exhaustive]
pub struct VisibleChannel<'a> {
    /// The channel type.
    pub kind: ChannelType,
    /// The channel's permission overwrites. Ignored for threads, which use
    /// their parent's.
    pub overwrites: &'a [ChannelPermissionOverwrite],
    /// For a thread: its parent channel.
    pub parent_id: Option<ChannelId>,
    /// For a thread: whether it is locked (only members with
    /// `MANAGE_THREADS` can unarchive it or send in it).
    pub locked: bool,
}

impl<'a> VisibleChannel<'a> {
    /// A channel of type `kind` with `overwrites`; for a thread, set the
    /// parent with [`thread_of`](Self::thread_of).
    pub const fn new(kind: ChannelType, overwrites: &'a [ChannelPermissionOverwrite]) -> Self {
        Self {
            kind,
            overwrites,
            parent_id: None,
            locked: false,
        }
    }

    /// Sets the parent channel of a thread.
    #[must_use]
    pub const fn thread_of(mut self, parent: ChannelId) -> Self {
        self.parent_id = Some(parent);
        self
    }

    /// Marks a thread as locked.
    #[must_use]
    pub const fn locked(mut self, locked: bool) -> Self {
        self.locked = locked;
        self
    }
}

/// The member whose permissions are computed.
#[derive(Copy, Clone, Debug)]
#[non_exhaustive]
pub struct MemberView<'a> {
    /// The member's user ID.
    pub user_id: UserId,
    /// The member's role IDs (without `@everyone`, which every member has).
    pub roles: &'a [RoleId],
    /// When the member's timeout ends, if they have one.
    pub communication_disabled_until: Option<Timestamp>,
    /// The voice channel the member is connected to, if any.
    pub voice_channel: Option<ChannelId>,
}

impl<'a> MemberView<'a> {
    /// Member `user_id` with `roles`, not in timeout and not in voice.
    pub const fn new(user_id: UserId, roles: &'a [RoleId]) -> Self {
        Self {
            user_id,
            roles,
            communication_disabled_until: None,
            voice_channel: None,
        }
    }

    /// Sets when the member's timeout ends.
    #[must_use]
    pub const fn timed_out_until(mut self, until: Option<Timestamp>) -> Self {
        self.communication_disabled_until = until;
        self
    }

    /// Sets the voice channel the member is connected to.
    #[must_use]
    pub const fn in_voice(mut self, channel: Option<ChannelId>) -> Self {
        self.voice_channel = channel;
        self
    }

    fn timed_out(&self, now: Wall) -> bool {
        self.communication_disabled_until
            .is_some_and(|until| until.as_unix_millis() > now.as_unix_millis())
    }
}

// discord: developers/topics/permissions.mdx, "Implicit Permissions"
/// Dropped when the member cannot send messages.
const SEND_DEPENDENT: Permissions = Permissions::MENTION_EVERYONE
    .union(Permissions::SEND_TTS_MESSAGES)
    .union(Permissions::ATTACH_FILES)
    .union(Permissions::EMBED_LINKS);

// discord: developers/topics/permissions.mdx, "Implicit Permissions" (voice
// permissions and MANAGE_CHANNELS; SET_VOICE_CHANNEL_STATUS is handled apart)
/// Dropped in a voice or stage channel when the member cannot connect.
const CONNECT_DEPENDENT: Permissions = Permissions::PRIORITY_SPEAKER
    .union(Permissions::STREAM)
    .union(Permissions::SPEAK)
    .union(Permissions::MUTE_MEMBERS)
    .union(Permissions::DEAFEN_MEMBERS)
    .union(Permissions::MOVE_MEMBERS)
    .union(Permissions::USE_VAD)
    .union(Permissions::REQUEST_TO_SPEAK)
    .union(Permissions::USE_SOUNDBOARD)
    .union(Permissions::USE_EXTERNAL_SOUNDS)
    .union(Permissions::MANAGE_CHANNELS);

// discord: developers/topics/permissions.mdx, "Permissions For Timed Out Members"
/// What a member in timeout keeps.
const TIMEOUT_KEEPS: Permissions =
    Permissions::VIEW_CHANNEL.union(Permissions::READ_MESSAGE_HISTORY);

// discord: developers/topics/permissions.mdx, "Bitwise Permission Flags",
// Channel Type column (T, V, S)
/// Channel permissions for text channels.
const TEXT: Permissions = Permissions::CREATE_INSTANT_INVITE
    .union(Permissions::MANAGE_CHANNELS)
    .union(Permissions::ADD_REACTIONS)
    .union(Permissions::VIEW_CHANNEL)
    .union(Permissions::SEND_MESSAGES)
    .union(Permissions::SEND_TTS_MESSAGES)
    .union(Permissions::MANAGE_MESSAGES)
    .union(Permissions::EMBED_LINKS)
    .union(Permissions::ATTACH_FILES)
    .union(Permissions::READ_MESSAGE_HISTORY)
    .union(Permissions::MENTION_EVERYONE)
    .union(Permissions::USE_EXTERNAL_EMOJIS)
    .union(Permissions::MANAGE_ROLES)
    .union(Permissions::MANAGE_WEBHOOKS)
    .union(Permissions::USE_APPLICATION_COMMANDS)
    .union(Permissions::MANAGE_THREADS)
    .union(Permissions::CREATE_PUBLIC_THREADS)
    .union(Permissions::CREATE_PRIVATE_THREADS)
    .union(Permissions::USE_EXTERNAL_STICKERS)
    .union(Permissions::SEND_MESSAGES_IN_THREADS)
    .union(Permissions::USE_EMBEDDED_ACTIVITIES)
    .union(Permissions::SEND_VOICE_MESSAGES)
    .union(Permissions::SEND_POLLS)
    .union(Permissions::USE_EXTERNAL_APPS)
    .union(Permissions::PIN_MESSAGES)
    .union(Permissions::BYPASS_SLOWMODE);

/// Channel permissions for voice channels (which have text chat).
const VOICE: Permissions = Permissions::CREATE_INSTANT_INVITE
    .union(Permissions::MANAGE_CHANNELS)
    .union(Permissions::ADD_REACTIONS)
    .union(Permissions::PRIORITY_SPEAKER)
    .union(Permissions::STREAM)
    .union(Permissions::VIEW_CHANNEL)
    .union(Permissions::SEND_MESSAGES)
    .union(Permissions::SEND_TTS_MESSAGES)
    .union(Permissions::MANAGE_MESSAGES)
    .union(Permissions::EMBED_LINKS)
    .union(Permissions::ATTACH_FILES)
    .union(Permissions::READ_MESSAGE_HISTORY)
    .union(Permissions::MENTION_EVERYONE)
    .union(Permissions::USE_EXTERNAL_EMOJIS)
    .union(Permissions::CONNECT)
    .union(Permissions::SPEAK)
    .union(Permissions::MUTE_MEMBERS)
    .union(Permissions::DEAFEN_MEMBERS)
    .union(Permissions::MOVE_MEMBERS)
    .union(Permissions::USE_VAD)
    .union(Permissions::MANAGE_ROLES)
    .union(Permissions::MANAGE_WEBHOOKS)
    .union(Permissions::USE_APPLICATION_COMMANDS)
    .union(Permissions::MANAGE_EVENTS)
    .union(Permissions::USE_EXTERNAL_STICKERS)
    .union(Permissions::USE_EMBEDDED_ACTIVITIES)
    .union(Permissions::USE_SOUNDBOARD)
    .union(Permissions::CREATE_EVENTS)
    .union(Permissions::USE_EXTERNAL_SOUNDS)
    .union(Permissions::SEND_VOICE_MESSAGES)
    .union(Permissions::SET_VOICE_CHANNEL_STATUS)
    .union(Permissions::SEND_POLLS)
    .union(Permissions::USE_EXTERNAL_APPS)
    .union(Permissions::BYPASS_SLOWMODE);

/// Channel permissions for stage channels (which have text chat).
const STAGE: Permissions = Permissions::CREATE_INSTANT_INVITE
    .union(Permissions::MANAGE_CHANNELS)
    .union(Permissions::ADD_REACTIONS)
    .union(Permissions::STREAM)
    .union(Permissions::VIEW_CHANNEL)
    .union(Permissions::SEND_MESSAGES)
    .union(Permissions::SEND_TTS_MESSAGES)
    .union(Permissions::MANAGE_MESSAGES)
    .union(Permissions::EMBED_LINKS)
    .union(Permissions::ATTACH_FILES)
    .union(Permissions::READ_MESSAGE_HISTORY)
    .union(Permissions::MENTION_EVERYONE)
    .union(Permissions::USE_EXTERNAL_EMOJIS)
    .union(Permissions::CONNECT)
    .union(Permissions::MUTE_MEMBERS)
    .union(Permissions::MOVE_MEMBERS)
    .union(Permissions::MANAGE_ROLES)
    .union(Permissions::MANAGE_WEBHOOKS)
    .union(Permissions::USE_APPLICATION_COMMANDS)
    .union(Permissions::REQUEST_TO_SPEAK)
    .union(Permissions::MANAGE_EVENTS)
    .union(Permissions::USE_EXTERNAL_STICKERS)
    .union(Permissions::CREATE_EVENTS)
    .union(Permissions::SEND_VOICE_MESSAGES)
    .union(Permissions::SEND_POLLS)
    .union(Permissions::USE_EXTERNAL_APPS)
    .union(Permissions::BYPASS_SLOWMODE);

/// Every permission that applies to some channel type. The rest (banning,
/// managing the guild, ...) are guild-wide and are never cleared by a
/// channel type mask.
const CHANNEL_SCOPED: Permissions = TEXT.union(VOICE).union(STAGE);

/// A member's guild-wide permissions: owner, `@everyone` and role
/// permissions, `ADMINISTRATOR`, and timeout.
///
/// # Errors
///
/// [`UnknownReason::RolesMissing`] when the `@everyone` role is not known.
pub fn guild_permissions(
    guild: &impl GuildView,
    member: &MemberView<'_>,
    now: impl Into<Wall>,
) -> Result<Permissions, UnknownReason> {
    let now = now.into();
    match base(guild, member)? {
        Base::All => Ok(Permissions::all()),
        Base::Roles(base) if member.timed_out(now) => Ok(base & TIMEOUT_KEEPS),
        Base::Roles(base) => Ok(base),
    }
}

/// A member's permissions in channel or thread `channel`.
///
/// `now` is the current wall time (corrected for clock skew), used to check
/// whether the member's timeout is still running.
///
/// Returns [`ChannelPermissions::Unknown`] when the channel is obfuscated,
/// the channel or a thread's parent is not known, the `@everyone` role is
/// not known, or membership of a private thread matters and is not known.
pub fn permissions_in(
    guild: &impl GuildView,
    member: &MemberView<'_>,
    channel: ChannelId,
    now: impl Into<Wall>,
) -> ChannelPermissions {
    let now = now.into();
    match compute(guild, member, channel, now) {
        Ok(permissions) => ChannelPermissions::Known(permissions),
        Err(reason) => ChannelPermissions::Unknown(reason),
    }
}

fn compute(
    guild: &impl GuildView,
    member: &MemberView<'_>,
    channel_id: ChannelId,
    now: Wall,
) -> Result<Permissions, UnknownReason> {
    let channel = visible(guild.channel(channel_id))?;
    let thread = channel.kind.is_thread();
    // A thread inherits its parent's overwrites and channel type rules.
    let overwrites_from = match (thread, channel.parent_id) {
        (false, _) => channel,
        (true, Some(parent)) => visible(guild.channel(parent)).map_err(|reason| match reason {
            UnknownReason::ChannelMissing => UnknownReason::ParentMissing,
            other => other,
        })?,
        (true, None) => return Err(UnknownReason::ParentMissing),
    };

    let Base::Roles(base) = base(guild, member)? else {
        return Ok(Permissions::all());
    };
    let mut permissions = overwrite(base, overwrites_from.overwrites, guild.id(), member);
    if member.timed_out(now) {
        permissions &= TIMEOUT_KEEPS;
    }

    // Implicit rules.
    if !permissions.contains(Permissions::VIEW_CHANNEL) {
        // discord: developers/topics/permissions.mdx, "Channel Visibility"
        return match member.voice_channel {
            Some(connected) if connected == channel_id => Err(UnknownReason::HiddenButConnected),
            _ => Ok(Permissions::empty()),
        };
    }
    let kind = if thread {
        overwrites_from.kind
    } else {
        channel.kind
    };
    permissions -= other_types(kind);
    if thread {
        let manages = permissions.contains(Permissions::MANAGE_THREADS);
        if channel.kind == ChannelType::PrivateThread && !manages {
            match guild.is_thread_member(channel_id, member.user_id) {
                Some(true) => {}
                Some(false) => return Ok(Permissions::empty()),
                None => return Err(UnknownReason::ThreadMembershipMissing),
            }
        }
        if channel.locked && !manages {
            permissions -= Permissions::SEND_MESSAGES_IN_THREADS;
        }
    }
    let send = if thread {
        Permissions::SEND_MESSAGES_IN_THREADS
    } else {
        Permissions::SEND_MESSAGES
    };
    if !permissions.contains(send) {
        permissions -= SEND_DEPENDENT;
    }
    if kind.is_voice_based() && !permissions.contains(Permissions::CONNECT) {
        permissions -= CONNECT_DEPENDENT;
        // discord: developers/topics/permissions.mdx, "Implicit Permissions"
        if member.voice_channel != Some(channel_id) {
            permissions -= Permissions::SET_VOICE_CHANNEL_STATUS;
        }
    }
    Ok(permissions)
}

fn visible(channel: Option<ChannelView<'_>>) -> Result<VisibleChannel<'_>, UnknownReason> {
    match channel {
        Some(ChannelView::Visible(channel)) => Ok(channel),
        Some(ChannelView::Obfuscated) => Err(UnknownReason::Obfuscated),
        None => Err(UnknownReason::ChannelMissing),
    }
}

/// A member's base permissions.
enum Base {
    /// The owner or an administrator: every permission, no overwrites, no
    /// timeout.
    All,
    /// `@everyone` and the member's roles.
    Roles(Permissions),
}

fn base(guild: &impl GuildView, member: &MemberView<'_>) -> Result<Base, UnknownReason> {
    if guild.owner_id() == Some(member.user_id) {
        return Ok(Base::All);
    }
    let everyone: RoleId = guild.id().cast();
    let mut base = guild
        .role_permissions(everyone)
        .ok_or(UnknownReason::RolesMissing)?;
    for role in member.roles {
        // Dangling role IDs (deleted roles still listed on the member) are
        // ignored.
        if let Some(permissions) = guild.role_permissions(*role) {
            base |= permissions;
        }
    }
    if base.contains(Permissions::ADMINISTRATOR) {
        return Ok(Base::All);
    }
    Ok(Base::Roles(base))
}

// discord: developers/topics/permissions.mdx, "Permission Overwrites"
fn overwrite(
    base: Permissions,
    overwrites: &[ChannelPermissionOverwrite],
    guild: GuildId,
    member: &MemberView<'_>,
) -> Permissions {
    let find = |kind: PermissionOverwriteType, id: u64| {
        overwrites
            .iter()
            .find(|overwrite| overwrite.kind == kind && overwrite.id.get() == id)
    };
    let mut permissions = base;
    if let Some(everyone) = find(PermissionOverwriteType::Role, guild.get()) {
        permissions = (permissions - everyone.deny) | everyone.allow;
    }
    let (mut allow, mut deny) = (Permissions::empty(), Permissions::empty());
    for role in member.roles {
        if let Some(overwrite) = find(PermissionOverwriteType::Role, role.get()) {
            allow |= overwrite.allow;
            deny |= overwrite.deny;
        }
    }
    permissions = (permissions - deny) | allow;
    if let Some(own) = find(PermissionOverwriteType::Member, member.user_id.get()) {
        permissions = (permissions - own.deny) | own.allow;
    }
    permissions
}

/// The permissions that belong only to channel types other than `kind`, to
/// clear. Guild-wide permissions and bits RDA does not know are kept. Types
/// without a documented set (categories, directories, unknown types) clear
/// nothing.
fn other_types(kind: ChannelType) -> Permissions {
    let own = match kind {
        ChannelType::GuildText
        | ChannelType::GuildAnnouncement
        | ChannelType::GuildForum
        | ChannelType::GuildMedia => TEXT,
        ChannelType::GuildVoice => VOICE,
        ChannelType::GuildStageVoice => STAGE,
        _ => return Permissions::empty(),
    };
    CHANNEL_SCOPED.difference(own)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const GUILD: u64 = 1;
    const OWNER: u64 = 2;
    const USER: u64 = 3;
    const MODS: u64 = 10;
    const MUTED: u64 = 11;
    const TEXT_CHANNEL: u64 = 100;
    const VOICE_CHANNEL: u64 = 101;
    const STAGE_CHANNEL: u64 = 102;
    const THREAD: u64 = 103;
    const PRIVATE_THREAD: u64 = 104;
    const HIDDEN: u64 = 105;
    const ORPHAN_THREAD: u64 = 106;
    const LOCKED_THREAD: u64 = 107;

    fn id<M>(value: u64) -> crate::id::Id<M> {
        crate::id::Id::new(value).unwrap()
    }

    fn overwrite(
        kind: PermissionOverwriteType,
        target: u64,
        allow: Permissions,
        deny: Permissions,
    ) -> ChannelPermissionOverwrite {
        ChannelPermissionOverwrite {
            allow,
            deny,
            id: id::<crate::id::marker::GenericMarker>(target),
            kind,
            extra: None,
        }
    }

    struct Guild {
        roles: HashMap<u64, Permissions>,
        channels: HashMap<
            u64,
            (
                ChannelType,
                Vec<ChannelPermissionOverwrite>,
                Option<u64>,
                bool,
            ),
        >,
        thread_members: Vec<(u64, u64)>,
    }

    impl GuildView for Guild {
        fn id(&self) -> GuildId {
            id(GUILD)
        }
        fn owner_id(&self) -> Option<UserId> {
            Some(id(OWNER))
        }
        fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
            self.roles.get(&role.get()).copied()
        }
        fn channel(&self, channel: ChannelId) -> Option<ChannelView<'_>> {
            if channel.get() == HIDDEN {
                return Some(ChannelView::Obfuscated);
            }
            let (kind, overwrites, parent, locked) = self.channels.get(&channel.get())?;
            let mut view = VisibleChannel::new(*kind, overwrites).locked(*locked);
            if let Some(parent) = parent {
                view = view.thread_of(id(*parent));
            }
            Some(ChannelView::Visible(view))
        }
        fn is_thread_member(&self, thread: ChannelId, user: UserId) -> Option<bool> {
            Some(self.thread_members.contains(&(thread.get(), user.get())))
        }
    }

    fn everyone() -> Permissions {
        Permissions::VIEW_CHANNEL
            | Permissions::SEND_MESSAGES
            | Permissions::SEND_MESSAGES_IN_THREADS
            | Permissions::EMBED_LINKS
            | Permissions::ATTACH_FILES
            | Permissions::READ_MESSAGE_HISTORY
            | Permissions::CONNECT
            | Permissions::SPEAK
            | Permissions::CHANGE_NICKNAME
    }

    fn guild() -> Guild {
        use PermissionOverwriteType::{Member, Role};
        let none = Permissions::empty();
        let roles = HashMap::from([
            (GUILD, everyone()),
            (
                MODS,
                Permissions::MANAGE_MESSAGES
                    | Permissions::MANAGE_THREADS
                    | Permissions::KICK_MEMBERS,
            ),
            (MUTED, none),
        ]);
        let text_overwrites = vec![
            overwrite(Role, GUILD, none, Permissions::SEND_MESSAGES),
            overwrite(Role, MODS, Permissions::SEND_MESSAGES, none),
            overwrite(
                Role,
                MUTED,
                none,
                Permissions::SEND_MESSAGES | Permissions::ADD_REACTIONS,
            ),
        ];
        let channels = HashMap::from([
            (
                TEXT_CHANNEL,
                (ChannelType::GuildText, text_overwrites, None, false),
            ),
            (
                VOICE_CHANNEL,
                (
                    ChannelType::GuildVoice,
                    vec![overwrite(Member, USER, none, Permissions::CONNECT)],
                    None,
                    false,
                ),
            ),
            (
                STAGE_CHANNEL,
                (ChannelType::GuildStageVoice, vec![], None, false),
            ),
            (
                THREAD,
                (ChannelType::PublicThread, vec![], Some(TEXT_CHANNEL), false),
            ),
            (
                PRIVATE_THREAD,
                (
                    ChannelType::PrivateThread,
                    vec![],
                    Some(TEXT_CHANNEL),
                    false,
                ),
            ),
            (
                ORPHAN_THREAD,
                (ChannelType::PublicThread, vec![], Some(999), false),
            ),
            (
                LOCKED_THREAD,
                (ChannelType::PublicThread, vec![], Some(TEXT_CHANNEL), true),
            ),
        ]);
        Guild {
            roles,
            channels,
            thread_members: vec![],
        }
    }

    const NOW: Wall = Wall::from_unix_millis(1_000_000);

    fn known(guild: &Guild, member: &MemberView<'_>, channel: u64) -> Permissions {
        match permissions_in(guild, member, id(channel), NOW) {
            ChannelPermissions::Known(permissions) => permissions,
            other => panic!("expected known permissions, got {other:?}"),
        }
    }

    #[test]
    fn owners_and_administrators_have_everything() {
        let mut guild = guild();
        assert_eq!(
            known(&guild, &MemberView::new(id(OWNER), &[]), TEXT_CHANNEL),
            Permissions::all()
        );
        guild.roles.insert(MUTED, Permissions::ADMINISTRATOR);
        let admin = [id(MUTED)];
        let member = MemberView::new(id(USER), &admin)
            .timed_out_until(Timestamp::from_unix_millis(2_000_000));
        assert_eq!(
            known(&guild, &member, TEXT_CHANNEL),
            Permissions::all(),
            "overwrites and timeout skipped"
        );
    }

    #[test]
    fn overwrites_apply_everyone_then_roles_together_then_member() {
        let guild = guild();
        let plain = MemberView::new(id(USER), &[]);
        let text = known(&guild, &plain, TEXT_CHANNEL);
        assert!(!text.contains(Permissions::SEND_MESSAGES), "@everyone deny");
        assert!(
            !text.intersects(Permissions::EMBED_LINKS | Permissions::ATTACH_FILES),
            "send-dependent dropped"
        );
        assert!(
            text.contains(Permissions::CHANGE_NICKNAME),
            "guild-wide permissions survive the mask"
        );
        assert!(
            !text.intersects(Permissions::CONNECT | Permissions::SPEAK),
            "voice-only permissions cleared"
        );

        // A role allow beats another role's deny, whatever the role order.
        let both = [id(MUTED), id(MODS)];
        let text = known(&guild, &MemberView::new(id(USER), &both), TEXT_CHANNEL);
        assert!(text.contains(Permissions::SEND_MESSAGES | Permissions::EMBED_LINKS));
        assert!(!text.contains(Permissions::ADD_REACTIONS));
    }

    #[test]
    fn dangling_roles_are_ignored_and_a_missing_everyone_role_is_unknown() {
        let mut guild = guild();
        let dangling = [id(12345)];
        assert!(
            known(&guild, &MemberView::new(id(USER), &dangling), STAGE_CHANNEL)
                .contains(Permissions::VIEW_CHANNEL)
        );
        guild.roles.remove(&GUILD);
        assert_eq!(
            permissions_in(
                &guild,
                &MemberView::new(id(USER), &[]),
                id(STAGE_CHANNEL),
                NOW
            ),
            ChannelPermissions::Unknown(UnknownReason::RolesMissing)
        );
    }

    #[test]
    fn timeouts_keep_only_view_and_history_while_they_run() {
        let guild = guild();
        let until = Timestamp::from_unix_millis(NOW.as_unix_millis() + 1);
        let member = MemberView::new(id(USER), &[]).timed_out_until(until);
        assert_eq!(
            known(&guild, &member, STAGE_CHANNEL),
            Permissions::VIEW_CHANNEL | Permissions::READ_MESSAGE_HISTORY
        );
        assert_eq!(
            guild_permissions(&guild, &member, NOW),
            Ok(Permissions::VIEW_CHANNEL | Permissions::READ_MESSAGE_HISTORY)
        );
        let ended = MemberView::new(id(USER), &[])
            .timed_out_until(Timestamp::from_unix_millis(NOW.as_unix_millis()));
        assert!(
            known(&guild, &ended, STAGE_CHANNEL).contains(Permissions::CONNECT),
            "an ended timeout counts for nothing"
        );
    }

    #[test]
    fn without_view_channel_nothing_is_allowed() {
        let mut guild = guild();
        guild
            .roles
            .insert(GUILD, everyone() - Permissions::VIEW_CHANNEL);
        assert_eq!(
            known(&guild, &MemberView::new(id(USER), &[]), STAGE_CHANNEL),
            Permissions::empty()
        );
    }

    #[test]
    fn voice_permissions_need_connect_but_text_chat_does_not() {
        let guild = guild();
        let member = MemberView::new(id(USER), &[]);
        let voice = known(&guild, &member, VOICE_CHANNEL);
        assert!(!voice.intersects(Permissions::CONNECT | Permissions::SPEAK));
        assert!(
            voice.contains(Permissions::SEND_MESSAGES | Permissions::EMBED_LINKS),
            "voice text chat"
        );
        let other = MemberView::new(id(OWNER + 100), &[]);
        assert!(
            known(&guild, &other, VOICE_CHANNEL)
                .contains(Permissions::CONNECT | Permissions::SPEAK)
        );
        let stage = known(&guild, &other, STAGE_CHANNEL);
        assert!(
            stage.contains(Permissions::CONNECT) && !stage.contains(Permissions::SPEAK),
            "SPEAK is not a stage permission"
        );
    }

    #[test]
    fn threads_use_the_parent_and_their_own_send_gate() {
        let mut guild = guild();
        let member = MemberView::new(id(USER), &[]);
        let thread = known(&guild, &member, THREAD);
        assert!(
            thread.contains(Permissions::SEND_MESSAGES_IN_THREADS | Permissions::EMBED_LINKS),
            "the parent's SEND_MESSAGES deny does not gate threads"
        );
        assert_eq!(
            known(&guild, &member, PRIVATE_THREAD),
            Permissions::empty(),
            "not a member"
        );
        guild.thread_members.push((PRIVATE_THREAD, USER));
        assert!(known(&guild, &member, PRIVATE_THREAD).contains(Permissions::VIEW_CHANNEL));
        let mods = [id(MODS)];
        let moderator = MemberView::new(id(USER + 1), &mods);
        assert!(
            known(&guild, &moderator, PRIVATE_THREAD).contains(Permissions::VIEW_CHANNEL),
            "MANAGE_THREADS sees every private thread"
        );

        let locked = known(&guild, &member, LOCKED_THREAD);
        assert!(
            !locked.intersects(Permissions::SEND_MESSAGES_IN_THREADS | Permissions::EMBED_LINKS)
        );
        assert!(
            known(&guild, &moderator, LOCKED_THREAD)
                .contains(Permissions::SEND_MESSAGES_IN_THREADS)
        );
    }

    #[test]
    fn missing_data_is_unknown_never_denied() {
        let guild = guild();
        let member = MemberView::new(id(USER), &[]);
        let unknown = |channel| permissions_in(&guild, &member, id(channel), NOW);
        assert_eq!(
            unknown(HIDDEN),
            ChannelPermissions::Unknown(UnknownReason::Obfuscated)
        );
        assert_eq!(
            unknown(999),
            ChannelPermissions::Unknown(UnknownReason::ChannelMissing)
        );
        assert_eq!(
            unknown(ORPHAN_THREAD),
            ChannelPermissions::Unknown(UnknownReason::ParentMissing)
        );
        assert_eq!(
            unknown(ORPHAN_THREAD).contains(Permissions::VIEW_CHANNEL),
            None
        );
    }

    #[test]
    fn unknown_permission_bits_survive() {
        let mut guild = guild();
        let future = Permissions::from_bits_retain(1 << 60);
        guild.roles.insert(GUILD, everyone() | future);
        assert!(known(&guild, &MemberView::new(id(USER), &[]), TEXT_CHANNEL).contains(future));
    }

    #[test]
    fn a_member_overwrite_goes_over_every_role() {
        use PermissionOverwriteType::{Member, Role};
        let mut guild = guild();
        let none = Permissions::empty();
        let send = Permissions::SEND_MESSAGES;
        let history = Permissions::READ_MESSAGE_HISTORY;
        let overwrites = &mut guild.channels.get_mut(&TEXT_CHANNEL).unwrap().1;
        // First in the list: the order of the list does not matter.
        overwrites.insert(0, overwrite(Member, USER, send, history));
        // An overwrite of a role is not one of the member with the same ID.
        overwrites.insert(0, overwrite(Role, USER, none, Permissions::VIEW_CHANNEL));
        let muted = [id(MUTED)];
        let own = known(&guild, &MemberView::new(id(USER), &muted), TEXT_CHANNEL);
        assert!(own.contains(send) && !own.contains(history));
        let other = known(&guild, &MemberView::new(id(USER + 1), &muted), TEXT_CHANNEL);
        assert!(!other.contains(send) && other.contains(history));
    }

    #[test]
    fn without_connect_only_who_is_connected_may_set_the_status() {
        let mut guild = guild();
        let status = Permissions::SET_VOICE_CHANNEL_STATUS;
        guild
            .roles
            .insert(GUILD, everyone() | status | Permissions::MANAGE_CHANNELS);
        let member = MemberView::new(id(USER), &[]);
        let outside = known(&guild, &member, VOICE_CHANNEL);
        assert!(!outside.intersects(status | Permissions::MANAGE_CHANNELS));
        let inside = member.in_voice(Some(id(VOICE_CHANNEL)));
        let connected = known(&guild, &inside, VOICE_CHANNEL);
        assert!(connected.contains(status));
        assert!(!connected.contains(Permissions::MANAGE_CHANNELS));
        let elsewhere = member.in_voice(Some(id(STAGE_CHANNEL)));
        assert!(!known(&guild, &elsewhere, VOICE_CHANNEL).contains(status));

        // Moved into a channel they do not see.
        guild
            .roles
            .insert(GUILD, everyone() - Permissions::VIEW_CHANNEL);
        assert!(known(&guild, &member, VOICE_CHANNEL).is_empty());
        assert_eq!(
            permissions_in(&guild, &inside, id(VOICE_CHANNEL), NOW),
            ChannelPermissions::Unknown(UnknownReason::HiddenButConnected)
        );
    }

    #[test]
    fn a_timed_out_moderator_does_not_see_private_threads() {
        let guild = guild();
        let mods = [id(MODS)];
        let member = MemberView::new(id(USER), &mods)
            .timed_out_until(Timestamp::from_unix_millis(NOW.as_unix_millis() + 1));
        assert_eq!(
            known(&guild, &member, PRIVATE_THREAD),
            Permissions::empty(),
            "a timeout takes MANAGE_THREADS away"
        );
    }

    #[test]
    fn a_private_thread_is_unknown_without_its_member_list() {
        struct NoMembers(Guild);
        impl GuildView for NoMembers {
            fn id(&self) -> GuildId {
                self.0.id()
            }
            fn owner_id(&self) -> Option<UserId> {
                None
            }
            fn role_permissions(&self, role: RoleId) -> Option<Permissions> {
                self.0.role_permissions(role)
            }
            fn channel(&self, channel: ChannelId) -> Option<ChannelView<'_>> {
                self.0.channel(channel)
            }
        }
        let guild = NoMembers(guild());
        let in_thread =
            |member: &MemberView<'_>| permissions_in(&guild, member, id(PRIVATE_THREAD), NOW);
        assert_eq!(
            in_thread(&MemberView::new(id(USER), &[])),
            ChannelPermissions::Unknown(UnknownReason::ThreadMembershipMissing)
        );
        let mods = [id(MODS)];
        assert!(
            in_thread(&MemberView::new(id(USER), &mods))
                .known()
                .is_some(),
            "MANAGE_THREADS needs no membership"
        );
    }

    #[test]
    fn categories_keep_the_permissions_of_every_channel_type() {
        let mut guild = guild();
        guild.channels.insert(
            TEXT_CHANNEL,
            (ChannelType::GuildCategory, vec![], None, false),
        );
        let category = known(&guild, &MemberView::new(id(USER), &[]), TEXT_CHANNEL);
        assert_eq!(category, everyone());
    }

    /// The algorithm of Discord's documentation, line by line.
    // discord: developers/topics/permissions.mdx, "Permission Overwrites"
    fn documented(guild: &Guild, member: &MemberView<'_>) -> Permissions {
        if guild.owner_id() == Some(member.user_id) {
            return Permissions::all();
        }
        let mut permissions = guild.roles[&GUILD];
        for role in member.roles {
            permissions |= guild.roles[&role.get()];
        }
        if permissions.contains(Permissions::ADMINISTRATOR) {
            return Permissions::all();
        }
        let of = |target: u64| {
            guild.channels[&TEXT_CHANNEL]
                .1
                .iter()
                .find(move |o| o.id.get() == target)
        };
        if let Some(everyone) = of(GUILD) {
            permissions = permissions & !everyone.deny | everyone.allow;
        }
        let (mut allow, mut deny) = (Permissions::empty(), Permissions::empty());
        for role in member.roles.iter().filter_map(|role| of(role.get())) {
            allow |= role.allow;
            deny |= role.deny;
        }
        permissions = permissions & !deny | allow;
        if let Some(own) = of(member.user_id.get()) {
            permissions = permissions & !own.deny | own.allow;
        }
        // "Implicit Permissions" of the same page.
        if !permissions.contains(Permissions::VIEW_CHANNEL) {
            return Permissions::empty();
        }
        if !permissions.contains(Permissions::SEND_MESSAGES) {
            permissions -= Permissions::MENTION_EVERYONE
                | Permissions::SEND_TTS_MESSAGES
                | Permissions::ATTACH_FILES
                | Permissions::EMBED_LINKS;
        }
        permissions
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig {
            cases: 4000,
            failure_persistence: None,
            ..Default::default()
        })]

        #[test]
        fn permissions_are_those_of_the_documented_algorithm(
            roles in proptest::array::uniform4(0u16..512),
            overwrites in proptest::collection::vec((0usize..5, 0u16..512, 0u16..512), 0..6),
            held in 0u8..8,
            user in proptest::sample::select(vec![OWNER, 77]),
        ) {
            // Few permissions, so that they often meet, and rarely
            // ADMINISTRATOR, which hides everything else.
            const BITS: [Permissions; 8] = [
                Permissions::VIEW_CHANNEL,
                Permissions::SEND_MESSAGES,
                Permissions::MENTION_EVERYONE,
                Permissions::EMBED_LINKS,
                Permissions::ATTACH_FILES,
                Permissions::MANAGE_MESSAGES,
                Permissions::BAN_MEMBERS,
                Permissions::MANAGE_ROLES,
            ];
            let set = |bits: u16| {
                let mut set = Permissions::empty();
                for (index, permission) in BITS.into_iter().enumerate() {
                    set.set(permission, bits & 1 << index != 0);
                }
                set.set(Permissions::ADMINISTRATOR, bits & 0x1f0 == 0x1f0);
                set
            };
            let ids = [GUILD, 501, 502, 503];
            let mut seen = Vec::new();
            let mut list = Vec::new();
            for (target, allow, deny) in overwrites {
                // The last target is the member; Discord has one entry each.
                if !seen.contains(&target) {
                    seen.push(target);
                    let (kind, target) = match ids.get(target) {
                        Some(role) => (PermissionOverwriteType::Role, *role),
                        None => (PermissionOverwriteType::Member, user),
                    };
                    // A channel cannot grant what counts for the whole guild.
                    let whole = Permissions::ADMINISTRATOR | Permissions::BAN_MEMBERS;
                    list.push(overwrite(kind, target, set(allow) - whole, set(deny) - whole));
                }
            }
            let guild = Guild {
                roles: ids.into_iter().zip(roles.map(set)).collect(),
                channels: HashMap::from([(TEXT_CHANNEL, (ChannelType::GuildText, list, None, false))]),
                thread_members: Vec::new(),
            };
            let member_roles: Vec<RoleId> = (1..4)
                .filter(|index| held & 1 << (index - 1) != 0)
                .map(|index| id(ids[index]))
                .collect();
            let member = MemberView::new(id(user), &member_roles);
            proptest::prop_assert_eq!(
                permissions_in(&guild, &member, id(TEXT_CHANNEL), Wall::from_unix_millis(0)),
                ChannelPermissions::Known(documented(&guild, &member))
            );
        }
    }
}
