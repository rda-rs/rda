//! The kinds of data the cache keeps, and how often their sweepers run.

use std::time::Duration;

use rda_base::time::{hours, secs};
use rda_model::gateway::Intents;

use crate::Sweeper;

/// One kind of data the cache keeps. Turn resources on and off with
/// [`CachePolicy::resource`](crate::CachePolicy::resource) and tune their
/// sweepers with [`CachePolicy::sweep`](crate::CachePolicy::sweep).
///
/// Some resources are always kept, because the cache cannot compute
/// permissions or follow guilds without them: [`Guilds`](Self::Guilds),
/// [`Channels`](Self::Channels), [`Roles`](Self::Roles),
/// [`Threads`](Self::Threads), [`Emojis`](Self::Emojis),
/// [`Stickers`](Self::Stickers), [`StageInstances`](Self::StageInstances),
/// [`ScheduledEvents`](Self::ScheduledEvents) and [`Users`](Self::Users)
/// (which follow the cached members). The others are
/// [optional](Self::is_optional); of those, only entitlements and
/// subscriptions are on by default.
///
/// # Examples
///
/// ```
/// use rda_base::time::{hours, mins};
/// use rda_cache::{CachePolicy, CacheResource, Sweep};
///
/// let policy = CachePolicy::default()
///     .resource(CacheResource::Bans, true)
///     .sweep(CacheResource::Threads, Sweep::every(mins(10)).older_than(hours(24)));
/// # let _ = policy;
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum CacheResource {
    /// Guilds with their metadata. Always kept.
    Guilds,
    /// Guild channels, visible and obfuscated. Always kept.
    Channels,
    /// Roles. Always kept.
    Roles,
    /// Active threads and the bot's own thread memberships. Always kept;
    /// archived threads are swept.
    Threads,
    /// The members of threads besides the bot. Off by default; see
    /// [`CachePolicy::thread_members`](crate::CachePolicy::thread_members).
    ThreadMembers,
    /// Guild members besides the bot. Turning it on keeps
    /// [all of them](crate::MemberPolicy::all), turning it off keeps only
    /// the bot's [own](crate::MemberPolicy::own) (the default); use
    /// [`CachePolicy::members`](crate::CachePolicy::members) for anything
    /// in between.
    Members,
    /// The users of cached members, kept once for all guilds. Always kept
    /// while a member uses them.
    Users,
    /// Custom emojis. Always kept.
    Emojis,
    /// Stickers. Always kept.
    Stickers,
    /// Stage instances. Always kept.
    StageInstances,
    /// Scheduled events. Always kept.
    ScheduledEvents,
    /// The application's entitlements. On by default; see
    /// [`CachePolicy::entitlements`](crate::CachePolicy::entitlements).
    Entitlements,
    /// Subscriptions to the application's SKUs. On by default; see
    /// [`CachePolicy::subscriptions`](crate::CachePolicy::subscriptions).
    Subscriptions,
    /// Soundboard sounds. Off by default; see
    /// [`CachePolicy::soundboard_sounds`](crate::CachePolicy::soundboard_sounds).
    SoundboardSounds,
    /// Auto moderation rules. Off by default; see
    /// [`CachePolicy::automod_rules`](crate::CachePolicy::automod_rules).
    AutoModerationRules,
    /// Integrations. Off by default; see
    /// [`CachePolicy::integrations`](crate::CachePolicy::integrations).
    Integrations,
    /// Presences. Off by default; see
    /// [`CachePolicy::presences`](crate::CachePolicy::presences).
    Presences,
    /// Voice states of every member. Off by default (the bot's own is
    /// always kept); see
    /// [`CachePolicy::voice_states`](crate::CachePolicy::voice_states).
    VoiceStates,
    /// Bans. Off by default; see [`CachePolicy::bans`](crate::CachePolicy::bans).
    Bans,
    /// Invites. Off by default; see
    /// [`CachePolicy::invites`](crate::CachePolicy::invites).
    Invites,
    /// DM channels. Off by default; see
    /// [`CachePolicy::dm_channels`](crate::CachePolicy::dm_channels).
    DmChannels,
    /// Messages, with their reaction and poll counts. Off by default.
    /// Turning it on keeps the newest [`DEFAULT_MESSAGES`] of each channel
    /// unless a [`MessagePolicy`](crate::MessagePolicy) is already set; use
    /// [`CachePolicy::messages`](crate::CachePolicy::messages) to choose.
    ///
    /// [`DEFAULT_MESSAGES`]: Self::DEFAULT_MESSAGES
    Messages,
}

impl CacheResource {
    /// Every resource, in declaration order.
    pub const ALL: [Self; 22] = [
        Self::Guilds,
        Self::Channels,
        Self::Roles,
        Self::Threads,
        Self::ThreadMembers,
        Self::Members,
        Self::Users,
        Self::Emojis,
        Self::Stickers,
        Self::StageInstances,
        Self::ScheduledEvents,
        Self::Entitlements,
        Self::Subscriptions,
        Self::SoundboardSounds,
        Self::AutoModerationRules,
        Self::Integrations,
        Self::Presences,
        Self::VoiceStates,
        Self::Bans,
        Self::Invites,
        Self::DmChannels,
        Self::Messages,
    ];

    /// How many messages per channel
    /// [`CachePolicy::resource`](crate::CachePolicy::resource)`(Messages, true)`
    /// keeps when no message policy is set: 200.
    pub const DEFAULT_MESSAGES: usize = 200;

    /// The resource's name in `snake_case` (`"auto_moderation_rules"`),
    /// for logs and metric labels.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Guilds => "guilds",
            Self::Channels => "channels",
            Self::Roles => "roles",
            Self::Threads => "threads",
            Self::ThreadMembers => "thread_members",
            Self::Members => "members",
            Self::Users => "users",
            Self::Emojis => "emojis",
            Self::Stickers => "stickers",
            Self::StageInstances => "stage_instances",
            Self::ScheduledEvents => "scheduled_events",
            Self::Entitlements => "entitlements",
            Self::Subscriptions => "subscriptions",
            Self::SoundboardSounds => "soundboard_sounds",
            Self::AutoModerationRules => "auto_moderation_rules",
            Self::Integrations => "integrations",
            Self::Presences => "presences",
            Self::VoiceStates => "voice_states",
            Self::Bans => "bans",
            Self::Invites => "invites",
            Self::DmChannels => "dm_channels",
            Self::Messages => "messages",
        }
    }

    /// Whether a [`CachePolicy`](crate::CachePolicy) can turn the resource
    /// off. The others are always kept.
    pub const fn is_optional(self) -> bool {
        !matches!(
            self,
            Self::Guilds
                | Self::Channels
                | Self::Roles
                | Self::Threads
                | Self::Users
                | Self::Emojis
                | Self::Stickers
                | Self::StageInstances
                | Self::ScheduledEvents
        )
    }

    /// The gateway intents whose events keep the resource current.
    /// Entitlements and subscriptions need none, and users follow the
    /// members that use them. [`Members`](Self::Members) and
    /// [`ThreadMembers`](Self::ThreadMembers) need the privileged
    /// `GUILD_MEMBERS` intent and [`Presences`](Self::Presences) the
    /// privileged `GUILD_PRESENCES` intent.
    ///
    /// Message text also needs the privileged `MESSAGE_CONTENT` intent,
    /// and reaction and poll counts the reaction and poll intents; those
    /// are left out, because a message cache is useful without them.
    pub const fn intents(self) -> Intents {
        // discord: developers/events/gateway.mdx, "List of Intents"
        match self {
            Self::Guilds | Self::Channels | Self::Roles | Self::Threads | Self::StageInstances => {
                Intents::GUILDS
            }
            Self::ThreadMembers => Intents::GUILDS.union(Intents::GUILD_MEMBERS),
            Self::Members => Intents::GUILD_MEMBERS,
            Self::Users | Self::Entitlements | Self::Subscriptions => Intents::empty(),
            Self::Emojis | Self::Stickers | Self::SoundboardSounds => Intents::GUILD_EXPRESSIONS,
            Self::ScheduledEvents => Intents::GUILD_SCHEDULED_EVENTS,
            Self::AutoModerationRules => Intents::AUTO_MODERATION_CONFIGURATION,
            Self::Integrations => Intents::GUILD_INTEGRATIONS,
            Self::Presences => Intents::GUILD_PRESENCES,
            Self::VoiceStates => Intents::GUILD_VOICE_STATES,
            Self::Bans => Intents::GUILD_MODERATION,
            Self::Invites => Intents::GUILD_INVITES,
            Self::DmChannels => Intents::DIRECT_MESSAGES,
            Self::Messages => Intents::GUILD_MESSAGES.union(Intents::DIRECT_MESSAGES),
        }
    }

    /// The sweeper that maintains the resource, with its default lifetime,
    /// if it has one. Entitlements and subscriptions share
    /// [`Sweeper::ExpiredEntitlements`].
    pub const fn sweeper(self) -> Option<Sweeper> {
        Some(match self {
            Self::Threads => Sweeper::ArchivedThreads {
                older_than: hours(24),
            },
            Self::ThreadMembers => Sweeper::ArchivedThreadMembers,
            Self::Members => Sweeper::Members,
            Self::Users => Sweeper::UnusedUsers,
            Self::Emojis => Sweeper::Emojis,
            Self::Stickers => Sweeper::Stickers,
            Self::StageInstances => Sweeper::OrphanStageInstances,
            Self::ScheduledEvents => Sweeper::FinishedScheduledEvents,
            Self::Entitlements | Self::Subscriptions => Sweeper::ExpiredEntitlements,
            Self::Presences => Sweeper::OfflinePresences,
            Self::VoiceStates => Sweeper::OrphanVoiceStates,
            Self::Bans => Sweeper::Bans,
            Self::Invites => Sweeper::ExpiredInvites,
            Self::DmChannels => Sweeper::IdleDmChannels { idle_for: hours(1) },
            Self::Messages => Sweeper::Messages,
            Self::Guilds
            | Self::Channels
            | Self::Roles
            | Self::SoundboardSounds
            | Self::AutoModerationRules
            | Self::Integrations => return None,
        })
    }
}

impl std::fmt::Display for CacheResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// How a resource's sweeper runs: how often, and for sweepers that remove
/// by age, how old an entry must be. Pass it to
/// [`CachePolicy::sweep`](crate::CachePolicy::sweep).
///
/// # Examples
///
/// ```
/// use rda_base::time::{hours, mins};
/// use rda_cache::Sweep;
///
/// // Every 5 minutes, removing archived threads after 2 hours.
/// let sweep = Sweep::every(mins(5)).older_than(hours(2));
/// assert_eq!(sweep.interval(), Some(mins(5)));
/// assert_eq!(sweep.lifetime(), Some(hours(2)));
/// assert_eq!(Sweep::off().interval(), None);
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Sweep {
    interval: Option<Duration>,
    lifetime: Option<Duration>,
}

impl Sweep {
    /// The shortest interval: a shorter one counts as this (one second),
    /// so a zero interval cannot spin the sweeper task.
    pub const MIN_INTERVAL: Duration = secs(1);

    /// Runs the sweeper every `interval` (at least
    /// [`MIN_INTERVAL`](Self::MIN_INTERVAL)), with its default lifetime.
    pub const fn every(interval: Duration) -> Self {
        let interval = if interval.as_nanos() < Self::MIN_INTERVAL.as_nanos() {
            Self::MIN_INTERVAL
        } else {
            interval
        };
        Self {
            interval: Some(interval),
            lifetime: None,
        }
    }

    /// Never runs the sweeper. What it would remove then stays until an
    /// event removes it, which for some resources (archived threads,
    /// offline presences, expired invites) is never.
    pub const fn off() -> Self {
        Self {
            interval: None,
            lifetime: None,
        }
    }

    /// Removes entries only once they are older than `lifetime`: archived
    /// [threads](CacheResource::Threads) archived longer ago, and
    /// [DM channels](CacheResource::DmChannels) without a message for
    /// longer. Only those two sweepers remove by age;
    /// [`CachePolicy::sweep`](crate::CachePolicy::sweep) panics if a
    /// lifetime is given for another resource.
    #[must_use]
    pub const fn older_than(mut self, lifetime: Duration) -> Self {
        self.lifetime = Some(lifetime);
        self
    }

    /// How often the sweeper runs; `None` if it is [off](Self::off).
    pub const fn interval(&self) -> Option<Duration> {
        self.interval
    }

    /// The lifetime set with [`older_than`](Self::older_than), if any.
    pub const fn lifetime(&self) -> Option<Duration> {
        self.lifetime
    }
}

impl Sweeper {
    /// The resource the sweeper maintains.
    /// [`ExpiredEntitlements`](Self::ExpiredEntitlements) maintains
    /// subscriptions too and reports [`CacheResource::Entitlements`].
    pub const fn resource(self) -> CacheResource {
        match self {
            Self::ArchivedThreads { .. } => CacheResource::Threads,
            Self::FinishedScheduledEvents => CacheResource::ScheduledEvents,
            Self::OrphanStageInstances => CacheResource::StageInstances,
            Self::OrphanVoiceStates => CacheResource::VoiceStates,
            Self::Members => CacheResource::Members,
            Self::ExpiredEntitlements => CacheResource::Entitlements,
            Self::OfflinePresences => CacheResource::Presences,
            Self::ExpiredInvites => CacheResource::Invites,
            Self::Emojis => CacheResource::Emojis,
            Self::Stickers => CacheResource::Stickers,
            Self::Bans => CacheResource::Bans,
            Self::UnusedUsers => CacheResource::Users,
            Self::ArchivedThreadMembers => CacheResource::ThreadMembers,
            Self::IdleDmChannels { .. } => CacheResource::DmChannels,
            Self::Messages => CacheResource::Messages,
        }
    }

    /// The sweeper with its lifetime replaced by `lifetime`, if it removes
    /// by age; `None` if it does not.
    pub(crate) const fn with_lifetime(self, lifetime: Duration) -> Option<Self> {
        match self {
            Self::ArchivedThreads { .. } => Some(Self::ArchivedThreads {
                older_than: lifetime,
            }),
            Self::IdleDmChannels { .. } => Some(Self::IdleDmChannels { idle_for: lifetime }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests;
