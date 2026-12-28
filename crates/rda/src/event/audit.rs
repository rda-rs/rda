//! Audit log correlation: who did what an event reports, from
//! [`EventCtx::audit_for`](super::EventCtx::audit_for).
//!
//! Discord's gateway events say *what* happened (a member left, a role was
//! deleted) but not *who* did it; the audit log entry for the action does,
//! and arrives as its own `GUILD_AUDIT_LOG_ENTRY_CREATE` event, shortly
//! before or after the event it explains. The client keeps the audit log
//! entries of the last [`RECENT_ENTRIES`] window and matches them by
//! guild, action and target.
//!
//! The same target can be changed twice in a short time, by two people or
//! once without any entry. An entry is therefore checked against the event
//! too, see [`AuditSubject`]: no entry is better than somebody else's.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Mono;
use rda_model::audit_log::AuditLogActionType;
use rda_model::channel::{Channel, ChannelPermissionOverwrite};
use rda_model::id::{GenericId, GuildId, Id, RoleId};
use rda_model::timestamp::Timestamp;
use serde_json::{Value, json};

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
/// that arrives after its entry: thirty seconds. A handler may run a while
/// after its event arrived; an entry that came more than [`AUDIT_WAIT`]
/// before the event itself is not taken for the events of this library.
pub const RECENT_ENTRIES: Duration = Duration::from_secs(30);

/// The most entries kept for matching; older ones are dropped first.
const RECENT_CAPACITY: usize = 512;

/// What to look for in the audit log: an entry of one of `actions` in
/// `guild`, for a certain target or for any.
///
/// Events that can be explained implement [`AuditSubject`] and build one
/// themselves; build your own for other cases, such as a webhook deleted
/// in a channel you watch. A query of your own takes the newest matching
/// entry of the last [`RECENT_ENTRIES`]; narrow it down with
/// [`AuditFor::filter`], above all one without a target. Entries of some
/// actions name none, such as moving members between voice channels.
///
/// ```
/// use rda::event::audit::AuditQuery;
/// use rda::model::audit_log::AuditLogActionType;
/// use rda::model::id::{GuildId, WebhookId};
///
/// let guild = GuildId::new(1).unwrap();
/// let webhook = WebhookId::new(2).unwrap();
/// let query = AuditQuery::new(guild, &[AuditLogActionType::WebhookDelete]).for_target(webhook);
/// assert_eq!(query.target(), Some(webhook.cast()));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AuditQuery {
    guild: GuildId,
    target: Option<GenericId>,
    actions: &'static [AuditLogActionType],
}

impl AuditQuery {
    /// Looks for an entry of one of `actions` in `guild`, whatever its
    /// target.
    pub fn new(guild: GuildId, actions: &'static [AuditLogActionType]) -> Self {
        Self {
            guild,
            target: None,
            actions,
        }
    }

    /// Takes only an entry whose target is `target`: a user, channel, role
    /// or other ID.
    #[must_use]
    pub fn for_target<M>(mut self, target: Id<M>) -> Self {
        self.target = Some(target.cast());
        self
    }

    /// The guild.
    pub fn guild(&self) -> GuildId {
        self.guild
    }

    /// The target the entry must name; `None` takes any entry.
    pub fn target(&self) -> Option<GenericId> {
        self.target
    }

    /// The action types that match.
    pub fn actions(&self) -> &'static [AuditLogActionType] {
        self.actions
    }

    /// Whether `entry` answers the query.
    pub fn matches(&self, entry: &GuildAuditLogEntryCreate) -> bool {
        entry.guild_id == self.guild
            && (self.target.is_none() || entry.target_id == self.target)
            && entry
                .action_type
                .as_ref()
                .is_some_and(|action| self.actions.contains(action))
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
/// | [`ChannelCreate`], [`ChannelDelete`] | `ChannelCreate`, `ChannelDelete` |
/// | [`ChannelUpdate`] | `ChannelUpdate`, or for its permissions `ChannelOverwriteCreate`, `ChannelOverwriteUpdate` or `ChannelOverwriteDelete` |
/// | [`GuildRoleCreate`], [`GuildRoleUpdate`], [`GuildRoleDelete`] | `RoleCreate`, `RoleUpdate`, `RoleDelete` |
///
/// Message deletions are not in the list: their audit log entries name
/// the author, not the message, and are merged for repeated deletions.
///
/// # Which entry belongs to the event
///
/// The entry must have arrived at most [`AUDIT_WAIT`] before the event, and
/// fit it:
///
/// - The entry of a kick, a ban or an unban explains one event. Somebody
///   who was kicked, joined again and left is not reported as kicked twice.
/// - For the updates, a change in the entry must be one that the event
///   shows: the nickname, the role or the name of the channel is the one in
///   the entry. With the old value (`old`, from the cache) it must also
///   have changed with this event; without it, a second change within
///   [`AUDIT_WAIT`] can still get the entry of the first. The entry of a
///   changed permission names a role or member, whose permissions in the
///   channel must be the ones that changed.
pub trait AuditSubject {
    /// What to look for; `None` when the event cannot have an entry (a
    /// channel outside a guild, or a channel shape this version does not
    /// know).
    fn audit_query(&self) -> Option<AuditQuery>;

    /// What an entry that matches the query must also fulfil to belong to
    /// this event. By default nothing: the newest matching entry of the
    /// last [`RECENT_ENTRIES`] is taken.
    fn audit_filter(&self) -> AuditFilter {
        AuditFilter::default()
    }
}

/// What tells the entry of one event from the others with the same guild,
/// target and action; see [`AuditSubject::audit_filter`].
///
/// The [`Default`] takes every entry.
#[derive(Default)]
pub struct AuditFilter {
    check: Option<Check>,
    /// Whether the entry must have arrived around the same time as the
    /// event.
    recent: bool,
    /// Whether an entry explains only one event.
    once: bool,
}

type Check = Box<dyn Fn(&GuildAuditLogEntryCreate) -> bool + Send + Sync>;

impl AuditFilter {
    /// Takes the entries for which `check` is true, if they arrived at most
    /// [`AUDIT_WAIT`] before the event whose handler asks.
    pub fn new(check: impl Fn(&GuildAuditLogEntryCreate) -> bool + Send + Sync + 'static) -> Self {
        Self {
            check: Some(Box::new(check)),
            recent: true,
            once: false,
        }
    }

    /// Takes entries that arrived around the same time as the event.
    fn recent() -> Self {
        Self {
            recent: true,
            ..Self::default()
        }
    }

    /// Like [`recent`](Self::recent), for an action that has one entry
    /// each time it happens and can happen to the same target again.
    fn once() -> Self {
        Self {
            once: true,
            ..Self::recent()
        }
    }
}

impl fmt::Debug for AuditFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuditFilter").finish_non_exhaustive()
    }
}

/// The event a lookup is for: where and when it arrived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EventMark {
    pub(crate) shard: u32,
    pub(crate) seq: Option<u64>,
    pub(crate) received_at: Mono,
}

/// Whether one of the entry's changes is one that led from `old` to `new`,
/// the changed object as JSON. Fields that cannot be compared count as
/// fitting: they are lists or objects, or named differently in the audit
/// log.
// discord: developers/resources/audit-log.mdx, "Audit Log Change
// Structure": the keys are the fields of the object with their types, and
// `new_value` is missing when the field was reset or set to `null`.
fn fits(entry: &GuildAuditLogEntryCreate, new: &Value, old: Option<&Value>) -> bool {
    let changes = entry.changes.as_deref().unwrap_or_default();
    changes.is_empty()
        || changes.iter().any(|change| {
            let Some(key) = change.key.as_deref() else {
                return true;
            };
            let Some(now) = new.get(key).map(Scalar::of) else {
                return true;
            };
            let logged = match &change.new_value {
                None => Scalar::Empty,
                Some(value) => value
                    .to_typed::<Value>()
                    .map_or(Scalar::Other, |value| Scalar::of(&value)),
            };
            if now == Scalar::Other || logged == Scalar::Other {
                return true;
            }
            let before = old.and_then(|old| old.get(key)).map(Scalar::of);
            now == logged && before.is_none_or(|before| before != now)
        })
}

/// A JSON value in a form that is the same in an event and in the audit
/// log.
#[derive(Debug, PartialEq, Eq)]
enum Scalar {
    /// `null`, or what stands for "not set" in one of the two.
    Empty,
    Text(String),
    /// A list or an object.
    Other,
}

impl Scalar {
    fn of(value: &Value) -> Self {
        let text = match value {
            Value::Null | Value::Bool(false) => return Self::Empty,
            Value::Bool(true) => "true".to_owned(),
            Value::Number(number) => number.to_string(),
            // Times are written with different precision.
            Value::String(text) => Timestamp::parse(text).map_or_else(
                |_| text.clone(),
                |time| (time.as_unix_millis() / 1000).to_string(),
            ),
            Value::Array(_) | Value::Object(_) => return Self::Other,
        };
        if text.is_empty() || text == "0" {
            Self::Empty
        } else {
            Self::Text(text)
        }
    }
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
        Some(
            AuditQuery::new(self.guild_id, &[AuditLogActionType::MemberKick])
                .for_target(self.user.id),
        )
    }

    fn audit_filter(&self) -> AuditFilter {
        AuditFilter::once()
    }
}

impl AuditSubject for GuildBanAdd {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(
            AuditQuery::new(self.guild_id, &[AuditLogActionType::MemberBanAdd])
                .for_target(self.user.id),
        )
    }

    fn audit_filter(&self) -> AuditFilter {
        AuditFilter::once()
    }
}

impl AuditSubject for GuildBanRemove {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(
            AuditQuery::new(self.guild_id, &[AuditLogActionType::MemberBanRemove])
                .for_target(self.user.id),
        )
    }

    fn audit_filter(&self) -> AuditFilter {
        AuditFilter::once()
    }
}

impl AuditSubject for GuildMemberUpdate {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(
            AuditQuery::new(
                self.guild_id,
                &[
                    AuditLogActionType::MemberUpdate,
                    AuditLogActionType::MemberRoleUpdate,
                ],
            )
            .for_target(self.user.id),
        )
    }

    fn audit_filter(&self) -> AuditFilter {
        let new = std::sync::Arc::clone(&self.new);
        #[cfg(feature = "cache")]
        let old = self.old.clone();
        AuditFilter::new(move |entry| {
            #[cfg(feature = "cache")]
            let (old_roles, old) = (
                old.as_deref().map(|old| &*old.roles),
                old.as_deref().map(|old| {
                    json!({
                        "nick": old.nick,
                        "communication_disabled_until": old.communication_disabled_until,
                        "deaf": old.deaf,
                        "mute": old.mute,
                    })
                }),
            );
            #[cfg(not(feature = "cache"))]
            let (old_roles, old): (Option<&[RoleId]>, Option<Value>) = (None, None);
            if entry.action_type == Some(AuditLogActionType::MemberRoleUpdate) {
                return roles_fit(entry, &new.roles, old_roles);
            }
            let mut now = json!({
                "nick": new.nick,
                "communication_disabled_until": new.communication_disabled_until,
            });
            // The event may leave these two out.
            for (key, value) in [("deaf", new.deaf), ("mute", new.mute)] {
                if let Some(value) = value {
                    now[key] = json!(value);
                }
            }
            fits(entry, &now, old.as_ref())
        })
    }
}

/// Whether the role change in `entry` is one that led from the roles `old`
/// to `new`.
fn roles_fit(entry: &GuildAuditLogEntryCreate, new: &[RoleId], old: Option<&[RoleId]>) -> bool {
    let (added, removed) = (entry.roles_added(), entry.roles_removed());
    if added.is_empty() && removed.is_empty() {
        return true;
    }
    match old {
        Some(old) => {
            added
                .iter()
                .any(|role| new.contains(&role.id) && !old.contains(&role.id))
                || removed
                    .iter()
                    .any(|role| !new.contains(&role.id) && old.contains(&role.id))
        }
        None => {
            added.iter().all(|role| new.contains(&role.id))
                && removed.iter().all(|role| !new.contains(&role.id))
        }
    }
}

/// The entries whose changes led from the object `old` to `new`, both as
/// JSON.
fn update_filter(
    new: serde_json::Result<Value>,
    old: Option<serde_json::Result<Value>>,
) -> AuditFilter {
    let (new, old) = (
        new.unwrap_or_default(),
        old.and_then(std::result::Result::ok),
    );
    AuditFilter::new(move |entry| fits(entry, &new, old.as_ref()))
}

/// The permission overwrites of `channel`.
fn overwrites(channel: &Channel) -> Vec<ChannelPermissionOverwrite> {
    match channel {
        Channel::Guild(channel) => channel.permission_overwrites.clone().unwrap_or_default(),
        _ => Vec::new(),
    }
}

/// Whether the permission overwrite that `entry` tells of is one that
/// changed from the channel's `old` ones to its `new` ones.
fn overwrite_fits(
    entry: &GuildAuditLogEntryCreate,
    new: &[ChannelPermissionOverwrite],
    old: Option<&[ChannelPermissionOverwrite]>,
) -> bool {
    let Some(id) = entry.overwrite_id() else {
        return true;
    };
    let find = |of: &[ChannelPermissionOverwrite]| of.iter().find(|one| one.id == id).cloned();
    let now = find(new);
    match old {
        Some(old) => find(old) != now,
        None => {
            let deleted = entry.action_type == Some(AuditLogActionType::ChannelOverwriteDelete);
            now.is_some() != deleted
        }
    }
}

macro_rules! channel_subject {
    ($($event:ident => [$($action:ident),+], $filter:expr;)*) => {$(
        impl AuditSubject for $event {
            fn audit_query(&self) -> Option<AuditQuery> {
                match &**self {
                    Channel::Guild(channel) => Some(AuditQuery::new(channel.guild_id, &[$(AuditLogActionType::$action),+]).for_target(channel.id)),
                    _ => None,
                }
            }

            fn audit_filter(&self) -> AuditFilter {
                let filter: fn(&Self) -> AuditFilter = $filter;
                filter(self)
            }
        }
    )*};
}

channel_subject! {
    ChannelCreate => [ChannelCreate], |_| AuditFilter::recent();
    // discord: developers/resources/audit-log.mdx, "Audit Log Events": a
    // changed permission is logged as an action of its own, not as a change
    // of the channel. Each has the ID of the role or member in its options.
    ChannelUpdate => [
        ChannelUpdate,
        ChannelOverwriteCreate,
        ChannelOverwriteUpdate,
        ChannelOverwriteDelete
    ], |update| {
        let of_channel = update_filter(
            serde_json::to_value(&*update.new),
            update.old.as_deref().map(serde_json::to_value),
        );
        let (new, old) = (
            overwrites(&update.new),
            update
                .old
                .as_deref()
                .map(|old| old.permission_overwrites.clone().unwrap_or_default()),
        );
        AuditFilter::new(move |entry| {
            if entry.action_type == Some(AuditLogActionType::ChannelUpdate) {
                return of_channel.check.as_ref().is_none_or(|check| check(entry));
            }
            overwrite_fits(entry, &new, old.as_deref())
        })
    };
    ChannelDelete => [ChannelDelete], |_| AuditFilter::recent();
}

impl AuditSubject for GuildRoleCreate {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(
            AuditQuery::new(self.guild_id, &[AuditLogActionType::RoleCreate])
                .for_target(self.role.id),
        )
    }

    fn audit_filter(&self) -> AuditFilter {
        AuditFilter::recent()
    }
}

impl AuditSubject for GuildRoleUpdate {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(
            AuditQuery::new(self.guild_id, &[AuditLogActionType::RoleUpdate])
                .for_target(self.role.id),
        )
    }

    fn audit_filter(&self) -> AuditFilter {
        update_filter(
            serde_json::to_value(&self.role),
            self.old.as_deref().map(serde_json::to_value),
        )
    }
}

impl AuditSubject for GuildRoleDelete {
    fn audit_query(&self) -> Option<AuditQuery> {
        Some(
            AuditQuery::new(self.guild_id, &[AuditLogActionType::RoleDelete])
                .for_target(self.role_id),
        )
    }

    fn audit_filter(&self) -> AuditFilter {
        AuditFilter::recent()
    }
}

/// The audit log entries received in the last [`RECENT_ENTRIES`], newest
/// last.
#[derive(Default)]
pub(crate) struct RecentEntries {
    entries: Mutex<VecDeque<Recent>>,
}

struct Recent {
    at: Mono,
    entry: GuildAuditLogEntryCreate,
    /// The event it explained, if an entry of its kind explains only one.
    taken: Option<EventMark>,
}

impl RecentEntries {
    /// Keeps `entry`, received at `now`.
    pub(crate) fn push(&self, entry: GuildAuditLogEntryCreate, now: Mono) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        Self::expire(&mut entries, now);
        // Sent twice, as while resharding: one that was taken stays taken.
        if entries.iter().any(|kept| kept.entry.id == entry.id) {
            return;
        }
        if entries.len() == RECENT_CAPACITY {
            entries.pop_front();
        }
        entries.push_back(Recent {
            at: now,
            entry,
            taken: None,
        });
    }

    /// The newest kept entry that `lookup` accepts for the event `event`.
    fn find(
        &self,
        lookup: &Lookup,
        event: &EventMark,
        now: Mono,
    ) -> Option<GuildAuditLogEntryCreate> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        Self::expire(&mut entries, now);
        let kept = entries.iter_mut().rev().find(|kept| {
            let age = event.received_at.saturating_duration_since(kept.at);
            let too_old = lookup.filter.recent && age > AUDIT_WAIT;
            let is_taken = lookup.filter.once && kept.taken.is_some_and(|by| by != *event);
            !too_old && !is_taken && lookup.accepts(&kept.entry)
        })?;
        if lookup.filter.once {
            kept.taken = Some(*event);
        }
        Some(kept.entry.clone())
    }

    /// Notes that `entry`, which came while `event` waited for it, explains
    /// that event.
    fn take(&self, entry: &GuildAuditLogEntryCreate, event: EventMark) {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kept) = entries
            .iter_mut()
            .rev()
            .find(|kept| kept.entry.id == entry.id)
        {
            kept.taken = Some(event);
        }
    }

    fn expire(entries: &mut VecDeque<Recent>, now: Mono) {
        while entries
            .front()
            .is_some_and(|kept| now.saturating_duration_since(kept.at) > RECENT_ENTRIES)
        {
            entries.pop_front();
        }
    }
}

/// Which entry an [`AuditFor`] looks for.
struct Lookup {
    guild: GuildId,
    /// `None` for an entry with any target or none.
    target: Option<GenericId>,
    actions: &'static [AuditLogActionType],
    filter: AuditFilter,
    /// Checks added with [`AuditFor::filter`].
    checks: Vec<Check>,
}

impl Lookup {
    fn accepts(&self, entry: &GuildAuditLogEntryCreate) -> bool {
        entry.guild_id == self.guild
            && entry
                .action_type
                .as_ref()
                .is_some_and(|action| self.actions.contains(action))
            && (self.target.is_none() || entry.target_id == self.target)
            && self
                .filter
                .check
                .iter()
                .chain(&self.checks)
                .all(|check| check(entry))
    }
}

/// A lookup of the audit log entry behind an event: see
/// [`EventCtx::audit_for`](super::EventCtx::audit_for) and
/// [`EventCtx::audit_entry`](super::EventCtx::audit_entry). Awaiting it gives
/// the entry, or `None` when none arrived within the
/// [`timeout`](Self::timeout).
#[must_use = "an audit log lookup does nothing until it is awaited"]
pub struct AuditFor {
    lookup: Option<Lookup>,
    event: EventMark,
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
    /// The lookup for `subject`, asked for in the handler of `event`.
    pub(super) fn new(states: &States, event: EventMark, subject: &impl AuditSubject) -> Self {
        let lookup = subject.audit_query().map(|query| Lookup {
            guild: query.guild,
            target: query.target,
            actions: query.actions,
            filter: subject.audit_filter(),
            checks: Vec::new(),
        });
        Self::with_lookup(states, event, lookup)
    }

    fn with_lookup(states: &States, event: EventMark, lookup: Option<Lookup>) -> Self {
        Self {
            lookup,
            event,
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

    /// Takes only entries for which `check` is true, besides what the
    /// lookup already asks for. Several checks must all be true.
    ///
    /// # Examples
    ///
    /// Who deleted a message: the entry names its author and the channel.
    /// When the same moderator deletes several messages of one author in a
    /// short time, Discord counts up the first entry without a new event,
    /// so the later deletions may find nothing.
    ///
    /// ```no_run
    /// use rda::event::audit::AuditQuery;
    /// use rda::model::audit_log::AuditLogActionType;
    /// use rda::prelude::*;
    ///
    /// # async fn run(ctx: EventCtx, guild: GuildId, channel: ChannelId, author: UserId) -> Result {
    /// let query = AuditQuery::new(guild, &[AuditLogActionType::MessageDelete]).for_target(author);
    /// let entry = ctx
    ///     .audit_for(&query)
    ///     .filter(move |entry| entry.channel_id() == Some(channel))
    ///     .await?;
    /// # let _ = entry;
    /// # Ok(()) }
    /// ```
    // discord: developers/resources/audit-log.mdx, "Audit Log Entry
    // Merging".
    pub fn filter(
        mut self,
        check: impl Fn(&GuildAuditLogEntryCreate) -> bool + Send + Sync + 'static,
    ) -> Self {
        if let Some(lookup) = &mut self.lookup {
            lookup.checks.push(Box::new(check));
        }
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
        let lookup = self.lookup.as_ref();
        f.debug_struct("AuditFor")
            .field("guild", &lookup.map(|lookup| lookup.guild))
            .field("target", &lookup.and_then(|lookup| lookup.target))
            .field("actions", &lookup.map(|lookup| lookup.actions))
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
            let Some(lookup) = self.lookup else {
                return Ok(None);
            };
            let waiters = self.waiters?;
            #[cfg(feature = "cache")]
            if self.checked
                && let Some(cache) = &self.cache
            {
                // Not known: Discord decides, as without the check.
                let needed = rda_model::permissions::Permissions::VIEW_AUDIT_LOG;
                let may = cache.bot_permissions(lookup.guild, waiters.clock.wall());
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
            let lookup = std::sync::Arc::new(lookup);
            let wanted = std::sync::Arc::clone(&lookup);
            let receiver =
                waiters.register(move |entry: &GuildAuditLogEntryCreate| wanted.accepts(entry))?;
            let recent = &waiters.recent_audit;
            if let Some(entry) = recent.find(&lookup, &self.event, waiters.clock.mono()) {
                return Ok(Some(entry));
            }
            let clock = std::sync::Arc::clone(&waiters.clock);
            let entry = tokio::select! {
                entry = receiver => entry.ok(),
                () = clock.sleep(self.timeout) => None,
            };
            if let Some(entry) = &entry
                && lookup.filter.once
            {
                recent.take(entry, self.event);
            }
            Ok(entry)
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
        AuditQuery::new(GuildId::new(1).unwrap(), &[AuditLogActionType::MemberKick])
            .for_target(rda_model::id::UserId::new(target).unwrap())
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

    fn at(seconds: u64) -> Mono {
        Mono::ZERO + Duration::from_secs(seconds)
    }

    /// An event that arrived `seconds` after the start.
    fn event(seconds: u64) -> EventMark {
        EventMark {
            shard: 0,
            seq: Some(seconds),
            received_at: at(seconds),
        }
    }

    fn lookup(query: AuditQuery, filter: AuditFilter) -> Lookup {
        Lookup {
            guild: query.guild,
            target: query.target,
            actions: query.actions,
            filter,
            checks: Vec::new(),
        }
    }

    #[test]
    fn recent_entries_expire_and_the_newest_match_wins() {
        let recent = RecentEntries::default();
        let find = |target, seconds| {
            let lookup = lookup(kick(target), AuditFilter::default());
            recent.find(&lookup, &event(seconds), at(seconds))
        };
        recent.push(entry(1, 41, 20), at(0));
        recent.push(entry(1, 43, 20), at(10));
        assert!(find(41, 5).is_some());
        assert!(find(42, 5).is_none());
        assert!(find(41, 31).is_none(), "older than the window");
        assert!(find(43, 31).is_some());
    }

    #[test]
    fn a_kick_explains_one_removal() {
        let recent = RecentEntries::default();
        let kicked = lookup(kick(41), AuditFilter::once());
        recent.push(entry(1, 41, 20), at(0));
        assert!(recent.find(&kicked, &event(1), at(1)).is_some());
        assert!(
            recent.find(&kicked, &event(1), at(2)).is_some(),
            "another handler of the same event"
        );
        assert!(
            recent.find(&kicked, &event(3), at(3)).is_none(),
            "joined again and left"
        );
        recent.push(entry(1, 41, 20), at(3));
        assert!(
            recent.find(&kicked, &event(3), at(3)).is_none(),
            "the same entry sent twice"
        );
    }

    #[test]
    fn an_entry_long_before_the_event_is_not_its_own() {
        let recent = RecentEntries::default();
        let kicked = lookup(kick(41), AuditFilter::once());
        recent.push(entry(1, 41, 20), at(0));
        assert!(recent.find(&kicked, &event(10), at(10)).is_none());
        // The handler was late, not the event.
        assert!(recent.find(&kicked, &event(1), at(20)).is_some());
    }

    fn changed(changes: &Value) -> GuildAuditLogEntryCreate {
        let entry = json!({"id": "9", "guild_id": "1", "target_id": "41", "user_id": "7",
            "action_type": 24, "changes": changes});
        let dispatch = DispatchEvent::from_json(
            EventKind::GuildAuditLogEntryCreate,
            &mut entry.to_string().into_bytes(),
        )
        .unwrap();
        GuildAuditLogEntryCreate::from_dispatch(&dispatch).unwrap()
    }

    #[test]
    fn a_change_must_be_the_one_the_update_shows() {
        let (new, old) = (
            json!({"name": "rules", "topic": null, "nsfw": false, "tags": [1]}),
            json!({"name": "general", "topic": null, "nsfw": false, "tags": []}),
        );
        let fitting = |changes: Value| fits(&changed(&changes), &new, Some(&old));
        assert!(fitting(
            json!([{"key": "name", "old_value": "general", "new_value": "rules"}])
        ));
        assert!(!fitting(
            json!([{"key": "name", "old_value": "a", "new_value": "general"}])
        ));
        // It has that value, but not since this update.
        let topic = json!([{"key": "topic", "old_value": "Old topic"}]);
        assert!(!fitting(topic.clone()));
        assert!(
            fits(&changed(&topic), &new, None),
            "nothing to compare with"
        );
        // One of several is enough; what cannot be compared fits.
        assert!(fitting(json!([
            {"key": "topic", "old_value": "Old topic"},
            {"key": "name", "new_value": "rules"}
        ])));
        assert!(fitting(json!([{"key": "tags", "new_value": [1]}])));
        assert!(fitting(json!([{"key": "icon_hash", "new_value": "abc"}])));
        assert!(fitting(json!([])));
    }

    #[test]
    fn a_permission_entry_must_name_a_role_whose_permissions_changed() {
        let permission = |id: u64, allow: u64| -> ChannelPermissionOverwrite {
            let overwrite = json!({"id": id.to_string(), "type": 0,
                "allow": allow.to_string(), "deny": "0"});
            serde_json::from_value(overwrite).unwrap()
        };
        let of = |action: u8, role: u64| {
            let entry = json!({"id": "9", "guild_id": "1", "target_id": "41", "user_id": "7",
                "action_type": action, "options": {"id": role.to_string(), "type": "0"}});
            let mut json = entry.to_string().into_bytes();
            let kind = EventKind::GuildAuditLogEntryCreate;
            let dispatch = DispatchEvent::from_json(kind, &mut json).unwrap();
            GuildAuditLogEntryCreate::from_dispatch(&dispatch).unwrap()
        };
        let old = [
            permission(5, 1024),
            permission(6, 1024),
            permission(8, 1024),
        ];
        let new = [
            permission(5, 2048),
            permission(6, 1024),
            permission(7, 1024),
        ];
        for (action, role, fitting) in [(14, 5, true), (14, 6, false), (13, 7, true), (15, 8, true)]
        {
            let entry = of(action, role);
            assert_eq!(
                overwrite_fits(&entry, &new, Some(&old)),
                fitting,
                "role {role}"
            );
        }
        // Without the old channel, only what is there now tells.
        assert!(overwrite_fits(&of(14, 5), &new, None));
        assert!(overwrite_fits(&of(15, 8), &new, None));
        assert!(!overwrite_fits(&of(15, 5), &new, None));
        assert!(!overwrite_fits(&of(13, 8), &new, None));
    }

    #[test]
    fn times_are_the_same_whatever_their_precision() {
        let of = |text: &str| Scalar::of(&json!(text));
        assert_eq!(
            of("2026-01-02T03:04:05.678000+00:00"),
            of("2026-01-02T03:04:05+00:00")
        );
        assert_ne!(
            of("2026-01-02T03:04:05+00:00"),
            of("2026-01-02T03:05:05+00:00")
        );
    }
}
