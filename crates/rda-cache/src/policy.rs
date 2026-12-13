//! What the cache keeps.

use std::sync::Arc;

use rda_model::id::UserId;

use crate::member::CachedMember;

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

    /// Whether to keep user `user` of a guild owned by `owner`, for a policy
    /// without filters (see [`needs_member`](Self::needs_member)).
    pub(crate) fn keeps_id(&self, user: UserId, owner: Option<UserId>, me: Option<UserId>) -> bool {
        fn keeps(rule: &Rule, user: UserId, owner: Option<UserId>, me: Option<UserId>) -> bool {
            match rule {
                Rule::Own => me == Some(user),
                Rule::Owner => owner == Some(user),
                Rule::All => true,
                Rule::None | Rule::Filter(_) => false,
                Rule::Or(a, b) => keeps(a, user, owner, me) || keeps(b, user, owner, me),
                Rule::And(a, b) => keeps(a, user, owner, me) && keeps(b, user, owner, me),
            }
        }
        keeps(&self.0, user, owner, me)
    }

    /// Whether to keep `member` of a guild owned by `owner`.
    pub(crate) fn keeps(
        &self,
        member: &CachedMember,
        owner: Option<UserId>,
        current_user: Option<UserId>,
    ) -> bool {
        fn keeps(
            rule: &Rule,
            member: &CachedMember,
            owner: Option<UserId>,
            me: Option<UserId>,
        ) -> bool {
            match rule {
                Rule::Own => me == Some(member.user_id),
                Rule::Owner => owner == Some(member.user_id),
                Rule::All => true,
                Rule::None => false,
                Rule::Filter(keep) => keep(member),
                Rule::Or(a, b) => keeps(a, member, owner, me) || keeps(b, member, owner, me),
                Rule::And(a, b) => keeps(a, member, owner, me) && keeps(b, member, owner, me),
            }
        }
        keeps(&self.0, member, owner, current_user)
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
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct CachePolicy {
    /// Which guild members to keep.
    pub members: MemberPolicy,
}

impl CachePolicy {
    /// Keeps the guild members `policy` selects.
    #[must_use]
    pub fn members(mut self, policy: MemberPolicy) -> Self {
        self.members = policy;
        self
    }
}
