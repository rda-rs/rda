//! Pagers over guild members, bans, channel messages, archived threads
//! (all of a channel's, or the private ones the bot joined), a thread's
//! members, an application's entitlements, a user's subscriptions to a SKU
//! and the users subscribed to a scheduled event.

use rda_model::channel::{Thread, ThreadMember};
use rda_model::guild::{GuildBan, GuildMember};
use rda_model::id::marker::{
    ChannelMarker, EntitlementMarker, MessageMarker, SubscriptionMarker, UserMarker,
};
use rda_model::id::{
    ApplicationId, ChannelId, EntitlementId, GuildId, MessageId, ScheduledEventId, SkuId,
    SubscriptionId, UserId,
};
use rda_model::message::Message;
use rda_model::monetization::{Entitlement, Subscription};
use rda_model::scheduled_event::ScheduledEventUser;
use rda_model::timestamp::Timestamp;

use super::{Cursor, CursorError, Key, KeyKind, Order, PageRequest, Paginator};
use crate::client::{Http, Priority};
use crate::error::HttpError;

// discord: developers/resources/guild.mdx, "List Guild Members": `limit`
// is 1 to 1000 (default 1), `after` is a user ID, members come in
// ascending user ID order.
/// The most members Discord returns in one page.
pub const MAX_MEMBERS_PAGE: u16 = 1000;
// discord: developers/resources/guild.mdx, "Get Guild Bans": `limit` up to
// 1000 (default 1000); users always come in ascending user ID order.
/// The most bans Discord returns in one page.
pub const MAX_BANS_PAGE: u16 = 1000;
// discord: developers/resources/message.mdx, "Get Channel Messages":
// `limit` is 1 to 100 (default 50); `before` and `after` are message IDs.
/// The most messages Discord returns in one page.
pub const MAX_MESSAGES_PAGE: u16 = 100;
// discord: discord-api-spec openapi.json, "/channels/{channel_id}/threads/
// archived/public" and its private and joined variants: `limit` is 2 to 100.
/// The most archived threads Discord returns in one page, and the page size
/// the walks ask for.
pub const ARCHIVED_THREADS_PAGE: u16 = 100;
// discord: developers/resources/entitlement.mdx, "List Entitlements":
// `limit` is 1 to 100 (default 100); `before` and `after` are entitlement
// IDs.
/// The most entitlements Discord returns in one page.
pub const MAX_ENTITLEMENTS_PAGE: u16 = 100;
// discord: developers/resources/guild-scheduled-event.mdx, "Get Guild
// Scheduled Event Users": `limit` up to 100 (default 100); users always
// come in ascending user ID order.
/// The most scheduled event subscribers Discord returns in one page.
pub const MAX_EVENT_USERS_PAGE: u16 = 100;
// discord: developers/resources/channel.mdx, "List Thread Members": `limit`
// is 1 to 100 (default 100) and `after` a user ID, both only with
// `with_member`.
/// The most thread members Discord returns in one page.
pub const MAX_THREAD_MEMBERS_PAGE: u16 = 100;
// discord: developers/resources/subscription.mdx, "List SKU Subscriptions":
// `limit` is 1 to 100 (default 50); `before` and `after` are subscription
// IDs.
/// The most subscriptions Discord returns in one page.
pub const MAX_SUBSCRIPTIONS_PAGE: u16 = 100;

/// The `limit` of a page of archived threads: Discord refuses to give a
/// single one. The pager drops what is more than its own limit.
fn thread_limit(page: &PageRequest) -> u64 {
    page.size.max(2).into()
}

/// The methods every pager here shares; `$item` names what it walks,
/// `$kind` the [`KeyKind`] of its cursor.
macro_rules! pager_methods {
    ($item:literal, $max:expr, $kind:expr) => {
        #[doc = concat!("Gives at most `limit` ", $item, " in total; the last page asks only")]
        /// for what is still needed. Without it the whole list is given.
        pub fn limit(mut self, limit: usize) -> Self {
            self.pages.set_limit(Some(limit));
            self
        }

        #[doc = concat!("How many ", $item, " to ask for per request, from 1 to")]
        #[doc = concat!("`", stringify!($max), "` (the default); values outside that range")]
        /// are clamped into it.
        pub fn page_size(mut self, size: u16) -> Self {
            self.pages.set_page_size(size);
            self
        }

        /// The priority of the page requests (see
        /// [`Request::priority`](crate::request::Request::priority)).
        ///
        /// Without one, the first page goes with the default priority (that of
        /// the enclosing [`Priority::scope`], or `Realtime`) and the pages after
        /// it as [`Priority::Background`], so a long walk does not hold up the
        /// bot's replies under a contended rate limit; see
        /// [`Paginator::set_priority`]. Set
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

        /// Where the walk is: after the last item given, or
        /// [`Cursor::end`] once the list was walked to its end. Pass it to
        /// [`resume`](Self::resume) of a new pager for the same list to
        /// continue there.
        pub fn checkpoint(&self) -> Cursor {
            self.pages.cursor()
        }

        /// Continues a walk saved with [`checkpoint`](Self::checkpoint):
        /// only items after its position are given, and nothing at all for
        /// a finished cursor.
        ///
        /// # Errors
        ///
        /// [`CursorError::WrongKind`] for a cursor of the other kind (ID
        /// or time), which most likely came from another kind of pager.
        pub fn resume(mut self, cursor: Cursor) -> Result<Self, CursorError> {
            self.pages.resume(cursor, $kind)?;
            Ok(self)
        }

        #[doc = concat!("Every remaining one of the ", $item, " (up to the")]
        /// [`limit`](Self::limit)), fetching all the pages.
        ///
        /// # Errors
        ///
        /// The first failed page request; the items fetched before it are
        /// dropped.
        pub async fn collect(mut self) -> Result<Vec<<Self as Walk>::Item>, HttpError> {
            let mut items = Vec::new();
            while let Some(item) = self.next().await {
                items.push(item?);
            }
            Ok(items)
        }

        #[doc = concat!("The next one of the ", $item, ", fetching the next page when")]
        /// needed; `None` once the walk has ended.
        ///
        /// # Errors
        ///
        /// The error of a page request, such as missing access. The walk
        /// ends after an error.
        pub async fn next(&mut self) -> Option<Result<<Self as Walk>::Item, HttpError>> {
            while let Some(page) = self.pages.next_request() {
                match self.fetch(page).await {
                    Ok((mut items, has_more)) => {
                        // The engine takes a page in walk order; Discord
                        // does not promise one for every list.
                        let order = self.pages.order();
                        let key = <Self as Walk>::key;
                        items.sort_by(|a, b| {
                            match order {
                                Order::Ascending => key(a).partial_cmp(&key(b)),
                                Order::Descending => key(b).partial_cmp(&key(a)),
                            }
                            .unwrap_or(std::cmp::Ordering::Equal)
                        });
                        self.pages.accept(items, has_more);
                        self.http.count_page(self.route());
                    }
                    Err(error) => {
                        self.pages.fail();
                        return Some(Err(error));
                    }
                }
            }
            self.pages.pop().map(Ok)
        }
    };
}

/// What one of the paged lists here yields and how its items are sorted.
///
/// Implemented by [`GuildMembers`], [`GuildBans`], [`ChannelMessages`],
/// [`ArchivedThreads`], [`JoinedPrivateArchivedThreads`],
/// [`ThreadMembers`], [`Entitlements`], [`Subscriptions`] and
/// [`ScheduledEventUsers`]; their `next` and `collect` return `Self::Item`.
/// The key keeps the walk going from the last item
/// seen, so items that arrive or go away meanwhile neither repeat nor
/// stop it.
pub trait Walk {
    /// The item the list yields, such as a guild member.
    type Item;
    /// The key the list is sorted by: the ID a page continues after.
    fn key(item: &Self::Item) -> Key;
}

/// A guild's members, a page at a time, in ascending order of user ID.
/// From [`Http::guild_members`].
///
/// Needs the `GUILD_MEMBERS` privileged intent to be enabled for the
/// application. Members who join or leave during the walk may or may not
/// show up; a member is given once even if a page boundary repeats them.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, guild: rda_model::id::GuildId)
/// # -> Result<(), rda_http::error::HttpError> {
/// let mut members = http.guild_members(guild);
/// while let Some(member) = members.next().await {
///     println!("{}", member?.user.username);
/// }
/// # Ok(())
/// # }
/// ```
#[must_use = "a pager does nothing until `next` or `collect` is awaited"]
#[derive(Debug)]
pub struct GuildMembers {
    http: Http,
    guild: GuildId,
    pages: Paginator<GuildMember>,
}

impl Walk for GuildMembers {
    type Item = GuildMember;
    fn key(member: &GuildMember) -> Key {
        Key::from(member.user.id)
    }
}

impl GuildMembers {
    /// Starts after the user `user`: only members with a higher user ID
    /// are given.
    pub fn after(mut self, user: UserId) -> Self {
        self.pages.set_start(Some(user.into()));
        self
    }

    pager_methods!("members", 1000, KeyKind::Id);

    fn route(&self) -> &'static str {
        "/guilds/{guild_id}/members"
    }

    async fn fetch(
        &self,
        page: PageRequest,
    ) -> Result<(Vec<GuildMember>, Option<bool>), HttpError> {
        let mut request = self
            .http
            .api()
            .list_guild_members(self.guild)
            .limit(page.size.into());
        if let Some(after) = page.from.and_then(Key::id::<UserMarker>) {
            request = request.after(after);
        }
        if let Some(priority) = page.priority {
            request = request.priority(priority);
        }
        Ok((request.await?, None))
    }
}

/// A guild's bans, a page at a time, in ascending order of the banned
/// user's ID. From [`Http::guild_bans`]. Needs the `BAN_MEMBERS`
/// permission.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, guild: rda_model::id::GuildId)
/// # -> Result<(), rda_http::error::HttpError> {
/// let bans = http.guild_bans(guild).collect().await?;
/// println!("{} bans", bans.len());
/// # Ok(())
/// # }
/// ```
#[must_use = "a pager does nothing until `next` or `collect` is awaited"]
#[derive(Debug)]
pub struct GuildBans {
    http: Http,
    guild: GuildId,
    pages: Paginator<GuildBan>,
}

impl Walk for GuildBans {
    type Item = GuildBan;
    fn key(ban: &GuildBan) -> Key {
        Key::from(ban.user.id)
    }
}

impl GuildBans {
    /// Starts after the user `user`: only bans of users with a higher ID
    /// are given.
    pub fn after(mut self, user: UserId) -> Self {
        self.pages.set_start(Some(user.into()));
        self
    }

    pager_methods!("bans", 1000, KeyKind::Id);

    fn route(&self) -> &'static str {
        "/guilds/{guild_id}/bans"
    }

    async fn fetch(&self, page: PageRequest) -> Result<(Vec<GuildBan>, Option<bool>), HttpError> {
        let mut request = self
            .http
            .api()
            .list_guild_bans(self.guild)
            .limit(page.size.into());
        if let Some(after) = page.from.and_then(Key::id::<UserMarker>) {
            request = request.after(after);
        }
        if let Some(priority) = page.priority {
            request = request.priority(priority);
        }
        Ok((request.await?, None))
    }
}

/// A channel's messages, a page at a time: newest first by default, or
/// oldest first with [`oldest_first`](Self::oldest_first). From
/// [`Http::channel_messages`]. Needs `VIEW_CHANNEL` and
/// `READ_MESSAGE_HISTORY`.
///
/// Messages sent during a newest-first walk are not given (they are newer
/// than where it started); an oldest-first walk reaches them.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, channel: rda_model::id::ChannelId)
/// # -> Result<(), rda_http::error::HttpError> {
/// let last_500 = http.channel_messages(channel).limit(500).collect().await?;
/// # let _ = last_500;
/// # Ok(())
/// # }
/// ```
#[must_use = "a pager does nothing until `next` or `collect` is awaited"]
#[derive(Debug)]
pub struct ChannelMessages {
    http: Http,
    channel: ChannelId,
    pages: Paginator<Message>,
    /// Only messages older than this one, from [`before`](Self::before).
    before: Option<MessageId>,
    /// Only messages newer than this one, from [`after`](Self::after).
    after: Option<MessageId>,
}

impl Walk for ChannelMessages {
    type Item = Message;
    fn key(message: &Message) -> Key {
        Key::from(message.id)
    }
}

impl ChannelMessages {
    /// Walks from the oldest message to the newest instead. Call it before
    /// [`from`](Self::from) and [`resume`](Self::resume).
    ///
    /// The [`limit`](Self::limit), page size, priority, page bound and the
    /// [`before`](Self::before) and [`after`](Self::after) bounds are
    /// kept.
    pub fn oldest_first(mut self) -> Self {
        let mut pages = Paginator::new(Order::Ascending, MAX_MESSAGES_PAGE, <Self as Walk>::key);
        pages.set_page_size(self.pages.page_size());
        pages.set_priority(self.pages.priority());
        pages.set_max_pages(self.pages.max_pages());
        pages.set_limit(self.pages.limit());
        self.pages = pages;
        self.apply_bounds();
        self
    }

    /// Starts after the message `message` in walk order: older messages
    /// for a newest-first walk, newer ones for an oldest-first walk.
    pub fn from(mut self, message: MessageId) -> Self {
        self.pages.set_start(Some(message.into()));
        self
    }

    /// Gives only messages older than `message` (sent before it), in
    /// either walk order. A newest-first walk starts right before it; an
    /// oldest-first walk ends there.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(http: rda_http::client::Http, channel: rda_model::id::ChannelId,
    /// #     message: rda_model::id::MessageId) -> Result<(), rda_http::error::HttpError> {
    /// // The 10 messages right before `message`, newest first.
    /// let context = http.channel_messages(channel).before(message).limit(10).collect().await?;
    /// # let _ = context;
    /// # Ok(())
    /// # }
    /// ```
    pub fn before(mut self, message: MessageId) -> Self {
        self.before = Some(message);
        self.apply_bounds();
        self
    }

    /// Gives only messages newer than `message` (sent after it), in either
    /// walk order. A newest-first walk ends there (it starts at the newest
    /// message and walks back to `message`); combine it with
    /// [`oldest_first`](Self::oldest_first) to start right after it
    /// instead, which also reaches messages sent during the walk.
    pub fn after(mut self, message: MessageId) -> Self {
        self.after = Some(message);
        self.apply_bounds();
        self
    }

    /// Sets the walk's start and stop from the `before` and `after`
    /// bounds, for the current order.
    fn apply_bounds(&mut self) {
        let (start, stop) = match self.pages.order() {
            Order::Descending => (self.before, self.after),
            Order::Ascending => (self.after, self.before),
        };
        if let Some(start) = start {
            self.pages.set_start(Some(start.into()));
        }
        self.pages.set_stop(stop.map(Into::into));
    }

    pager_methods!("messages", 100, KeyKind::Id);

    fn route(&self) -> &'static str {
        "/channels/{channel_id}/messages"
    }

    async fn fetch(&self, page: PageRequest) -> Result<(Vec<Message>, Option<bool>), HttpError> {
        let mut request = self
            .http
            .api()
            .list_messages(self.channel)
            .limit(page.size.into());
        match (
            self.pages.order(),
            page.from.and_then(Key::id::<MessageMarker>),
        ) {
            (Order::Descending, Some(before)) => request = request.before(before),
            (Order::Ascending, Some(after)) => request = request.after(after),
            // An oldest-first walk from the beginning: after the lowest ID.
            (Order::Ascending, None) => {
                request = request.after(MessageId::from_nonzero(std::num::NonZeroU64::MIN))
            }
            (Order::Descending, None) => {}
        }
        if let Some(priority) = page.priority {
            request = request.priority(priority);
        }
        Ok((request.await?, None))
    }
}

/// A channel's archived threads, a page at a time, most recently archived
/// first. From [`Http::public_archived_threads`] and
/// [`Http::private_archived_threads`].
///
/// Each page also carries the bot's own thread memberships; this pager
/// gives the threads only.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, channel: rda_model::id::ChannelId)
/// # -> Result<(), rda_http::error::HttpError> {
/// let mut threads = http.public_archived_threads(channel);
/// while let Some(thread) = threads.next().await {
///     println!("{}", thread?.name);
/// }
/// # Ok(())
/// # }
/// ```
#[must_use = "a pager does nothing until `next` or `collect` is awaited"]
#[derive(Debug)]
pub struct ArchivedThreads {
    http: Http,
    channel: ChannelId,
    private: bool,
    pages: Paginator<Thread>,
}

impl Walk for ArchivedThreads {
    type Item = Thread;
    fn key(thread: &Thread) -> Key {
        // A thread is archived after it was created, so its creation time
        // stands in when Discord leaves the archive time out.
        let created = || Timestamp::from_unix_millis(thread.id.created_at().as_unix_millis());
        thread
            .thread_metadata
            .archive_timestamp
            .or_else(created)
            .map_or(Key::from(thread.id), Key::from)
    }
}

impl ArchivedThreads {
    /// Starts before `time`: only threads archived earlier are given.
    pub fn before(mut self, time: Timestamp) -> Self {
        self.pages.set_start(Some(time.into()));
        self
    }

    pager_methods!("threads", 100, KeyKind::Time);

    fn route(&self) -> &'static str {
        if self.private {
            "/channels/{channel_id}/threads/archived/private"
        } else {
            "/channels/{channel_id}/threads/archived/public"
        }
    }

    async fn fetch(&self, page: PageRequest) -> Result<(Vec<Thread>, Option<bool>), HttpError> {
        let before = page.from.and_then(Key::time);
        let threads = if self.private {
            let mut request = self
                .http
                .api()
                .list_private_archived_threads(self.channel)
                .limit(thread_limit(&page));
            if let Some(before) = before {
                request = request.before(before);
            }
            if let Some(priority) = page.priority {
                request = request.priority(priority);
            }
            request.await?
        } else {
            let mut request = self
                .http
                .api()
                .list_public_archived_threads(self.channel)
                .limit(thread_limit(&page));
            if let Some(before) = before {
                request = request.before(before);
            }
            if let Some(priority) = page.priority {
                request = request.priority(priority);
            }
            request.await?
        };
        Ok((threads.threads, Some(threads.has_more)))
    }
}

/// The archived private threads of a channel that the bot has joined, a
/// page at a time, newest thread first (descending thread ID). From
/// [`Http::joined_private_archived_threads`]. Needs only
/// `READ_MESSAGE_HISTORY`, unlike
/// [`Http::private_archived_threads`], which lists every archived private
/// thread and also needs `MANAGE_THREADS`.
///
/// Discord sorts this list by thread ID, not by archive time, and its
/// `before` cursor is a thread ID; so [`before`](Self::before) takes a
/// thread, and a [`checkpoint`](Self::checkpoint) is an ID cursor that
/// the time-sorted [`ArchivedThreads`] refuses. Each page also carries the
/// bot's thread memberships; this pager gives the threads only.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, channel: rda_model::id::ChannelId)
/// # -> Result<(), rda_http::error::HttpError> {
/// let mut threads = http.joined_private_archived_threads(channel);
/// while let Some(thread) = threads.next().await {
///     println!("{}", thread?.name);
/// }
/// # Ok(())
/// # }
/// ```
#[must_use = "a pager does nothing until `next` or `collect` is awaited"]
#[derive(Debug)]
pub struct JoinedPrivateArchivedThreads {
    http: Http,
    channel: ChannelId,
    pages: Paginator<Thread>,
}

impl Walk for JoinedPrivateArchivedThreads {
    type Item = Thread;
    fn key(thread: &Thread) -> Key {
        Key::from(thread.id)
    }
}

impl JoinedPrivateArchivedThreads {
    /// Starts before the thread `thread`: only threads with a lower ID
    /// (created earlier) are given.
    pub fn before(mut self, thread: ChannelId) -> Self {
        self.pages.set_start(Some(thread.into()));
        self
    }

    pager_methods!("threads", 100, KeyKind::Id);

    fn route(&self) -> &'static str {
        "/channels/{channel_id}/users/@me/threads/archived/private"
    }

    async fn fetch(&self, page: PageRequest) -> Result<(Vec<Thread>, Option<bool>), HttpError> {
        // discord: developers/resources/channel.mdx, "List Joined Private
        // Archived Threads": threads are ordered by `id` descending and
        // `before` is a snowflake (the other archived lists take an
        // ISO8601 timestamp).
        let mut request = self
            .http
            .api()
            .list_my_private_archived_threads(self.channel)
            .limit(thread_limit(&page));
        if let Some(before) = page.from.and_then(Key::id::<ChannelMarker>) {
            request = request.before(before);
        }
        if let Some(priority) = page.priority {
            request = request.priority(priority);
        }
        let threads = request.await?;
        Ok((threads.threads, Some(threads.has_more)))
    }
}

/// An application's entitlements, a page at a time, oldest first
/// (ascending entitlement ID). From [`Http::entitlements`].
///
/// Without filters it walks every entitlement of the application, active
/// and ended; narrow it to one [`user`](Self::user) or
/// [`guild`](Self::guild), to some [`skus`](Self::skus), or leave out
/// ended ones with [`exclude_ended`](Self::exclude_ended). Deleted
/// entitlements are left out unless
/// [`exclude_deleted(false)`](Self::exclude_deleted) asks for them.
///
/// Discord does not say whether it filters (by SKU, ended or deleted)
/// before or after it cuts a page to `limit`, so a filtered page may come
/// back short while later entitlements still match. With any of those
/// filters in effect, deleted ones being left out by default included,
/// the pager therefore asks for pages until one comes back empty, which
/// costs one request more at the end. Only with
/// `exclude_deleted(false)`, no SKUs and ended ones included does a short
/// page end the walk.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, app: rda_model::id::ApplicationId,
/// # user: rda_model::id::UserId) -> Result<(), rda_http::error::HttpError> {
/// let mut owned = http.entitlements(app).user(user).exclude_ended(true);
/// while let Some(entitlement) = owned.next().await {
///     println!("{} owns SKU {}", user, entitlement?.sku_id);
/// }
/// # Ok(())
/// # }
/// ```
#[must_use = "a pager does nothing until `next` or `collect` is awaited"]
#[derive(Debug)]
pub struct Entitlements {
    http: Http,
    application: ApplicationId,
    user: Option<UserId>,
    guild: Option<GuildId>,
    skus: String,
    exclude_ended: Option<bool>,
    exclude_deleted: Option<bool>,
    pages: Paginator<Entitlement>,
}

impl Walk for Entitlements {
    type Item = Entitlement;
    fn key(entitlement: &Entitlement) -> Key {
        Key::from(entitlement.id)
    }
}

impl Entitlements {
    /// Only the entitlements of user `user`.
    pub fn user(mut self, user: UserId) -> Self {
        self.user = Some(user);
        self
    }

    /// Only the entitlements of guild `guild`.
    pub fn guild(mut self, guild: GuildId) -> Self {
        self.guild = Some(guild);
        self
    }

    /// Only entitlements to one of `skus`. Calling it again adds to the
    /// list.
    pub fn skus(mut self, skus: impl IntoIterator<Item = SkuId>) -> Self {
        for sku in skus {
            if !self.skus.is_empty() {
                self.skus.push(',');
            }
            self.skus.push_str(&sku.get().to_string());
        }
        self
    }

    /// Whether to leave out entitlements that have ended. Discord's
    /// default is to include them.
    pub fn exclude_ended(mut self, exclude: bool) -> Self {
        self.exclude_ended = Some(exclude);
        self
    }

    /// Whether to leave out deleted entitlements. Discord's default is to
    /// leave them out.
    pub fn exclude_deleted(mut self, exclude: bool) -> Self {
        self.exclude_deleted = Some(exclude);
        self
    }

    /// Starts after the entitlement `entitlement`: only entitlements with
    /// a higher ID (created later) are given.
    pub fn after(mut self, entitlement: EntitlementId) -> Self {
        self.pages.set_start(Some(entitlement.into()));
        self
    }

    pager_methods!("entitlements", 100, KeyKind::Id);

    fn route(&self) -> &'static str {
        "/applications/{application_id}/entitlements"
    }

    async fn fetch(
        &self,
        page: PageRequest,
    ) -> Result<(Vec<Entitlement>, Option<bool>), HttpError> {
        // Always page with `after`, from the lowest possible ID on the
        // first page: Discord sorts the list by ascending ID, and `after`
        // makes it start at the oldest entitlement rather than wherever a
        // request without bounds starts.
        let after = page
            .from
            .and_then(Key::id::<EntitlementMarker>)
            .unwrap_or(EntitlementId::from_nonzero(std::num::NonZeroU64::MIN));
        let mut request = self
            .http
            .api()
            .get_entitlements(self.application)
            .after(after)
            .limit(page.size.into());
        if let Some(user) = self.user {
            request = request.user_id(user);
        }
        if let Some(guild) = self.guild {
            request = request.guild_id(guild);
        }
        if !self.skus.is_empty() {
            request = request.sku_ids(&self.skus);
        }
        if let Some(exclude) = self.exclude_ended {
            request = request.exclude_ended(exclude);
        }
        if let Some(exclude) = self.exclude_deleted {
            request = request.exclude_deleted(exclude);
        }
        if let Some(priority) = page.priority {
            request = request.priority(priority);
        }
        let entitlements = request.await?;
        // discord: developers/resources/entitlement.mdx, "List
        // Entitlements": `exclude_deleted` defaults to true; whether the
        // filters apply before or after `limit` is not documented, so a
        // short filtered page is not taken as the last one.
        let filtered = !self.skus.is_empty()
            || self.exclude_ended == Some(true)
            || self.exclude_deleted != Some(false);
        let has_more = filtered.then_some(!entitlements.is_empty());
        Ok((entitlements, has_more))
    }
}

/// The users subscribed to a guild scheduled event, a page at a time, in
/// ascending order of user ID. From [`Http::scheduled_event_users`].
///
/// Each item says who subscribed; with
/// [`with_member`](Self::with_member) it also carries the user's guild
/// member object when they are still in the guild. Users who subscribe or
/// unsubscribe during the walk may or may not show up.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, guild: rda_model::id::GuildId,
/// # event: rda_model::id::ScheduledEventId) -> Result<(), rda_http::error::HttpError> {
/// let mut users = http.scheduled_event_users(guild, event).with_member();
/// while let Some(subscriber) = users.next().await {
///     println!("{} is interested", subscriber?.user_id);
/// }
/// # Ok(())
/// # }
/// ```
#[must_use = "a pager does nothing until `next` or `collect` is awaited"]
#[derive(Debug)]
pub struct ScheduledEventUsers {
    http: Http,
    guild: GuildId,
    event: ScheduledEventId,
    with_member: bool,
    pages: Paginator<ScheduledEventUser>,
}

impl Walk for ScheduledEventUsers {
    type Item = ScheduledEventUser;
    fn key(user: &ScheduledEventUser) -> Key {
        Key::from(user.user_id)
    }
}

impl ScheduledEventUsers {
    /// Includes each user's guild member object, when they are still a
    /// member of the guild.
    pub fn with_member(mut self) -> Self {
        self.with_member = true;
        self
    }

    /// Starts after the user `user`: only users with a higher ID are
    /// given.
    pub fn after(mut self, user: UserId) -> Self {
        self.pages.set_start(Some(user.into()));
        self
    }

    pager_methods!("users", 100, KeyKind::Id);

    fn route(&self) -> &'static str {
        "/guilds/{guild_id}/scheduled-events/{guild_scheduled_event_id}/users"
    }

    async fn fetch(
        &self,
        page: PageRequest,
    ) -> Result<(Vec<ScheduledEventUser>, Option<bool>), HttpError> {
        // Always page with `after`, from the lowest possible ID on the
        // first page, so every page continues in ascending user ID order.
        let after = page
            .from
            .and_then(Key::id::<UserMarker>)
            .unwrap_or(UserId::from_nonzero(std::num::NonZeroU64::MIN));
        let mut request = self
            .http
            .api()
            .list_guild_scheduled_event_users(self.guild, self.event)
            .after(after)
            .limit(page.size.into());
        if self.with_member {
            request = request.with_member(true);
        }
        if let Some(priority) = page.priority {
            request = request.priority(priority);
        }
        Ok((request.await?, None))
    }
}

/// The members of a thread, a page at a time, in ascending order of user
/// ID. From [`Http::thread_members`].
///
/// Each item carries the thread member with its server member in
/// [`member`](ThreadMember::member): Discord only gives the list in pages
/// together with it. Needs the `GUILD_MEMBERS` privileged intent to be
/// enabled for the application. Members who join or leave the thread during
/// the walk may or may not show up.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, thread: rda_model::id::ChannelId)
/// # -> Result<(), rda_http::error::HttpError> {
/// let mut members = http.thread_members(thread);
/// while let Some(member) = members.next().await {
///     if let Some(member) = member?.member {
///         println!("{}", member.user.username);
///     }
/// }
/// # Ok(())
/// # }
/// ```
#[must_use = "a pager does nothing until `next` or `collect` is awaited"]
#[derive(Debug)]
pub struct ThreadMembers {
    http: Http,
    thread: ChannelId,
    pages: Paginator<ThreadMember>,
}

/// The lowest ID, which every other one comes after.
const FIRST_USER: UserId = UserId::from_nonzero(std::num::NonZeroU64::MIN);

impl Walk for ThreadMembers {
    type Item = ThreadMember;
    fn key(member: &ThreadMember) -> Key {
        // discord: developers/resources/channel.mdx, "Thread Member
        // Structure": `user_id` is only left out in `GUILD_CREATE`.
        let user = member
            .user_id
            .or_else(|| member.member.as_ref().map(|member| member.user.id));
        Key::from(user.unwrap_or(FIRST_USER))
    }
}

impl ThreadMembers {
    /// Starts after the user `user`: only members with a higher user ID
    /// are given.
    pub fn after(mut self, user: UserId) -> Self {
        self.pages.set_start(Some(user.into()));
        self
    }

    pager_methods!("thread members", 100, KeyKind::Id);

    fn route(&self) -> &'static str {
        "/channels/{channel_id}/thread-members"
    }

    async fn fetch(
        &self,
        page: PageRequest,
    ) -> Result<(Vec<ThreadMember>, Option<bool>), HttpError> {
        // Without `with_member` Discord ignores `after` and `limit` and
        // sends every member at once.
        let mut request = self
            .http
            .api()
            .list_thread_members(self.thread)
            .with_member(true)
            .limit(page.size.into());
        if let Some(after) = page.from.and_then(Key::id::<UserMarker>) {
            request = request.after(after);
        }
        if let Some(priority) = page.priority {
            request = request.priority(priority);
        }
        Ok((request.await?, None))
    }
}

/// The subscriptions of one user that contain a SKU, a page at a time,
/// oldest first. From [`Http::subscriptions`].
///
/// A subscription says when the current period ends
/// ([`current_period_end`](Subscription::current_period_end)), whether it
/// renews then ([`status`](Subscription::status)) and when the user
/// canceled it ([`canceled_at`](Subscription::canceled_at)). Use it to show
/// "renews on" or "ends on". To decide whether someone has access, use the
/// [`Entitlements`] instead: Discord says that the status must not be used
/// for that.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, sku: rda_model::id::SkuId,
/// # user: rda_model::id::UserId) -> Result<(), rda_http::error::HttpError> {
/// use rda_model::monetization::SubscriptionResponseStatusType;
///
/// let mut subscriptions = http.subscriptions(sku, user);
/// while let Some(subscription) = subscriptions.next().await {
///     let subscription = subscription?;
///     let end = subscription.current_period_end;
///     match subscription.status {
///         SubscriptionResponseStatusType::Active => println!("renews on {end}"),
///         SubscriptionResponseStatusType::Ending => println!("ends on {end}"),
///         _ => {}
///     }
/// }
/// # Ok(())
/// # }
/// ```
// discord: developers/resources/subscription.mdx, "Subscription Statuses"
#[must_use = "a pager does nothing until `next` or `collect` is awaited"]
#[derive(Debug)]
pub struct Subscriptions {
    http: Http,
    sku: SkuId,
    user: UserId,
    pages: Paginator<Subscription>,
}

impl Walk for Subscriptions {
    type Item = Subscription;
    fn key(subscription: &Subscription) -> Key {
        Key::from(subscription.id)
    }
}

impl Subscriptions {
    /// Starts after the subscription `subscription`: only subscriptions
    /// with a higher ID (started later) are given.
    pub fn after(mut self, subscription: SubscriptionId) -> Self {
        self.pages.set_start(Some(subscription.into()));
        self
    }

    pager_methods!("subscriptions", 100, KeyKind::Id);

    fn route(&self) -> &'static str {
        "/skus/{sku_id}/subscriptions"
    }

    async fn fetch(
        &self,
        page: PageRequest,
    ) -> Result<(Vec<Subscription>, Option<bool>), HttpError> {
        // Always page with `after`, from the lowest possible ID on the
        // first page: Discord does not document where a request without
        // bounds starts.
        let after = page
            .from
            .and_then(Key::id::<SubscriptionMarker>)
            .unwrap_or(SubscriptionId::from_nonzero(std::num::NonZeroU64::MIN));
        // discord: developers/resources/subscription.mdx, "List SKU
        // Subscriptions": `user_id` is required "except for OAuth queries".
        let mut request = self
            .http
            .api()
            .get_sku_subscriptions(self.sku)
            .user_id(self.user)
            .after(after)
            .limit(page.size.into());
        if let Some(priority) = page.priority {
            request = request.priority(priority);
        }
        Ok((request.await?, None))
    }
}

impl Http {
    /// The members of the thread `thread`, as a lazy [`ThreadMembers`] pager
    /// over [`list_thread_members`](crate::client::Api::list_thread_members).
    /// Needs the `GUILD_MEMBERS` privileged intent enabled for the
    /// application.
    pub fn thread_members(&self, thread: ChannelId) -> ThreadMembers {
        ThreadMembers {
            http: self.clone(),
            thread,
            pages: Paginator::new(
                Order::Ascending,
                MAX_THREAD_MEMBERS_PAGE,
                <ThreadMembers as Walk>::key,
            ),
        }
    }

    /// The subscriptions of `user` that contain the SKU `sku`, as a lazy
    /// [`Subscriptions`] pager over
    /// [`get_sku_subscriptions`](crate::client::Api::get_sku_subscriptions).
    /// Discord only answers for one user at a time.
    pub fn subscriptions(&self, sku: SkuId, user: UserId) -> Subscriptions {
        Subscriptions {
            http: self.clone(),
            sku,
            user,
            pages: Paginator::new(
                Order::Ascending,
                MAX_SUBSCRIPTIONS_PAGE,
                <Subscriptions as Walk>::key,
            ),
        }
    }

    /// The members of `guild`, as a lazy [`GuildMembers`] pager over
    /// [`list_guild_members`](crate::client::Api::list_guild_members).
    pub fn guild_members(&self, guild: GuildId) -> GuildMembers {
        GuildMembers {
            http: self.clone(),
            guild,
            pages: Paginator::new(
                Order::Ascending,
                MAX_MEMBERS_PAGE,
                <GuildMembers as Walk>::key,
            ),
        }
    }

    /// The bans of `guild`, as a lazy [`GuildBans`] pager over
    /// [`list_guild_bans`](crate::client::Api::list_guild_bans).
    pub fn guild_bans(&self, guild: GuildId) -> GuildBans {
        GuildBans {
            http: self.clone(),
            guild,
            pages: Paginator::new(Order::Ascending, MAX_BANS_PAGE, <GuildBans as Walk>::key),
        }
    }

    /// The messages of `channel`, newest first, as a lazy
    /// [`ChannelMessages`] pager over [`list_messages`](crate::client::Api::list_messages).
    pub fn channel_messages(&self, channel: ChannelId) -> ChannelMessages {
        ChannelMessages {
            http: self.clone(),
            channel,
            pages: Paginator::new(
                Order::Descending,
                MAX_MESSAGES_PAGE,
                <ChannelMessages as Walk>::key,
            ),
            before: None,
            after: None,
        }
    }

    /// The archived public threads of `channel`, as a lazy
    /// [`ArchivedThreads`] pager over
    /// [`list_public_archived_threads`](crate::client::Api::list_public_archived_threads).
    /// Needs `READ_MESSAGE_HISTORY`.
    pub fn public_archived_threads(&self, channel: ChannelId) -> ArchivedThreads {
        self.archived_threads(channel, false)
    }

    /// The archived private threads of `channel`, as a lazy
    /// [`ArchivedThreads`] pager over
    /// [`list_private_archived_threads`](crate::client::Api::list_private_archived_threads).
    /// Needs `READ_MESSAGE_HISTORY` and `MANAGE_THREADS`.
    pub fn private_archived_threads(&self, channel: ChannelId) -> ArchivedThreads {
        self.archived_threads(channel, true)
    }

    fn archived_threads(&self, channel: ChannelId, private: bool) -> ArchivedThreads {
        ArchivedThreads {
            http: self.clone(),
            channel,
            private,
            pages: Paginator::new(
                Order::Descending,
                ARCHIVED_THREADS_PAGE,
                <ArchivedThreads as Walk>::key,
            ),
        }
    }

    /// The archived private threads of `channel` that the bot has joined,
    /// newest first, as a lazy [`JoinedPrivateArchivedThreads`] pager over
    /// [`list_my_private_archived_threads`](crate::client::Api::list_my_private_archived_threads).
    /// Needs `READ_MESSAGE_HISTORY`.
    pub fn joined_private_archived_threads(
        &self,
        channel: ChannelId,
    ) -> JoinedPrivateArchivedThreads {
        JoinedPrivateArchivedThreads {
            http: self.clone(),
            channel,
            pages: Paginator::new(
                Order::Descending,
                ARCHIVED_THREADS_PAGE,
                <JoinedPrivateArchivedThreads as Walk>::key,
            ),
        }
    }

    /// The entitlements of application `application`, oldest first, as a
    /// lazy [`Entitlements`] pager over
    /// [`get_entitlements`](crate::client::Api::get_entitlements). Narrow it with its
    /// filters before reading.
    pub fn entitlements(&self, application: ApplicationId) -> Entitlements {
        Entitlements {
            http: self.clone(),
            application,
            user: None,
            guild: None,
            skus: String::new(),
            exclude_ended: None,
            exclude_deleted: None,
            pages: Paginator::new(
                Order::Ascending,
                MAX_ENTITLEMENTS_PAGE,
                <Entitlements as Walk>::key,
            ),
        }
    }

    /// The users subscribed to the scheduled event `event` of `guild`, as
    /// a lazy [`ScheduledEventUsers`] pager over
    /// [`list_guild_scheduled_event_users`](crate::client::Api::list_guild_scheduled_event_users).
    pub fn scheduled_event_users(
        &self,
        guild: GuildId,
        event: ScheduledEventId,
    ) -> ScheduledEventUsers {
        ScheduledEventUsers {
            http: self.clone(),
            guild,
            event,
            with_member: false,
            pages: Paginator::new(
                Order::Ascending,
                MAX_EVENT_USERS_PAGE,
                <ScheduledEventUsers as Walk>::key,
            ),
        }
    }
}
