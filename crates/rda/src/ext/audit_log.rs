//! Paging through a guild's audit log from
//! [`GuildIdExt::audit_log`](super::GuildIdExt::audit_log), newest entry
//! first.

use std::collections::VecDeque;
use std::fmt;

use rda_http::client::Http;
use rda_model::audit_log::{AuditLogActionType, AuditLogEntry, GuildAuditLog};
use rda_model::id::{AuditLogEntryId, GenericId, GuildId, Id, UserId};
use rda_model::permissions::Permissions;

use super::Gate;
use crate::error::{Error, Result};

// discord: developers/resources/audit-log.mdx, "Get Guild Audit Log":
// `limit` is 1 to 100.
const PAGE_SIZE_MAX: u8 = 100;

/// The entries of a guild's audit log, newest first, fetched one page at a
/// time as they are read. Made by
/// [`GuildIdExt::audit_log`](super::GuildIdExt::audit_log); narrow it with
/// the filters, then read entries with [`next`](Self::next) or whole pages
/// (with the users, webhooks and other objects the entries refer to) with
/// [`next_page`](Self::next_page).
///
/// Discord keeps audit log entries for 45 days. Reading needs the View
/// Audit Log permission; with the client's permission preflight on, a bot
/// known to lack it gets a `MissingPermissions` user error from the first
/// read and nothing is sent.
///
/// The pager stops after the [`limit`](Self::limit), at the
/// [`after`](Self::after) bound, or when Discord returns a page shorter
/// than requested (the end of the log). After an error it returns no more
/// entries; make a new pager, starting [`before`](Self::before) the
/// [`cursor`](Self::cursor), to try again.
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
/// use rda::model::audit_log::AuditLogActionType;
/// use rda::prelude::*;
///
/// let mut bans = ctx
///     .guild_id()?
///     .audit_log(&ctx)
///     .action(AuditLogActionType::MemberBanAdd)
///     .limit(20);
/// while let Some(entry) = bans.next().await {
///     let entry = entry?;
///     println!("{:?} banned {:?}: {:?}", entry.user_id, entry.target_id, entry.reason);
/// }
/// # Ok(()) }
/// ```
#[must_use = "an audit log pager fetches nothing until it is read"]
pub struct AuditLog {
    http: Http,
    gate: Gate,
    guild: GuildId,
    user: Option<UserId>,
    target: Option<GenericId>,
    action: Option<AuditLogActionType>,
    /// Entries below this ID are fetched next: the oldest entry seen so
    /// far, or the starting point.
    before: Option<AuditLogEntryId>,
    after: Option<AuditLogEntryId>,
    limit: Option<usize>,
    page_size: u8,
    returned: usize,
    buffer: VecDeque<AuditLogEntry>,
    checked: bool,
    done: bool,
}

impl AuditLog {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId) -> Self {
        Self {
            http,
            gate,
            guild,
            user: None,
            target: None,
            action: None,
            before: None,
            after: None,
            limit: None,
            page_size: PAGE_SIZE_MAX,
            returned: 0,
            buffer: VecDeque::new(),
            checked: false,
            done: false,
        }
    }

    /// Only entries for actions taken by `user` (a member or an app).
    pub fn user(mut self, user: UserId) -> Self {
        self.user = Some(user);
        self
    }

    /// Only entries whose target is `target`: the user, role, channel,
    /// webhook or other object the action affected.
    pub fn target<M>(mut self, target: Id<M>) -> Self {
        self.target = Some(target.cast());
        self
    }

    /// Only entries of the action type `action`, such as
    /// [`AuditLogActionType::MemberBanAdd`].
    pub fn action(mut self, action: AuditLogActionType) -> Self {
        self.action = Some(action);
        self
    }

    /// Starts below entry `entry`: only entries older than it. Use the
    /// [`cursor`](Self::cursor) of an earlier pager to continue where it
    /// stopped.
    pub fn before(mut self, entry: AuditLogEntryId) -> Self {
        self.before = Some(entry);
        self
    }

    /// Stops at entry `entry`: only entries newer than it. The order stays
    /// newest first; the pager ends once it reaches `entry`.
    pub fn after(mut self, entry: AuditLogEntryId) -> Self {
        self.after = Some(entry);
        self
    }

    /// Returns at most `limit` entries in total. Without it the pager
    /// reads to the end of the log.
    pub fn limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Asks Discord for `size` entries per request, 1 to 100 (the default
    /// is 100, the most Discord allows). A size out of range fails the
    /// first read with an internal error.
    pub fn page_size(mut self, size: u8) -> Self {
        self.page_size = size;
        self
    }

    /// The ID of the oldest entry read so far (or the
    /// [`before`](Self::before) starting point): pass it to `before` of a
    /// new pager to resume after a restart or an error.
    pub fn cursor(&self) -> Option<AuditLogEntryId> {
        self.before
    }

    /// The next entry, fetching the next page when the current one is
    /// used up; `None` at the end. Entries without an action type, which
    /// Discord sometimes sends, are skipped; [`next_page`](Self::next_page)
    /// keeps them.
    ///
    /// # Errors
    ///
    /// Yields an error, and then `None`, when [`next_page`](Self::next_page)
    /// fails.
    pub async fn next(&mut self) -> Option<Result<AuditLogEntry>> {
        loop {
            if let Some(entry) = self.buffer.pop_front() {
                return Some(Ok(entry));
            }
            match self.fetch().await {
                Ok(Some(page)) => {
                    // Discord sometimes sends an entry without an action
                    // type; it says nothing usable, so `next` skips it
                    // (pages keep it).
                    let (typed, untyped): (Vec<_>, Vec<_>) = page
                        .audit_log_entries
                        .into_iter()
                        .partition(|entry| entry.action_type.is_some());
                    if !untyped.is_empty() {
                        tracing::debug!(
                            skipped = untyped.len(),
                            "audit log: skipped entries without an action type"
                        );
                    }
                    self.buffer.extend(typed);
                }
                Ok(None) => return None,
                Err(error) => return Some(Err(error)),
            }
        }
    }

    /// The next page of entries, newest first, with the objects they
    /// refer to; `None` at the end. A page holds at most
    /// [`page_size`](Self::page_size) entries and is never empty.
    ///
    /// Entries that [`next`](Self::next) fetched but did not return yet
    /// are dropped, so read a pager either by entry or by page.
    ///
    /// # Errors
    ///
    /// An internal error for a page size outside 1 to 100; a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// lacks View Audit Log; otherwise when Discord rejects a request.
    /// The pager ends after an error.
    pub async fn next_page(&mut self) -> Result<Option<GuildAuditLog>> {
        self.buffer.clear();
        self.fetch().await
    }

    async fn fetch(&mut self) -> Result<Option<GuildAuditLog>> {
        let result = self.fetch_inner().await;
        if result.is_err() {
            self.done = true;
        }
        result
    }

    async fn fetch_inner(&mut self) -> Result<Option<GuildAuditLog>> {
        if self.done {
            return Ok(None);
        }
        if !self.checked {
            if !(1..=PAGE_SIZE_MAX).contains(&self.page_size) {
                return Err(Error::internal(
                    "an audit log page holds 1 to 100 entries; fix `page_size`",
                ));
            }
            // discord: developers/resources/audit-log.mdx, "Get Guild Audit
            // Log": needs VIEW_AUDIT_LOG.
            self.gate.guild(self.guild, Permissions::VIEW_AUDIT_LOG)?;
            self.checked = true;
        }
        while !self.done {
            let remaining = self
                .limit
                .map_or(usize::MAX, |limit| limit.saturating_sub(self.returned));
            if remaining == 0 {
                self.done = true;
                break;
            }
            let size = self
                .page_size
                .min(u8::try_from(remaining).unwrap_or(u8::MAX));
            let mut request = self
                .http
                .list_guild_audit_log_entries(self.guild)
                .limit(u64::from(size));
            if let Some(user) = self.user {
                request = request.user_id(user);
            }
            if let Some(target) = self.target {
                request = request.target_id(target);
            }
            if let Some(action) = self.action {
                request = request.action_type(action);
            }
            // Always page with `before` (or neither, which starts at the
            // newest entry): Discord sorts newest first then. `after` would
            // flip the order, so that bound is applied here instead.
            // discord: developers/resources/audit-log.mdx, "Get Guild Audit
            // Log": `before` sorts by ID descending, `after` ascending.
            if let Some(before) = self.before {
                request = request.before(before);
            }
            let mut page = request.await?;
            if page.audit_log_entries.len() < usize::from(size) {
                // A short or empty page: the log has no more entries.
                self.done = true;
            }
            let previous = self.before;
            if let Some(oldest) = page.audit_log_entries.iter().map(|entry| entry.id).min() {
                if previous.is_some_and(|previous| oldest >= previous) {
                    // No progress: stop instead of asking for the same page
                    // again.
                    self.done = true;
                }
                self.before = Some(oldest);
            }
            let after = self.after;
            page.audit_log_entries.retain(|entry| {
                previous.is_none_or(|previous| entry.id < previous)
                    && after.is_none_or(|after| entry.id > after)
            });
            if let Some(after) = after
                && self.before.is_some_and(|oldest| oldest <= after)
            {
                self.done = true;
            }
            page.audit_log_entries.truncate(remaining);
            if !page.audit_log_entries.is_empty() {
                self.returned += page.audit_log_entries.len();
                return Ok(Some(page));
            }
        }
        Ok(None)
    }
}

impl fmt::Debug for AuditLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuditLog")
            .field("guild", &self.guild)
            .field("user", &self.user)
            .field("target", &self.target)
            .field("action", &self.action)
            .field("before", &self.before)
            .field("after", &self.after)
            .field("limit", &self.limit)
            .field("page_size", &self.page_size)
            .field("returned", &self.returned)
            .field("done", &self.done)
            .finish_non_exhaustive()
    }
}
