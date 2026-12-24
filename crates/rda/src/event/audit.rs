//! Audit log correlation: who did what an event reports, from
//! [`EventCtx::audit_for`](super::EventCtx::audit_for).
//!
//! Discord's gateway events say *what* happened (a member left, a role was
//! deleted) but not *who* did it; the audit log entry for the action does,
//! and arrives as its own `GUILD_AUDIT_LOG_ENTRY_CREATE` event, shortly
//! before or after the event it explains. The client keeps the audit log
//! entries of the last [`RECENT_ENTRIES`] window and matches them by
//! guild, action and target.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Mono;
use rda_model::audit_log::AuditLogActionType;
use rda_model::channel::Channel;
use rda_model::id::{GenericId, GuildId, Id};

use crate::error::{Error, Result};
use crate::interaction::ctx::{State, States};

use super::{
    ChannelCreate, ChannelDelete, ChannelUpdate, EventWaiters, GuildAuditLogEntryCreate,
    GuildBanAdd, GuildBanRemove, GuildMemberRemove, GuildMemberUpdate, GuildRoleCreate,
    GuildRoleDelete, GuildRoleUpdate,
};

/// How long [`audit_for`](super::EventCtx::audit_for) waits for the entry
/// unless told otherwise: five seconds. Discord usually sends it within a
/// second of the event.
pub const AUDIT_WAIT: Duration = Duration::from_secs(5);

/// How long received audit log entries are kept for matching an event
/// that arrives after its entry: thirty seconds.
pub const RECENT_ENTRIES: Duration = Duration::from_secs(30);

/// The most entries kept for matching; older ones are dropped first.
const RECENT_CAPACITY: usize = 512;

/// What to look for in the audit log: the entry of one of `actions` in
/// `guild` whose target is `target`.
///
/// Events that can be explained implement [`AuditSubject`] and build one
/// themselves; build your own for other cases, such as a webhook deleted
/// in a channel you watch.
///
/// ```
/// use rda::event::audit::AuditQuery;
/// use rda::model::audit_log::AuditLogActionType;
/// use rda::model::id::{GuildId, WebhookId};
///
/// let query = AuditQuery::new(
///     GuildId::new(1).unwrap(),
///     WebhookId::new(2).unwrap(),
///     &[AuditLogActionType::WebhookDelete],
/// );
/// assert_eq!(query.target().get(), 2);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditQuery {
    guild: GuildId,
    target: GenericId,
    actions: &'static [AuditLogActionType],
}

impl AuditQuery {
    /// Looks for an entry of one of `actions` in `guild` that targets
    /// `target` (a user, channel, role or other ID).
    pub fn new<M>(guild: GuildId, target: Id<M>, actions: &'static [AuditLogActionType]) -> Self {
        Self {
            guild,
            target: target.cast(),
            actions,
        }
    }

    /// The guild.
    pub fn guild(&self) -> GuildId {
        self.guild
    }

    /// The target the entry must name.
    pub fn target(&self) -> GenericId {
        self.target
    }

    /// The action types that match.
    pub fn actions(&self) -> &'static [AuditLogActionType] {
        self.actions
    }

    /// Whether `entry` answers the query.
    pub fn matches(&self, entry: &GuildAuditLogEntryCreate) -> bool {
        entry.guild_id == self.guild
            && entry.target_id == Some(self.target)
            && self.actions.contains(&entry.action_type)
    }
}

/// An event whose cause can be looked up in the audit log.
///
/// Implemented for the events whose audit log entry names their target:
///
/// | Event | Audit log action |
/// |---|---|
/// | [`GuildMemberRemove`] | `MemberKick` (none when the member left) |
/// | [`GuildBanAdd`], [`GuildBanRemove`] | `MemberBanAdd`, `MemberBanRemove` |
/// | [`GuildMemberUpdate`] | `MemberUpdate` or `MemberRoleUpdate` |
/// | [`ChannelCreate`], [`ChannelUpdate`], [`ChannelDelete`] | `ChannelCreate`, `ChannelUpdate`, `ChannelDelete` |
/// | [`GuildRoleCreate`], [`GuildRoleUpdate`], [`GuildRoleDelete`] | `RoleCreate`, `RoleUpdate`, `RoleDelete` |
///
/// Message deletions are not in the list: their audit log entries name
/// the author, not the message, and are merged for repeated deletions.
pub trait AuditSubject {
    /// What to look for; `None` when the event cannot have an entry (a
    /// channel outside a guild, or a channel shape this version does not
    /// know).
    fn audit_query(&self) -> Option<AuditQuery>;
}

impl AuditSubject for AuditQuery {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(*self)
    }
}

// discord: developers/resources/audit-log.mdx, "Audit Log Events" (the
// object each action's `target_id` names).
impl AuditSubject for GuildMemberRemove {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(AuditQuery::new(
            self.guild_id,
            self.user.id,
            &[AuditLogActionType::MemberKick],
        ))
    }
}

impl AuditSubject for GuildBanAdd {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(AuditQuery::new(
            self.guild_id,
            self.user.id,
            &[AuditLogActionType::MemberBanAdd],
        ))
    }
}

impl AuditSubject for GuildBanRemove {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(AuditQuery::new(
            self.guild_id,
            self.user.id,
            &[AuditLogActionType::MemberBanRemove],
        ))
    }
}

impl AuditSubject for GuildMemberUpdate {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(AuditQuery::new(
            self.guild_id,
            self.user.id,
            &[
                AuditLogActionType::MemberUpdate,
                AuditLogActionType::MemberRoleUpdate,
            ],
        ))
    }
}

macro_rules! channel_subject {
    ($($event:ident => $action:ident;)*) => {$(
        impl AuditSubject for $event {
            fn audit_query(&self) -> Option<AuditQuery> {
                match &**self {
                    Channel::Guild(channel) => Some(AuditQuery::new(
                        channel.guild_id,
                        channel.id,
                        &[AuditLogActionType::$action],
                    )),
                    _ => None,
                }
            }
        }
    )*};
}

channel_subject! {
    ChannelCreate => ChannelCreate;
    ChannelUpdate => ChannelUpdate;
    ChannelDelete => ChannelDelete;
}

impl AuditSubject for GuildRoleCreate {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(AuditQuery::new(
            self.guild_id,
            self.role.id,
            &[AuditLogActionType::RoleCreate],
        ))
    }
}

impl AuditSubject for GuildRoleUpdate {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(AuditQuery::new(
            self.guild_id,
            self.role.id,
            &[AuditLogActionType::RoleUpdate],
        ))
    }
}

impl AuditSubject for GuildRoleDelete {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(AuditQuery::new(
            self.guild_id,
            self.role_id,
            &[AuditLogActionType::RoleDelete],
        ))
    }
}

/// The audit log entries received in the last [`RECENT_ENTRIES`], newest
/// last.
#[derive(Default)]
pub(crate) struct RecentEntries {
    entries: Mutex<VecDeque<(Mono, GuildAuditLogEntryCreate)>>,
}

impl RecentEntries {
    /// Keeps `entry`, received at `now`.
    pub(crate) fn push(&self, entry: GuildAuditLogEntryCreate, now: Mono) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        Self::expire(&mut entries, now);
        if entries.len() == RECENT_CAPACITY {
            entries.pop_front();
        }
        entries.push_back((now, entry));
    }

    /// The newest kept entry matching `query`.
    pub(crate) fn find(&self, query: &AuditQuery, now: Mono) -> Option<GuildAuditLogEntryCreate> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        Self::expire(&mut entries, now);
        entries
            .iter()
            .rev()
            .find(|(_, entry)| query.matches(entry))
            .map(|(_, entry)| entry.clone())
    }

    fn expire(entries: &mut VecDeque<(Mono, GuildAuditLogEntryCreate)>, now: Mono) {
        while entries
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) > RECENT_ENTRIES)
        {
            entries.pop_front();
        }
    }
}

/// A lookup of the audit log entry behind an event: see
/// [`EventCtx::audit_for`](super::EventCtx::audit_for). Awaiting it gives
/// the entry, or `None` when none arrived within the
/// [`timeout`](Self::timeout).
#[must_use = "an audit log lookup does nothing until it is awaited"]
pub struct AuditFor {
    query: Option<AuditQuery>,
    waiters: Result<State<EventWaiters>>,
    timeout: Duration,
    /// The cache, when [`require_permission`](Self::require_permission)
    /// asks for the check.
    #[cfg(feature = "cache")]
    cache: Option<State<std::sync::Arc<rda_cache::Cache>>>,
    #[cfg(feature = "cache")]
    checked: bool,
}

impl AuditFor {
    pub(super) fn new(states: &States, query: Option<AuditQuery>) -> Self {
        Self {
            query,
            waiters: states.get::<EventWaiters>(),
            timeout: AUDIT_WAIT,
            #[cfg(feature = "cache")]
            cache: states.get().ok(),
            #[cfg(feature = "cache")]
            checked: false,
        }
    }

    /// Fails with a [`MissingPermissions`](crate::error::ErrorKind::MissingPermissions)
    /// error when the cache knows that the bot may not see the audit log.
    /// Without this, that gives `None`, the same as an event without an
    /// entry: a banned member then looks like one who left on their own.
    ///
    /// ```no_run
    /// use rda::error::ErrorKind;
    /// use rda::prelude::*;
    ///
    /// # async fn run(left: GuildMemberRemove, ctx: EventCtx) -> Result {
    /// match ctx.audit_for(&left).require_permission().await {
    ///     Ok(None) => println!("{} left", left.user.username),
    ///     Ok(Some(entry)) => println!("kicked by {:?}", entry.user_id),
    ///     Err(error) if matches!(error.kind(), ErrorKind::MissingPermissions { .. }) => {
    ///         println!("{} is gone, but the bot may not see why", left.user.username);
    ///     }
    ///     Err(error) => return Err(error),
    /// }
    /// # Ok(()) }
    /// ```
    #[cfg(feature = "cache")]
    pub fn require_permission(mut self) -> Self {
        self.checked = true;
        self
    }

    /// How long to wait for an entry that has not arrived yet; default
    /// [`AUDIT_WAIT`]. Zero looks only at the entries already received.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

impl fmt::Debug for AuditFor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuditFor")
            .field("query", &self.query)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl std::future::IntoFuture for AuditFor {
    type Output = Result<Option<GuildAuditLogEntryCreate>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// The matching entry, or `None` when the event has none (a member
    /// who left on their own, a channel outside a guild) or it did not
    /// arrive in time.
    ///
    /// # Errors
    ///
    /// Outside a gateway client, when too many waits are open, and when
    /// the client does not receive audit log events: add
    /// `Intents::GUILD_MODERATION` (the bot also needs the View Audit Log
    /// permission in the guild).
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Some(query) = self.query else {
                return Ok(None);
            };
            let waiters = self.waiters?;
            #[cfg(feature = "cache")]
            if self.checked
                && let Some(cache) = &self.cache
            {
                // Not known: Discord decides, as without the check.
                let needed = rda_model::permissions::Permissions::VIEW_AUDIT_LOG;
                let may = cache.bot_permissions(query.guild, waiters.clock.wall());
                if may.is_ok_and(|may| !may.contains(needed)) {
                    return Err(Error::missing_bot_permissions(needed));
                }
            }
            if !waiters.receives_audit_log() {
                return Err(Error::internal(
                    "`audit_for` needs audit log events: add `Intents::GUILD_MODERATION` to the \
                     client's intents, and give the bot the View Audit Log permission",
                ));
            }
            // Registered before looking at the kept entries, so an entry
            // arriving in between is not missed.
            let receiver =
                waiters.register(move |entry: &GuildAuditLogEntryCreate| query.matches(entry))?;
            if let Some(entry) = waiters.recent_audit.find(&query, waiters.clock.mono()) {
                return Ok(Some(entry));
            }
            let clock = std::sync::Arc::clone(&waiters.clock);
            tokio::select! {
                entry = receiver => Ok(entry.ok()),
                () = clock.sleep(self.timeout) => Ok(None),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use rda_model::gateway::{DispatchEvent, EventKind};

    use super::*;
    use crate::event::Event as _;

    fn entry(guild: u64, target: u64, action: u8) -> GuildAuditLogEntryCreate {
        let json = format!(
            r#"{{"id":"9{target}","guild_id":"{guild}","target_id":"{target}","user_id":"7","action_type":{action},"reason":"spam"}}"#
        );
        let dispatch =
            DispatchEvent::from_json(EventKind::GuildAuditLogEntryCreate, &mut json.into_bytes())
                .unwrap();
        GuildAuditLogEntryCreate::from_dispatch(&dispatch).unwrap()
    }

    fn kick(target: u64) -> AuditQuery {
        AuditQuery::new(
            GuildId::new(1).unwrap(),
            rda_model::id::UserId::new(target).unwrap(),
            &[AuditLogActionType::MemberKick],
        )
    }

    // discord: developers/resources/audit-log.mdx, "Audit Log Events"
    // (MEMBER_KICK = 20, MEMBER_BAN_ADD = 22).
    #[test]
    fn queries_match_guild_target_and_action() {
        let query = kick(41);
        assert!(query.matches(&entry(1, 41, 20)));
        assert!(!query.matches(&entry(2, 41, 20)), "another guild");
        assert!(!query.matches(&entry(1, 42, 20)), "another target");
        assert!(!query.matches(&entry(1, 41, 22)), "a ban, not a kick");
    }

    #[test]
    fn recent_entries_expire_and_the_newest_match_wins() {
        let recent = RecentEntries::default();
        let at = |secs| Mono::ZERO + Duration::from_secs(secs);
        recent.push(entry(1, 41, 20), at(0));
        recent.push(entry(1, 43, 20), at(10));
        assert!(recent.find(&kick(41), at(5)).is_some());
        assert!(recent.find(&kick(42), at(5)).is_none());
        assert!(
            recent.find(&kick(41), at(31)).is_none(),
            "older than the window"
        );
        assert!(recent.find(&kick(43), at(31)).is_some());
    }
}
