//! What the cache keeps.

use std::sync::Arc;

use rda_model::gateway::Intents;
use rda_model::guild::{Emoji, GuildSticker};
use rda_model::id::UserId;
use rda_model::user::User;

use crate::guild::GuildStructure;
use crate::member::CachedMember;
use crate::message::MessagePolicy;
use crate::model::{CacheModel, MemberModel};
use crate::resource::{CacheResource, Sweep};

/// Which guild members the cache keeps. The default is [`own`](Self::own).
///
/// Policies combine with [`or`](Self::or) and [`and`](Self::and). They are
/// applied to the members in `GUILD_CREATE`, `GUILD_MEMBER_ADD`,
/// `GUILD_MEMBER_UPDATE` and `GUILD_MEMBERS_CHUNK`; a member that stops
/// matching (for example after an update) is removed. Each kept member also
/// keeps its user in the cache's global user map.
///
/// The bot's own member is kept with every policy given to
/// [`CachePolicy::members`] except [`none`](Self::none), so `voice()` there
/// means the members in voice channels and the bot itself.
///
/// Receiving other members at all needs the privileged `GUILD_MEMBERS`
/// intent; without it, Discord sends only the bot's own member events.
///
/// # Examples
///
/// ```
/// use rda_cache::MemberPolicy;
///
/// // The guild owners and members with a nickname.
/// let policy = MemberPolicy::owner()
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
    /// leaves voice. This does not include the bot: combine it with
    /// [`own`](Self::own), `MemberPolicy::own().or(MemberPolicy::voice())`,
    /// to keep permission checks working.
    ///
    /// Choosing a policy with `voice()` turns on
    /// [voice state caching](CachePolicy::voice_states), which it needs.
    pub fn voice() -> Self {
        Self(Rule::Voice)
    }

    /// The guild's owner. This does not include the bot: combine it with
    /// [`own`](Self::own) to keep permission checks working.
    ///
    /// After a transfer of the guild the former owner leaves the cache at
    /// once; the new one enters with their next member event.
    pub fn owner() -> Self {
        Self(Rule::Owner)
    }

    /// Every member Discord sends. On large guilds this costs a lot of
    /// memory; prefer a narrower policy.
    pub fn all() -> Self {
        Self(Rule::All)
    }

    /// No members, not even the bot's own: the bot's permissions are then
    /// always unknown. With every other policy
    /// [`CachePolicy::members`] keeps the bot's own member too.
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

    /// Whether the policy can keep members other than the bot itself: `false`
    /// for [`own`](Self::own) and [`none`](Self::none) (and combinations
    /// of only those), `true` for every other policy.
    ///
    /// With `false`, the cache never has the old state of another member,
    /// so member update and remove events of other users have no old value.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::MemberPolicy;
    ///
    /// assert!(!MemberPolicy::own().keeps_other_members());
    /// assert!(MemberPolicy::own().or(MemberPolicy::voice()).keeps_other_members());
    /// assert!(!MemberPolicy::all().and(MemberPolicy::none()).keeps_other_members());
    /// ```
    pub fn keeps_other_members(&self) -> bool {
        fn keeps(rule: &Rule) -> bool {
            match rule {
                Rule::Own | Rule::None => false,
                Rule::Voice | Rule::Owner | Rule::All | Rule::Filter(_) => true,
                Rule::Or(a, b) => keeps(a) || keeps(b),
                Rule::And(a, b) => keeps(a) && keeps(b),
            }
        }
        keeps(&self.0)
    }

    /// Whether the policy can keep the bot's own membership, which every
    /// permission check of the cache needs: `false` for
    /// [`voice`](Self::voice), [`owner`](Self::owner) and
    /// [`none`](Self::none) and combinations of only those (which keep the
    /// bot at most while it is in voice or owns the guild). A
    /// [`filter`](Self::filter) counts as keeping it: make sure it does.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::MemberPolicy;
    ///
    /// assert!(!MemberPolicy::voice().keeps_own_member());
    /// assert!(MemberPolicy::own().or(MemberPolicy::voice()).keeps_own_member());
    /// ```
    pub fn keeps_own_member(&self) -> bool {
        fn keeps(rule: &Rule) -> bool {
            match rule {
                Rule::Own | Rule::All | Rule::Filter(_) => true,
                Rule::Voice | Rule::Owner | Rule::None => false,
                Rule::Or(a, b) => keeps(a) || keeps(b),
                Rule::And(a, b) => keeps(a) && keeps(b),
            }
        }
        keeps(&self.0)
    }

    /// Whether the policy surely keeps every member: [`all`](Self::all),
    /// alone or combined so that nobody is left out. With a
    /// [`filter`](Self::filter) in the way it is `false`, whatever the
    /// filter does.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::MemberPolicy;
    ///
    /// assert!(MemberPolicy::all().or(MemberPolicy::voice()).keeps_everyone());
    /// assert!(!MemberPolicy::all().and(MemberPolicy::voice()).keeps_everyone());
    /// ```
    pub fn keeps_everyone(&self) -> bool {
        self.kinds(true) == kind::EVERYONE
    }

    /// Which members the policy keeps at most, or at least with
    /// `at_least`, as bits of [`kind`].
    fn kinds(&self, at_least: bool) -> u64 {
        fn kinds(rule: &Rule, at_least: bool) -> u64 {
            match rule {
                Rule::Own => kind::OWN,
                Rule::Voice => kind::VOICE,
                Rule::Owner => kind::OWNER,
                Rule::All => kind::EVERYONE,
                Rule::None => 0,
                // Only its author knows what it keeps.
                Rule::Filter(_) if at_least => 0,
                Rule::Filter(_) => kind::EVERYONE,
                Rule::Or(a, b) => kinds(a, at_least) | kinds(b, at_least),
                Rule::And(a, b) => match (kinds(a, at_least), kinds(b, at_least)) {
                    // Someone can be of two kinds: at most, all of the
                    // smaller side stay.
                    (a, b) if at_least || (a | b) == kind::EVERYONE => a & b,
                    (a, _) => a,
                },
            }
        }
        kinds(&self.0, at_least)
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

    /// Whether the policy keeps members that only member events
    /// (`GUILD_MEMBERS`) bring: anything besides the bot's own and those
    /// in voice, which `GUILD_CREATE` and voice states carry.
    pub(crate) fn needs_member_events(&self) -> bool {
        fn needs(rule: &Rule) -> bool {
            match rule {
                Rule::Owner | Rule::All | Rule::Filter(_) => true,
                Rule::Own | Rule::Voice | Rule::None => false,
                Rule::Or(a, b) | Rule::And(a, b) => needs(a) || needs(b),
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

    /// Whether to keep member `user` when its data is not at hand, as far
    /// as the facts tell: a filter is assumed to keep it (it judged the
    /// member when its data last came).
    pub(crate) fn keeps_by_facts(&self, user: UserId, facts: MemberFacts) -> bool {
        fn keeps(rule: &Rule, user: UserId, facts: MemberFacts) -> bool {
            match rule {
                Rule::Own => facts.current_user == Some(user),
                Rule::Voice => facts.in_voice,
                Rule::Owner => facts.owner == Some(user),
                Rule::All | Rule::Filter(_) => true,
                Rule::None => false,
                Rule::Or(a, b) => keeps(a, user, facts) || keeps(b, user, facts),
                Rule::And(a, b) => keeps(a, user, facts) && keeps(b, user, facts),
            }
        }
        keeps(&self.0, user, facts)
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

/// The kinds of members a [`MemberPolicy`] can keep, as bits.
mod kind {
    pub(super) const OWN: u64 = 1;
    pub(super) const VOICE: u64 = 1 << 1;
    pub(super) const OWNER: u64 = 1 << 2;
    /// Every member, so also those above.
    pub(super) const EVERYONE: u64 = 0xf;
}

/// What of the data in a snapshot a policy keeps, in one number that a
/// snapshot carries: the kinds of members it surely keeps, the resources a
/// policy can leave out, and in the upper half a checksum of the member
/// policy as text, by which a policy with a filter is known again.
#[cfg(feature = "snapshot")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Kept(pub(crate) u64);

#[cfg(feature = "snapshot")]
impl Kept {
    const VOICE_STATES: u64 = 1 << 4;
    const SOUNDS: u64 = 1 << 5;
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
/// Each kind of data is a [`CacheResource`]. [`resource`](Self::resource)
/// turns one on or off and [`sweep`](Self::sweep) sets how its sweeper
/// runs; the boolean switches ([`bans`](Self::bans),
/// [`presences`](Self::presences), ...) are shorthands for `resource`.
/// [`members`](Self::members) and [`messages`](Self::messages) take a
/// policy that says which members and messages to keep.
///
/// # Examples
///
/// ```
/// use rda_base::time::{hours, mins};
/// use rda_cache::{Cache, CachePolicy, CacheResource, Lru, MemberPolicy, Sweep};
///
/// // Of the members: those in voice channels, the owners and the bot itself.
/// let policy = CachePolicy::default()
///     .messages(Lru(200).keep(|message| message.pinned))
///     .members(MemberPolicy::own().or(MemberPolicy::voice()))
///     .resource(CacheResource::Bans, true)
///     .sweep(CacheResource::Threads, Sweep::every(mins(10)).older_than(hours(24)));
/// let cache = Cache::with_policy(policy);
/// # let _ = cache;
/// ```
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CachePolicy {
    /// Which guild members to keep. Set it with the
    /// [`members`](Self::members) method, which adds the bot's own member.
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
    /// Whether to keep the guilds' custom emojis. On by default; a bot that
    /// never looks one up saves their memory, which on guilds with hundreds
    /// of emojis is much of what a guild takes. Off, an
    /// [emoji sweep](Self::sweep_emojis) has nothing to do.
    pub emojis: bool,
    /// Whether to keep the guilds' stickers. On by default.
    pub stickers: bool,
    /// Whether to keep the guilds' running stage instances. On by default.
    pub stage_instances: bool,
    /// Whether to keep the guilds' scheduled events. On by default.
    pub scheduled_events: bool,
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
    /// The sweeper settings [`sweep`](Self::sweep) changed, last one per
    /// resource wins.
    pub(crate) sweeps: Vec<(CacheResource, Sweep)>,
    /// The custom member models [`member_model`](Self::member_model)
    /// registered, one per type.
    pub(crate) member_models: Vec<MemberModel>,
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            members: MemberPolicy::default(),
            voice_states: false,
            entitlements: true,
            subscriptions: true,
            soundboard_sounds: false,
            emojis: true,
            stickers: true,
            stage_instances: true,
            scheduled_events: true,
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
            sweeps: Vec::new(),
            member_models: Vec::new(),
        }
    }
}

impl CachePolicy {
    /// Keeps `resource` (`keep` is `true`) or ignores its events
    /// (`false`). This is the general form of the per-resource switches
    /// such as [`bans`](Self::bans), which are shorthands for it.
    ///
    /// [`Members`](CacheResource::Members) on keeps
    /// [every member](MemberPolicy::all) and off only the bot's
    /// [own](MemberPolicy::own); [`Messages`](CacheResource::Messages) on
    /// keeps the newest
    /// [`DEFAULT_MESSAGES`](CacheResource::DEFAULT_MESSAGES) of each
    /// channel unless a message policy is already set, and off keeps none.
    /// Turning on a resource the cache always keeps does nothing.
    ///
    /// A resource that is off is left out everywhere: lookups find nothing,
    /// events about it carry no old value, and
    /// [`GuildStructure::to_guild`](crate::GuildStructure::to_guild) has
    /// empty lists for emojis and stickers. The events themselves still
    /// reach the bot with their new data.
    ///
    /// # Panics
    ///
    /// If `keep` is `false` for a resource the cache always keeps (see
    /// [`CacheResource::is_optional`]): it needs that data to compute
    /// permissions and follow guilds.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::{CachePolicy, CacheResource};
    ///
    /// let policy = CachePolicy::default()
    ///     .resource(CacheResource::Bans, true)
    ///     .resource(CacheResource::Entitlements, false);
    /// assert!(policy.bans);
    /// assert!(!policy.entitlements);
    /// ```
    #[must_use]
    pub fn resource(mut self, resource: CacheResource, keep: bool) -> Self {
        match resource {
            CacheResource::ThreadMembers => self.thread_members = keep,
            CacheResource::Members if keep => self.members = MemberPolicy::all(),
            CacheResource::Members => self.members = MemberPolicy::own(),
            CacheResource::Entitlements => self.entitlements = keep,
            CacheResource::Subscriptions => self.subscriptions = keep,
            CacheResource::SoundboardSounds => self.soundboard_sounds = keep,
            CacheResource::Emojis => self.emojis = keep,
            CacheResource::Stickers => self.stickers = keep,
            CacheResource::StageInstances => self.stage_instances = keep,
            CacheResource::ScheduledEvents => self.scheduled_events = keep,
            CacheResource::AutoModerationRules => self.automod_rules = keep,
            CacheResource::Integrations => self.integrations = keep,
            CacheResource::Presences => self.presences = keep,
            CacheResource::VoiceStates => self.voice_states = keep,
            CacheResource::Bans => self.bans = keep,
            CacheResource::Invites => self.invites = keep,
            CacheResource::DmChannels => self.dm_channels = keep,
            CacheResource::Messages if keep => {
                if self.messages.is_none() {
                    self.messages = Some(MessagePolicy::lru(CacheResource::DEFAULT_MESSAGES));
                }
            }
            CacheResource::Messages => self.messages = None,
            always => assert!(
                keep,
                "the cache always keeps {always}: permissions and guild tracking need them"
            ),
        }
        self
    }

    /// Changes how the sweeper of `resource` runs: how often, and for
    /// [threads](CacheResource::Threads) and
    /// [DM channels](CacheResource::DmChannels), after how long an entry
    /// is removed. [`Sweep::off`] stops it. A later call for the same
    /// resource replaces an earlier one; entitlements and subscriptions
    /// share one sweeper, so a call for either sets both.
    ///
    /// The change applies to sweepers [`Cache::sweepers`](crate::Cache::sweepers)
    /// lists: a sweeper still runs only while its resource is kept, and
    /// the [emoji](Self::sweep_emojis), [sticker](Self::sweep_stickers)
    /// and [ban](Self::sweep_bans) sweepers only with a filter. Without a
    /// call, every sweeper runs every 10 minutes, archived threads go after
    /// 24 hours and idle DM channels after one hour. With a
    /// [`MessagePolicy::max_age`](crate::MessagePolicy::max_age) the message sweeper runs at least as often
    /// as that age needs, whatever is set here.
    ///
    /// # Panics
    ///
    /// If `resource` has no sweeper (see [`CacheResource::sweeper`]), or
    /// `sweep` has a [lifetime](Sweep::older_than) and the resource's
    /// sweeper does not remove by age.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_base::time::{hours, mins};
    /// use rda_cache::{Cache, CachePolicy, CacheResource, Sweep, Sweeper};
    ///
    /// let policy = CachePolicy::default()
    ///     .sweep(CacheResource::Threads, Sweep::every(mins(5)).older_than(hours(2)))
    ///     .sweep(CacheResource::ScheduledEvents, Sweep::off());
    /// let sweepers = Cache::with_policy(policy).sweepers();
    /// assert!(sweepers.contains(&(Sweeper::ArchivedThreads { older_than: hours(2) }, mins(5))));
    /// assert!(!sweepers.iter().any(|(sweeper, _)| *sweeper == Sweeper::FinishedScheduledEvents));
    /// ```
    #[must_use]
    pub fn sweep(mut self, resource: CacheResource, sweep: Sweep) -> Self {
        let Some(sweeper) = resource.sweeper() else {
            panic!("{resource} have no sweeper; nothing removes them but their events");
        };
        if let Some(lifetime) = sweep.lifetime() {
            assert!(
                sweeper.with_lifetime(lifetime).is_some(),
                "the sweeper of {resource} does not remove by age; drop `older_than`"
            );
        }
        // Keyed by sweeper: entitlements and subscriptions share one.
        let key = sweeper.resource();
        self.sweeps.retain(|(resource, _)| *resource != key);
        self.sweeps.push((key, sweep));
        self
    }

    /// The gateway intents this policy needs: `GUILDS`, plus the
    /// [intents](CacheResource::intents) of each resource it turned on
    /// that is off by default. Resources on by default are filled from
    /// `GUILD_CREATE` and kept current only if their intent is on for
    /// other reasons, so they add none: a bot that never reads emojis
    /// should not receive their updates.
    ///
    /// The result may contain privileged intents (`GUILD_MEMBERS` for
    /// [members](Self::members) besides the bot's own and those in voice,
    /// or for [thread members](Self::thread_members); `GUILD_PRESENCES`
    /// for [presences](Self::presences)). The client adds the others to
    /// its intents by itself and warns about missing privileged ones,
    /// which must be asked for explicitly and enabled in the Developer
    /// Portal.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::{CachePolicy, MemberPolicy};
    /// use rda_model::gateway::Intents;
    ///
    /// assert_eq!(CachePolicy::default().required_intents(), Intents::GUILDS);
    /// let members = MemberPolicy::own().or(MemberPolicy::voice());
    /// let policy = CachePolicy::default().bans(true).members(members);
    /// assert_eq!(
    ///     policy.required_intents(),
    ///     Intents::GUILDS | Intents::GUILD_MODERATION | Intents::GUILD_VOICE_STATES
    /// );
    /// ```
    pub fn required_intents(&self) -> Intents {
        let enabled = [
            (CacheResource::ThreadMembers, self.thread_members),
            (
                CacheResource::Members,
                self.members.needs_member_events()
                    || self
                        .member_models
                        .iter()
                        .any(|model| model.select.needs_member_events()),
            ),
            (CacheResource::SoundboardSounds, self.soundboard_sounds),
            (CacheResource::AutoModerationRules, self.automod_rules),
            (CacheResource::Integrations, self.integrations),
            (CacheResource::Presences, self.presences),
            (CacheResource::VoiceStates, self.voice_states),
            (CacheResource::Bans, self.bans),
            (CacheResource::Invites, self.invites),
            (CacheResource::DmChannels, self.dm_channels),
            (CacheResource::Messages, self.messages.is_some()),
        ];
        enabled
            .into_iter()
            .filter(|(_, on)| *on)
            .fold(Intents::GUILDS, |intents, (resource, _)| {
                intents | resource.intents()
            })
    }

    /// Empties the lists of `structure` this policy does not keep and that
    /// arrive as part of a guild: emojis, stickers, stage instances and
    /// scheduled events.
    pub(crate) fn leave_out(&self, structure: &mut GuildStructure) {
        if !self.emojis {
            structure.emojis = Default::default();
        }
        if !self.stickers {
            structure.stickers = Default::default();
        }
        if !self.stage_instances {
            structure.stage_instances = Default::default();
        }
        if !self.scheduled_events {
            structure.scheduled_events = Default::default();
        }
    }

    /// Whether a sweeper of `resource` can find anything. Only for the
    /// resources that are on by default; the others are asked for where
    /// their sweepers are listed.
    pub(crate) fn fills(&self, resource: CacheResource) -> bool {
        match resource {
            CacheResource::Emojis => self.emojis,
            CacheResource::Stickers => self.stickers,
            CacheResource::StageInstances => self.stage_instances,
            CacheResource::ScheduledEvents => self.scheduled_events,
            _ => true,
        }
    }

    /// The sweeper setting [`sweep`](Self::sweep) gave `resource`, if any.
    pub(crate) fn sweep_of(&self, resource: CacheResource) -> Option<Sweep> {
        self.sweeps
            .iter()
            .find(|(each, _)| *each == resource)
            .map(|(_, sweep)| *sweep)
    }

    /// The resources of [`Kept`] this policy keeps. Only what a
    /// `GUILD_CREATE` would bring counts: a new session is no better than a
    /// snapshot for the rest.
    #[cfg(feature = "snapshot")]
    fn kept_resources(&self) -> u64 {
        let bit = |on: bool, bit: u64| if on { bit } else { 0 };
        bit(self.voice_states, Kept::VOICE_STATES) | bit(self.soundboard_sounds, Kept::SOUNDS)
    }

    /// What this policy keeps, for a snapshot to carry.
    #[cfg(feature = "snapshot")]
    pub(crate) fn kept_in_snapshots(&self) -> Kept {
        Kept(self.kept_resources() | self.members.kinds(true) | self.members_checksum() << 32)
    }

    #[cfg(feature = "snapshot")]
    fn members_checksum(&self) -> u64 {
        let text = format!("{:?}", self.members);
        crate::snapshot::checksum(text.as_bytes()) >> 32
    }

    /// Whether a snapshot of a cache that kept `kept` has all this policy
    /// keeps.
    #[cfg(feature = "snapshot")]
    pub(crate) fn covered_by(&self, kept: Kept) -> bool {
        self.kept_resources() & !kept.0 == 0
            && (self.members_checksum() == kept.0 >> 32 || self.members.kinds(false) & !kept.0 == 0)
    }

    /// Keeps the guild members `policy` selects, and always the bot's own
    /// member in each guild: without it the cache cannot tell what the bot
    /// may do. Only [`MemberPolicy::none`] leaves that out too.
    ///
    /// Assigning the [`members`](field@Self::members) field instead
    /// keeps exactly what the policy selects.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::{CachePolicy, MemberPolicy};
    ///
    /// // The members in voice channels, and the bot itself.
    /// let policy = CachePolicy::default().members(MemberPolicy::voice());
    /// # let _ = policy;
    /// ```
    #[must_use]
    pub fn members(mut self, policy: MemberPolicy) -> Self {
        self.voice_states |= policy.uses_voice();
        self.members = match policy.0 {
            Rule::Own | Rule::None | Rule::All => policy,
            _ => MemberPolicy::own().or(policy),
        };
        self
    }

    /// Keeps the custom model `M` of the guild members `select` selects,
    /// next to the full members [`members`](Self::members) selects. Read
    /// them with [`GuildCache::member_model`](crate::GuildCache::member_model).
    ///
    /// The two selections are independent: the usual setup keeps the full
    /// member only for the bot (the default, needed for its permissions)
    /// and the slim model for every member (`MemberPolicy::all()`), which
    /// needs the privileged `GUILD_MEMBERS` intent like full members do
    /// ([`required_intents`](Self::required_intents) includes it). A
    /// selection with [`MemberPolicy::voice`] turns on voice state caching,
    /// which it needs.
    ///
    /// Each model type is registered once; registering `M` again replaces
    /// its selection. See [`CacheModel`] for how models are built and what
    /// they cost, and why a cache with models does not restore snapshots.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_cache::{CacheModel, CachePolicy, CachedMember, MemberPolicy};
    /// use rda_model::gateway::Intents;
    /// use rda_model::id::UserId;
    ///
    /// struct MemberId(UserId);
    ///
    /// impl CacheModel<CachedMember> for MemberId {
    ///     fn from_full(member: &CachedMember) -> Self {
    ///         Self(member.user_id)
    ///     }
    /// }
    ///
    /// let policy = CachePolicy::default().member_model::<MemberId>(MemberPolicy::all());
    /// assert!(policy.required_intents().contains(Intents::GUILD_MEMBERS));
    /// ```
    #[must_use]
    pub fn member_model<M: CacheModel<crate::CachedMember>>(
        mut self,
        select: MemberPolicy,
    ) -> Self {
        self.voice_states |= select.uses_voice();
        let model = MemberModel::new::<M>(select);
        match self
            .member_models
            .iter_mut()
            .find(|each| each.type_id == model.type_id)
        {
            Some(each) => *each = model,
            None => self.member_models.push(model),
        }
        self
    }

    /// Keeps every voice state (`true`) or only the bot's own (`false`).
    ///
    /// Shorthand for
    /// [`resource`](Self::resource)`(CacheResource::VoiceStates, keep)`.
    #[must_use]
    pub fn voice_states(self, keep: bool) -> Self {
        self.resource(CacheResource::VoiceStates, keep)
    }

    /// Keeps the application's entitlements (`true`, the default) or
    /// ignores their events (`false`).
    ///
    /// Shorthand for
    /// [`resource`](Self::resource)`(CacheResource::Entitlements, keep)`.
    #[must_use]
    pub fn entitlements(self, keep: bool) -> Self {
        self.resource(CacheResource::Entitlements, keep)
    }

    /// Keeps the subscriptions to the application's SKUs (`true`, the
    /// default) or ignores their events (`false`).
    ///
    /// Shorthand for
    /// [`resource`](Self::resource)`(CacheResource::Subscriptions, keep)`.
    #[must_use]
    pub fn subscriptions(self, keep: bool) -> Self {
        self.resource(CacheResource::Subscriptions, keep)
    }

    /// Keeps the guilds' soundboard sounds (`true`) or ignores them
    /// (`false`, the default).
    ///
    /// Shorthand for
    /// [`resource`](Self::resource)`(CacheResource::SoundboardSounds, keep)`.
    #[must_use]
    pub fn soundboard_sounds(self, keep: bool) -> Self {
        self.resource(CacheResource::SoundboardSounds, keep)
    }

    /// Keeps the guilds' auto moderation rules (`true`) or ignores them
    /// (`false`, the default).
    ///
    /// Shorthand for
    /// [`resource`](Self::resource)`(CacheResource::AutoModerationRules, keep)`.
    #[must_use]
    pub fn automod_rules(self, keep: bool) -> Self {
        self.resource(CacheResource::AutoModerationRules, keep)
    }

    /// Keeps the guilds' integrations (`true`) or ignores them (`false`,
    /// the default).
    ///
    /// Shorthand for
    /// [`resource`](Self::resource)`(CacheResource::Integrations, keep)`.
    #[must_use]
    pub fn integrations(self, keep: bool) -> Self {
        self.resource(CacheResource::Integrations, keep)
    }

    /// Keeps the guild members' presences (`true`) or ignores them
    /// (`false`, the default). Turning it on adds
    /// [`Sweeper::OfflinePresences`](crate::Sweeper::OfflinePresences) to
    /// [`Cache::sweepers`](crate::Cache::sweepers).
    ///
    /// Shorthand for
    /// [`resource`](Self::resource)`(CacheResource::Presences, keep)`.
    #[must_use]
    pub fn presences(self, keep: bool) -> Self {
        self.resource(CacheResource::Presences, keep)
    }

    /// Keeps the guilds' bans (`true`) or ignores them (`false`, the
    /// default).
    ///
    /// Shorthand for
    /// [`resource`](Self::resource)`(CacheResource::Bans, keep)`.
    #[must_use]
    pub fn bans(self, keep: bool) -> Self {
        self.resource(CacheResource::Bans, keep)
    }

    /// Keeps the guilds' invites (`true`) or ignores them (`false`, the
    /// default). Turning it on adds
    /// [`Sweeper::ExpiredInvites`](crate::Sweeper::ExpiredInvites) to
    /// [`Cache::sweepers`](crate::Cache::sweepers).
    ///
    /// Shorthand for
    /// [`resource`](Self::resource)`(CacheResource::Invites, keep)`.
    #[must_use]
    pub fn invites(self, keep: bool) -> Self {
        self.resource(CacheResource::Invites, keep)
    }

    /// Keeps the members of threads (`true`) or only the bot's own thread
    /// memberships (`false`, the default).
    ///
    /// Shorthand for
    /// [`resource`](Self::resource)`(CacheResource::ThreadMembers, keep)`.
    #[must_use]
    pub fn thread_members(self, keep: bool) -> Self {
        self.resource(CacheResource::ThreadMembers, keep)
    }

    /// Keeps the DM channels the bot receives messages in (`true`) or not
    /// (`false`, the default).
    ///
    /// Shorthand for
    /// [`resource`](Self::resource)`(CacheResource::DmChannels, keep)`.
    #[must_use]
    pub fn dm_channels(self, keep: bool) -> Self {
        self.resource(CacheResource::DmChannels, keep)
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
    /// let policy = CachePolicy::default().sweep_emojis(|emoji| !emoji.is_available());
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
