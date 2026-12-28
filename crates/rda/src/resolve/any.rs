//! A member or a channel of either kind, however it was found.

use std::sync::Arc;

use rda_cache::CachedMember;
use rda_model::channel::{ChannelType, Thread};
use rda_model::format::{Mention, Mentionable};
use rda_model::guild::{GuildChannel, GuildMember, MemberData};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::user::User;

/// A member from [`Resolver::member`], from whichever source had it: the
/// local cache keeps its own compact form, the external store and REST
/// return Discord's.
///
/// Read it through [`MemberData`] (in the prelude), which every member
/// type implements, or match on the source. The methods below are the
/// same as the trait's and work without importing it.
///
/// # Examples
///
/// ```no_run
/// use rda::prelude::*;
/// use rda::resolve::AnyMember;
///
/// # async fn run(ctx: EventCtx, guild: GuildId, user: UserId) -> Result {
/// let member: AnyMember = ctx.resolve().member(guild, user).await?;
/// println!("{} has {} roles", member.display_name(), member.roles().len());
/// # Ok(()) }
/// ```
///
/// [`Resolver::member`]: super::Resolver::member
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum AnyMember {
    /// From the local cache.
    Cached(Arc<CachedMember>),
    /// From the external store or REST.
    Fetched(Box<GuildMember>),
}

impl AnyMember {
    /// The member's user ID.
    pub fn id(&self) -> UserId {
        match self {
            Self::Cached(member) => member.user_id,
            Self::Fetched(member) => member.user.id,
        }
    }

    /// The member's roles, without the @everyone role.
    pub fn roles(&self) -> &[RoleId] {
        match self {
            Self::Cached(member) => &member.roles,
            Self::Fetched(member) => &member.roles,
        }
    }

    /// The member's user: their username, avatar and so on.
    pub fn user(&self) -> Arc<User> {
        match self {
            Self::Cached(member) => member.user(),
            Self::Fetched(member) => Arc::new(member.user.clone()),
        }
    }

    /// Whether the member is a bot (or another application's user), such as
    /// to leave bots out of a count or a leaderboard.
    pub fn is_bot(&self) -> bool {
        match self {
            Self::Cached(member) => member.user().is_bot(),
            Self::Fetched(member) => member.user.is_bot(),
        }
    }

    /// The member's nickname in the guild.
    pub fn nick(&self) -> Option<&str> {
        match self {
            Self::Cached(member) => member.nick.as_deref(),
            Self::Fetched(member) => member.nick.as_deref(),
        }
    }
}

impl MemberData for AnyMember {
    fn id(&self) -> UserId {
        AnyMember::id(self)
    }

    fn roles(&self) -> &[RoleId] {
        AnyMember::roles(self)
    }

    fn nick(&self) -> Option<&str> {
        AnyMember::nick(self)
    }

    fn joined_at(&self) -> Option<rda_model::timestamp::Timestamp> {
        match self {
            Self::Cached(member) => member.joined_at,
            Self::Fetched(member) => member.joined_at,
        }
    }

    fn communication_disabled_until(&self) -> Option<rda_model::timestamp::Timestamp> {
        match self {
            Self::Cached(member) => member.communication_disabled_until,
            Self::Fetched(member) => member.communication_disabled_until,
        }
    }

    fn display_name(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Self::Cached(member) => member.display_name(),
            Self::Fetched(member) => member.display_name(),
        }
    }

    fn avatar(&self) -> Option<&rda_model::image_hash::ImageHash> {
        match self {
            Self::Cached(member) => member.avatar.as_ref(),
            Self::Fetched(member) => member.avatar.as_ref(),
        }
    }

    fn display_avatar_url(&self, guild: GuildId) -> rda_model::cdn::CdnUrl {
        match self {
            Self::Cached(member) => member.display_avatar_url(guild),
            Self::Fetched(member) => member.display_avatar_url(guild),
        }
    }

    fn premium_since(&self) -> Option<rda_model::timestamp::Timestamp> {
        match self {
            Self::Cached(member) => member.premium_since,
            Self::Fetched(member) => member.premium_since,
        }
    }

    fn is_pending(&self) -> bool {
        match self {
            Self::Cached(member) => member.pending,
            Self::Fetched(member) => member.pending,
        }
    }
}

impl From<&AnyMember> for UserId {
    /// The ID of the member's user.
    fn from(member: &AnyMember) -> Self {
        member.id()
    }
}

impl rda_model::format::Mentionable for AnyMember {
    fn to_mention(&self) -> rda_model::format::Mention {
        self.id().mention()
    }
}

/// A channel of a guild or one of its threads, from
/// [`Resolver::any_channel`]. A [`ChannelId`] does not say which of the two
/// it is: a command option without a channel type, a pasted link and
/// `ctx.channel_id()` can all be a thread.
///
/// Match on it for the full value, or read what both have through the
/// methods.
///
/// # Examples
///
/// ```no_run
/// use rda::prelude::*;
/// use rda::resolve::AnyChannel;
///
/// # async fn run(ctx: Ctx, channel: ChannelId) -> Result {
/// let text = match ctx.resolve().any_channel(channel).await? {
///     AnyChannel::Guild(channel) => format!("#{} is a channel.", channel.name),
///     AnyChannel::Thread(thread) => {
///         format!("{} is a thread with {} members.", thread.name, thread.member_count)
///     }
/// };
/// ctx.reply(text).await?;
/// # Ok(()) }
/// ```
///
/// [`Resolver::any_channel`]: super::Resolver::any_channel
#[derive(Clone, Debug)]
pub enum AnyChannel {
    /// A channel or category of a guild.
    Guild(Arc<GuildChannel>),
    /// A thread, also the post of a forum or media channel.
    Thread(Arc<Thread>),
}

impl AnyChannel {
    /// The ID of the channel or thread.
    pub fn id(&self) -> ChannelId {
        match self {
            Self::Guild(found) => found.id,
            Self::Thread(found) => found.id,
        }
    }

    /// The guild the channel or thread is in.
    pub fn guild_id(&self) -> GuildId {
        match self {
            Self::Guild(found) => found.guild_id,
            Self::Thread(found) => found.guild_id,
        }
    }

    /// The name, without a `#`.
    pub fn name(&self) -> &str {
        match self {
            Self::Guild(found) => &found.name,
            Self::Thread(found) => &found.name,
        }
    }

    /// What kind of channel or thread it is.
    pub fn kind(&self) -> ChannelType {
        match self {
            Self::Guild(found) => found.kind,
            Self::Thread(found) => found.kind,
        }
    }

    /// The category of a channel, if it is in one, or the channel a thread
    /// was started in.
    pub fn parent_id(&self) -> Option<ChannelId> {
        match self {
            Self::Guild(found) => found.parent_id,
            Self::Thread(found) => found.parent_id,
        }
    }

    /// Whether it is a thread. Sending messages there needs
    /// [`SEND_MESSAGES_IN_THREADS`](super::Permissions::SEND_MESSAGES_IN_THREADS)
    /// instead of [`SEND_MESSAGES`](super::Permissions::SEND_MESSAGES).
    pub fn is_thread(&self) -> bool {
        matches!(self, Self::Thread(_))
    }

    /// The channel, or `None` for a thread.
    pub fn as_guild(&self) -> Option<&Arc<GuildChannel>> {
        match self {
            Self::Guild(found) => Some(found),
            Self::Thread(_) => None,
        }
    }

    /// The thread, or `None` for a channel.
    pub fn as_thread(&self) -> Option<&Arc<Thread>> {
        match self {
            Self::Guild(_) => None,
            Self::Thread(found) => Some(found),
        }
    }

    pub(super) fn is_voice(&self) -> bool {
        self.kind().is_voice_based()
    }
}

impl Mentionable for AnyChannel {
    fn to_mention(&self) -> Mention {
        self.id().to_mention()
    }
}
