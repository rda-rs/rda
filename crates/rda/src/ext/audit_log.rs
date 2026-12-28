//! Paging through a guild's audit log from
//! [`GuildIdExt::audit_log`](super::GuildIdExt::audit_log), newest entry
//! first.

use std::fmt;

use rda_http::client::{Http, Priority};
use rda_http::paginate::{Bound, Cursor, CursorError, Key, KeyKind, Order, Paginator};
use rda_model::audit_log::{AuditLogActionType, AuditLogEntry, GuildAuditLog};
use rda_model::id::marker::AuditLogEntryMarker;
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
/// entries; make a new pager and [`resume`](Self::resume) it from the
/// [`checkpoint`](Self::checkpoint) to try again. The bounds take an
/// entry ID or a [`Timestamp`](rda_model::timestamp::Timestamp), such as
/// "the entries of the last day".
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
    /// The requested page size, checked on the first read.
    page_size: u8,
    pages: Paginator<AuditLogEntry>,
    checked: bool,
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
            page_size: PAGE_SIZE_MAX,
            // Always page with `before` (or neither, which starts at the
            // newest entry): Discord sorts newest first then. `after` would
            // flip the order, so that bound is the engine's far bound.
            // discord: developers/resources/audit-log.mdx, "Get Guild Audit
            // Log": `before` sorts by ID descending, `after` ascending.
            pages: Paginator::new(Order::Descending, PAGE_SIZE_MAX.into(), |entry| {
                Key::from(entry.id)
            }),
            checked: false,
        }
    }

    /// Only entries for actions taken by `user` (a member or an app).
    pub fn user(mut self, user: impl Into<UserId>) -> Self {
        self.user = Some(user.into());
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

    /// Starts below `bound`: only entries older than the entry ID, or
    /// made strictly before the time. Use the [`cursor`](Self::cursor) of
    /// an earlier pager to continue where it stopped.
    pub fn before(mut self, bound: impl Into<Bound<AuditLogEntryMarker>>) -> Self {
        self.pages
            .set_start(bound.into().before_id().map(Key::from));
        self
    }

    /// Stops at `bound`: only entries newer than the entry ID, or made
    /// strictly after the time. The order stays newest first; the pager
    /// ends once it reaches the bound.
    pub fn after(mut self, bound: impl Into<Bound<AuditLogEntryMarker>>) -> Self {
        self.pages.set_stop(bound.into().after_id().map(Key::from));
        self
    }

    /// Returns at most `limit` entries in total. Without it the pager
    /// reads to the end of the log.
    pub fn limit(mut self, limit: usize) -> Self {
        self.pages.set_limit(Some(limit));
        self
    }

    /// Asks Discord for `size` entries per request, 1 to 100 (the default
    /// is 100, the most Discord allows). A size out of range fails the
    /// first read with an internal error.
    pub fn page_size(mut self, size: u8) -> Self {
        self.page_size = size;
        self
    }

    /// The priority of the page requests (see
    /// [`Request::priority`](rda_http::request::Request::priority)).
    ///
    /// Without one, the first page goes with the default priority (that of
    /// the enclosing [`Priority::scope`], or `Realtime`) and the pages after
    /// it as [`Priority::Background`], so a long walk does not hold up the
    /// bot's replies under a contended rate limit; see
    /// [`Paginator::set_priority`](rda_http::paginate::Paginator::set_priority). Set
    /// [`Priority::Realtime`] to send every page as realtime work, or
    /// [`Priority::Bulk`] for a mass export.
    pub fn priority(mut self, priority: Priority) -> Self {
        self.pages.set_priority(Some(priority));
        self
    }

    /// Fetches at most `pages` pages, then ends the walk (the items of the
    /// last page are still given). A walk ended this way can go on later
    /// from its checkpoint, so a job can walk a long list a few pages per
    /// run. Without it the walk fetches until the list ends.
    pub fn max_pages(mut self, pages: u32) -> Self {
        self.pages.set_max_pages(Some(pages));
        self
    }

    /// The ID of the oldest entry read so far (or the
    /// [`before`](Self::before) starting point): pass it to `before` of a
    /// new pager to resume after a restart or an error.
    pub fn cursor(&self) -> Option<AuditLogEntryId> {
        self.pages.position().and_then(Key::id)
    }

    /// Where the walk is, as a storable [`Cursor`]: after the last entry
    /// read, or [`Cursor::end`] once the log was read to its end (or to
    /// the [`after`](Self::after) bound). Pass it to
    /// [`resume`](Self::resume) of a new pager with the same filters.
    pub fn checkpoint(&self) -> Cursor {
        self.pages.cursor()
    }

    /// Continues a walk saved with [`checkpoint`](Self::checkpoint): only
    /// entries older than its position are read, and nothing at all for a
    /// finished cursor. It replaces a [`before`](Self::before) bound.
    ///
    /// # Errors
    ///
    /// [`CursorError::WrongKind`] for a time cursor (the audit log is
    /// paged by entry ID), which most likely came from another kind of
    /// pager.
    pub fn resume(mut self, cursor: Cursor) -> std::result::Result<Self, CursorError> {
        self.pages.resume(cursor, KeyKind::Id)?;
        Ok(self)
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
            while let Some(entry) = self.pages.pop() {
                if entry.action_type.is_some() {
                    return Some(Ok(entry));
                }
                // Discord sometimes sends an entry without an action type;
                // it says nothing usable, so `next` skips it (pages keep
                // it).
                tracing::debug!("audit log: skipped an entry without an action type");
            }
            match self.fetch().await {
                Ok(Some(_)) => {}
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
        self.pages.discard_buffered();
        let Some(mut page) = self.fetch().await? else {
            return Ok(None);
        };
        page.audit_log_entries = self.pages.drain();
        Ok(Some(page))
    }

    /// Fetches pages until one has entries to give, which wait in the
    /// paginator; returns that page without its entries, or `None` at the
    /// end.
    async fn fetch(&mut self) -> Result<Option<GuildAuditLog>> {
        let result = self.fetch_inner().await;
        if result.is_err() {
            self.pages.fail();
        }
        result
    }

    async fn fetch_inner(&mut self) -> Result<Option<GuildAuditLog>> {
        if self.pages.is_done() {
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
            self.pages.set_page_size(self.page_size.into());
            self.checked = true;
        }
        while let Some(next) = self.pages.next_request() {
            let mut request = self
                .http
                .api()
                .list_guild_audit_log_entries(self.guild)
                .limit(next.size.into());
            if let Some(user) = self.user {
                request = request.user_id(user);
            }
            if let Some(target) = self.target {
                request = request.target_id(target);
            }
            if let Some(action) = self.action {
                request = request.action_type(action);
            }
            if let Some(before) = next.from.and_then(Key::id::<AuditLogEntryMarker>) {
                request = request.before(before);
            }
            if let Some(priority) = next.priority {
                request = request.priority(priority);
            }
            let mut page = request.await?;
            let entries = std::mem::take(&mut page.audit_log_entries);
            self.pages.accept(entries, None);
            if self.pages.buffered() > 0 {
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
            .field("page_size", &self.page_size)
            .field("pages", &self.pages)
            .finish_non_exhaustive()
    }
}
