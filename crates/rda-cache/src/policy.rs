//! What the cache keeps.

use std::sync::Arc;

use rda_model::guild::{Emoji, GuildSticker};
use rda_model::id::UserId;
use rda_model::user::User;

use crate::member::CachedMember;
use crate::message::MessagePolicy;

/// Which guild members the cache keeps. The default is [`own`](Self::own).
///
/// Policies combine with [`or`](Self::or) and [`and`](Self::and). They are
/// applied to the members in `GUILD_CREATE`, `GUILD_MEMBER_ADD`,
/// `GUILD_MEMBER_UPDATE` and `GUILD_MEMBERS_CHUNK`; a member that stops
/// matching (for example after an update) is removed. Each kept member also
/// keeps its user in the cache's global user map.
///
/// Receiving other members at all needs the privileged `GUILD_MEMBERS`
/// intent; without it, Discord sends only the bot's own member events.
///
/// # Examples
///
/// ```
/// use rda_cache::MemberPolicy;
///
/// // The bot itself, the guild owners, and members with a nickname.
/// let policy = MemberPolicy::own()
///     .or(MemberPolicy::owner())
///     .or(MemberPolicy::filter(|member| member.nick.is_some()));
/// # let _ = policy;
/// ```
#[derive(Clone)]
pub struct MemberPolicy(Rule);

#[derive(Clone)]
enum Rule {
    Own,
    Voice,
    Owner,
    All,
    None,
    Filter(Arc<dyn Fn(&CachedMember) -> bool + Send + Sync>),
    Or(Box<Rule>, Box<Rule>),
    And(Box<Rule>, Box<Rule>),
}

impl Default for MemberPolicy {
    fn default() -> Self {
        Self::own()
    }
}

impl std::fmt::Debug for MemberPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn write(rule: &Rule, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match rule {
                Rule::Own => f.write_str("own"),
                Rule::Voice => f.write_str("voice"),
                Rule::Owner => f.write_str("owner"),
                Rule::All => f.write_str("all"),
                Rule::None => f.write_str("none"),
                Rule::Filter(_) => f.write_str("filter"),
                Rule::Or(a, b) | Rule::And(a, b) => {
                    f.write_str("(")?;
                    write(a, f)?;
                    f.write_str(if matches!(rule, Rule::Or(..)) {
                        " or "
                    } else {
                        " and "
                    })?;
                    write(b, f)?;
                    f.write_str(")")
                }
            }
        }
        f.write_str("MemberPolicy(")?;
        write(&self.0, f)?;
        f.write_str(")")
    }
}

impl MemberPolicy {
    /// Only the bot's own membership: what permission checks for the bot
    /// need. The default.
    pub fn own() -> Self {
        Self(Rule::Own)
    }

    /// Members connected to a voice channel; a member is removed when it
    /// leaves voice. Choosing a policy with `voice()` turns on
    /// [voice state caching](CachePolicy::voice_states), which it needs.
    pub fn voice() -> Self {
        Self(Rule::Voice)
    }

    /// The guild's owner.
    pub fn owner() -> Self {
        Self(Rule::Owner)
    }

    /// Every member Discord sends. On large guilds this costs a lot of
    /// memory; prefer a narrower policy.
    pub fn all() -> Self {
        Self(Rule::All)
    }

    /// No members, not even the bot's own: the bot's permissions are then
    /// always unknown.
    pub fn none() -> Self {
        Self(Rule::None)
    }

    /// The members `keep` returns `true` for. It runs on the processing
    /// task for every member event, so keep it cheap, and never under a
    /// cache lock.
    pub fn filter(keep: impl Fn(&CachedMember) -> bool + Send + Sync + 'static) -> Self {
        Self(Rule::Filter(Arc::new(keep)))
    }

    /// Members either policy keeps.
    #[must_use]
    pub fn or(self, other: Self) -> Self {
        Self(Rule::Or(Box::new(self.0), Box::new(other.0)))
    }

    /// Members both policies keep.
    #[must_use]
    pub fn and(self, other: Self) -> Self {
        Self(Rule::And(Box::new(self.0), Box::new(other.0)))
    }

    /// Whether deciding needs the member's data (a filter), not just its ID.
    pub(crate) fn needs_member(&self) -> bool {
        fn needs(rule: &Rule) -> bool {
            match rule {
                Rule::Filter(_) => true,
                Rule::Or(a, b) | Rule::And(a, b) => needs(a) || needs(b),
                _ => false,
            }
        }
        needs(&self.0)
    }

    /// Whether any part of the policy looks at voice states.
    pub(crate) fn uses_voice(&self) -> bool {
        fn uses(rule: &Rule) -> bool {
            match rule {
                Rule::Voice => true,
                Rule::Or(a, b) | Rule::And(a, b) => uses(a) || uses(b),
                _ => false,
            }
        }
        uses(&self.0)
    }

    /// Whether to keep member `user`, for a policy without filters (see
    /// [`needs_member`](Self::needs_member)).
    pub(crate) fn keeps_id(&self, user: UserId, facts: MemberFacts) -> bool {
        self.evaluate(user, None, facts)
    }

    /// Whether to keep `member`.
    pub(crate) fn keeps(&self, member: &CachedMember, facts: MemberFacts) -> bool {
        self.evaluate(member.user_id, Some(member), facts)
    }

    fn evaluate(&self, user: UserId, member: Option<&CachedMember>, facts: MemberFacts) -> bool {
        fn keeps(
            rule: &Rule,
            user: UserId,
            member: Option<&CachedMember>,
            facts: MemberFacts,
        ) -> bool {
            match rule {
                Rule::Own => facts.current_user == Some(user),
                Rule::Voice => facts.in_voice,
                Rule::Owner => facts.owner == Some(user),
                Rule::All => true,
                Rule::None => false,
                Rule::Filter(keep) => member.is_some_and(|member| keep(member)),
                Rule::Or(a, b) => keeps(a, user, member, facts) || keeps(b, user, member, facts),
                Rule::And(a, b) => keeps(a, user, member, facts) && keeps(b, user, member, facts),
            }
        }
        keeps(&self.0, user, member, facts)
    }
}

/// What a member policy knows about a member besides its data.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct MemberFacts {
    /// The guild's owner.
    pub(crate) owner: Option<UserId>,
    /// The bot's user ID.
    pub(crate) current_user: Option<UserId>,
    /// Whether the member is connected to a voice channel.
    pub(crate) in_voice: bool,
}

/// A predicate a filter sweeper removes the entries it returns `true` for.
#[derive(Clone)]
pub(crate) struct SweepFilter<T>(Arc<dyn Fn(&T) -> bool + Send + Sync>);

impl<T> SweepFilter<T> {
    fn new(remove: impl Fn(&T) -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(remove))
    }

    pub(crate) fn removes(&self, value: &T) -> bool {
        (self.0)(value)
    }
}

impl<T> std::fmt::Debug for SweepFilter<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SweepFilter")
    }
}

/// What the cache keeps. Start from [`CachePolicy::default`] and change
/// what you need.
///
/// # Examples
///
/// ```
/// use rda_cache::{Cache, CachePolicy, MemberPolicy};
///
/// let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
/// # let _ = cache;
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CachePolicy {
    /// Which guild members to keep.
    pub members: MemberPolicy,
    /// Whether to keep every voice state. The bot's own voice state is
    /// always kept (permission checks need it). Off by default; needs the
    /// `GUILD_VOICE_STATES` intent.
    pub voice_states: bool,
    /// Whether to keep the application's entitlements from their events
    /// (see [`Cache::entitlement`](crate::Cache::entitlement)). On by
    /// default; needs no intent.
    pub entitlements: bool,
    /// Whether to keep the subscriptions to the application's SKUs from
    /// their events (see [`Cache::subscription`](crate::Cache::subscription)).
    /// On by default; needs no intent.
    pub subscriptions: bool,
    /// Whether to keep the guilds' soundboard sounds (see
    /// [`GuildStructure::soundboard_sound`](crate::GuildStructure::soundboard_sound)).
    /// Off by default. They arrive in `GUILD_CREATE` and their own events
    /// with the `GUILD_EXPRESSIONS` intent; the `SOUNDBOARD_SOUNDS` reply to
    /// a soundboard request replaces a guild's list.
    pub soundboard_sounds: bool,
    /// Whether to keep the guilds' auto moderation rules (see
    /// [`GuildStructure::automod_rule`](crate::GuildStructure::automod_rule)).
    /// Off by default; needs the `AUTO_MODERATION_CONFIGURATION` intent.
    pub automod_rules: bool,
    /// Whether to keep the guilds' integrations (see
    /// [`GuildStructure::integration`](crate::GuildStructure::integration)).
    /// Off by default; needs the `GUILD_INTEGRATIONS` intent.
    pub integrations: bool,
    /// Whether to keep the guild members' presences (see
    /// [`GuildCache::presence`](crate::GuildCache::presence)). Off by
    /// default; needs the privileged `GUILD_PRESENCES` intent. Presence
    /// updates are often most of a bot's gateway traffic, so turn this on
    /// only when you read them.
    pub presences: bool,
    /// Whether to keep the guilds' bans from `GUILD_BAN_ADD` and
    /// `GUILD_BAN_REMOVE` (see [`GuildCache::ban`](crate::GuildCache::ban)).
    /// Off by default; needs the `GUILD_MODERATION` intent.
    pub bans: bool,
    /// Whether to keep the guilds' invites from `INVITE_CREATE` and
    /// `INVITE_DELETE` (see [`GuildCache::invite`](crate::GuildCache::invite)).
    /// Off by default; needs the `GUILD_INVITES` intent.
    pub invites: bool,
    /// Whether to keep the members of threads besides the bot (see
    /// [`GuildCache::thread_members`](crate::GuildCache::thread_members)).
    /// Off by default; Discord sends other members' thread memberships only
    /// with the privileged `GUILD_MEMBERS` intent. The bot's own thread
    /// memberships are always kept. Turning it on adds
    /// [`Sweeper::ArchivedThreadMembers`](crate::Sweeper::ArchivedThreadMembers)
    /// to [`Cache::sweepers`](crate::Cache::sweepers).
    pub thread_members: bool,
    /// Whether to keep the DM channels the bot receives messages in (see
    /// [`Cache::dm_channel`](crate::Cache::dm_channel)). Off by default;
    /// needs the `DIRECT_MESSAGES` intent. Turning it on adds
    /// [`Sweeper::IdleDmChannels`](crate::Sweeper::IdleDmChannels) to
    /// [`Cache::sweepers`](crate::Cache::sweepers).
    pub dm_channels: bool,
    /// Which messages to keep (see [`Cache::message`](crate::Cache::message));
    /// `None`, the default, keeps none. Messages need the `GUILD_MESSAGES`
    /// and `DIRECT_MESSAGES` intents, and their text the privileged
    /// `MESSAGE_CONTENT` intent; reactions and poll votes are counted with
    /// the matching reaction and poll intents.
    pub messages: Option<MessagePolicy>,
    pub(crate) emoji_sweep: Option<SweepFilter<Emoji>>,
    pub(crate) sticker_sweep: Option<SweepFilter<GuildSticker>>,
    pub(crate) ban_sweep: Option<SweepFilter<User>>,
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            members: MemberPolicy::default(),
            voice_states: false,
            entitlements: true,
            subscriptions: true,
            soundboard_sounds: false,
            automod_rules: false,
            integrations: false,
            presences: false,
            bans: false,
            invites: false,
            thread_members: false,
            dm_channels: false,
            messages: None,
            emoji_sweep: None,
            sticker_sweep: None,
            ban_sweep: None,
        }
    }
}

impl CachePolicy {
    /// Keeps the guild members `policy` selects.
    #[must_use]
    pub fn members(mut self, policy: MemberPolicy) -> Self {
        self.voice_states |= policy.uses_voice();
        self.members = policy;
        self
    }

    /// Keeps every voice state (`true`) or only the bot's own (`false`).
    #[must_use]
    pub fn voice_states(mut self, keep: bool) -> Self {
        self.voice_states = keep;
        self
    }

    /// Keeps the application's entitlements (`true`, the default) or
    /// ignores their events (`false`).
    #[must_use]
    pub fn entitlements(mut self, keep: bool) -> Self {
        self.entitlements = keep;
        self
    }

    /// Keeps the subscriptions to the application's SKUs (`true`, the
    /// default) or ignores their events (`false`).
    #[must_use]
    pub fn subscriptions(mut self, keep: bool) -> Self {
        self.subscriptions = keep;
        self
    }

    /// Keeps the guilds' soundboard sounds (`true`) or ignores them
    /// (`false`, the default).
    #[must_use]
    pub fn soundboard_sounds(mut self, keep: bool) -> Self {
        self.soundboard_sounds = keep;
        self
    }

    /// Keeps the guilds' auto moderation rules (`true`) or ignores them
    /// (`false`, the default).
    #[must_use]
    pub fn automod_rules(mut self, keep: bool) -> Self {
        self.automod_rules = keep;
        self
    }

    /// Keeps the guilds' integrations (`true`) or ignores them (`false`,
    /// the default).
    #[must_use]
    pub fn integrations(mut self, keep: bool) -> Self {
        self.integrations = keep;
        self
    }

    /// Keeps the guild members' presences (`true`) or ignores them
    /// (`false`, the default). Turning it on adds
    /// [`Sweeper::OfflinePresences`](crate::Sweeper::OfflinePresences) to
    /// [`Cache::sweepers`](crate::Cache::sweepers).
    #[must_use]
    pub fn presences(mut self, keep: bool) -> Self {
        self.presences = keep;
        self
    }

    /// Keeps the guilds' bans (`true`) or ignores them (`false`, the
    /// default).
    #[must_use]
    pub fn bans(mut self, keep: bool) -> Self {
        self.bans = keep;
        self
    }

    /// Keeps the guilds' invites (`true`) or ignores them (`false`, the
    /// default). Turning it on adds
    /// [`Sweeper::ExpiredInvites`](crate::Sweeper::ExpiredInvites) to
    /// [`Cache::sweepers`](crate::Cache::sweepers).
    #[must_use]
    pub fn invites(mut self, keep: bool) -> Self {
        self.invites = keep;
        self
    }

    /// Keeps the members of threads (`true`) or only the bot's own thread
    /// memberships (`false`, the default).
    #[must_use]
    pub fn thread_members(mut self, keep: bool) -> Self {
        self.thread_members = keep;
        self
    }

    /// Keeps the DM channels the bot receives messages in (`true`) or not
    /// (`false`, the default).
    #[must_use]
    pub fn dm_channels(mut self, keep: bool) -> Self {
        self.dm_channels = keep;
        self
    }

    /// Keeps messages as `policy` says: the newest of each channel up to a
    /// limit, all within a byte budget. Pass [`Lru`](crate::Lru)`(n)` for
    /// the newest `n` per channel with the default budget, or a
    /// [`MessagePolicy`] for more. Off by default.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::{Cache, CachePolicy, Lru};
    ///
    /// let cache = Cache::with_policy(CachePolicy::default().messages(Lru(100)));
    /// # let _ = cache;
    /// ```
    #[must_use]
    pub fn messages(mut self, policy: impl Into<MessagePolicy>) -> Self {
        self.messages = Some(policy.into());
        self
    }

    /// Removes the cached emojis `remove` returns `true` for, every time
    /// [`Sweeper::Emojis`](crate::Sweeper::Emojis) runs; setting it adds
    /// that sweeper to [`Cache::sweepers`](crate::Cache::sweepers). Off by
    /// default: emojis are few and kept current by their events.
    ///
    /// Use it to save memory on emojis the bot never reads. An emoji
    /// removed this way comes back with the guild's next emoji update or
    /// `GUILD_CREATE`. `remove` runs on the guild's processing task, never
    /// under a cache lock; keep it cheap.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::CachePolicy;
    ///
    /// // Keep only the emojis the bot may use.
    /// let policy = CachePolicy::default().sweep_emojis(|emoji| !emoji.available);
    /// # let _ = policy;
    /// ```
    #[must_use]
    pub fn sweep_emojis(mut self, remove: impl Fn(&Emoji) -> bool + Send + Sync + 'static) -> Self {
        self.emoji_sweep = Some(SweepFilter::new(remove));
        self
    }

    /// Removes the cached stickers `remove` returns `true` for, every time
    /// [`Sweeper::Stickers`](crate::Sweeper::Stickers) runs; setting it
    /// adds that sweeper to [`Cache::sweepers`](crate::Cache::sweepers).
    /// Off by default. Works like [`sweep_emojis`](Self::sweep_emojis).
    #[must_use]
    pub fn sweep_stickers(
        mut self,
        remove: impl Fn(&GuildSticker) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.sticker_sweep = Some(SweepFilter::new(remove));
        self
    }

    /// Removes the cached bans whose user `remove` returns `true` for,
    /// every time [`Sweeper::Bans`](crate::Sweeper::Bans) runs; setting it
    /// adds that sweeper to [`Cache::sweepers`](crate::Cache::sweepers)
    /// when [`bans`](Self::bans) are kept. Off by default. Discord sends no
    /// ban time, so a ban cannot be swept by age; sweep, for example, bans
    /// of bot accounts. `remove` runs like the one of
    /// [`sweep_emojis`](Self::sweep_emojis).
    #[must_use]
    pub fn sweep_bans(mut self, remove: impl Fn(&User) -> bool + Send + Sync + 'static) -> Self {
        self.ban_sweep = Some(SweepFilter::new(remove));
        self
    }
}
