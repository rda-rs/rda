//! Lists that Discord returns a page at a time, walked lazily.
//!
//! A pager fetches the next page only when the items already fetched are
//! used up, so stopping early sends no more requests. Call `next().await`
//! in a loop, or `collect` for every item at once.
//!
//! Every pager runs on the same engine, [`Paginator`], and shares its
//! behaviour: a total `limit`, a `page_size` up to Discord's maximum,
//! items repeated at a page boundary given once, and a [`Cursor`] from
//! `checkpoint()` that a new pager continues from with `resume(cursor)`,
//! for example after a restart, in a later job run or after an error.
//! Lists sorted by snowflake take time bounds too ([`Bound`]).
//!
//! A walk can be bounded by items (`limit`), by pages (`max_pages`, for a
//! job that walks a long list a few pages per run) and by position
//! (`before`/`after` and `resume`). Its first page goes with the default
//! request priority and the pages after it as
//! [`Priority::Background`], unless
//! the pager or an enclosing [`Priority::scope`]
//! sets one, so a long walk does not hold up the bot's replies.
//!
//! Pagers are walked with an inherent `next().await`, like the gateway's
//! event streams, rather than through a `Stream` trait: that trait lives in
//! a pre-1.0 crate, which the public API does not expose.

use rda_model::id::marker::UserMarker;
use rda_model::id::{ChannelId, MessageId, UserId};
use rda_model::message::{PinnedMessage, PinnedMessages, ReactionEmoji, ReactionType};
use rda_model::timestamp::Timestamp;
use rda_model::user::User;

use crate::client::{Http, Priority};
use crate::error::HttpError;

mod cursor;
mod engine;
mod lists;

pub use cursor::{Bound, Cursor, CursorError, Key, KeyKind};
pub use engine::{Order, PageRequest, Paginator};
pub use lists::{
    ARCHIVED_THREADS_PAGE, ArchivedThreads, ChannelMessages, Entitlements, GuildBans, GuildMembers,
    JoinedPrivateArchivedThreads, MAX_BANS_PAGE, MAX_ENTITLEMENTS_PAGE, MAX_EVENT_USERS_PAGE,
    MAX_MEMBERS_PAGE, MAX_MESSAGES_PAGE, MAX_SUBSCRIPTIONS_PAGE, MAX_THREAD_MEMBERS_PAGE,
    ScheduledEventUsers, Subscriptions, ThreadMembers, Walk,
};

// discord: developers/resources/poll.mdx, "Get Answer Voters": `limit` is
// 1 to 100 (default 25) and `after` is a user ID.
/// The most voters Discord returns in one page.
pub const MAX_VOTERS_PAGE: u8 = 100;

/// The users who voted for one answer of a poll, a page at a time, in
/// ascending order of user ID. From [`Http::answer_voters`].
///
/// Each call to [`next`](Self::next) gives one voter, fetching a page of up
/// to [`page_size`](Self::page_size) voters (100 by default) when the last
/// one is used up. The walk ends at the first page that comes back shorter
/// than asked for, at the [`limit`](Self::limit), or at the first error.
/// A user who appears again at a page boundary (for example after voting
/// while the list is walked) is given only once.
///
/// Votes keep changing while a poll is open, so a walk is not a snapshot:
/// a vote cast or removed during it may or may not show up.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, message: rda_model::message::Message)
/// # -> Result<(), rda_http::error::HttpError> {
/// let mut voters = http.answer_voters(message.channel_id, message.id, 1);
/// while let Some(user) = voters.next().await {
///     println!("{} voted for the first answer", user?.username);
/// }
///
/// let first_ten = http.answer_voters(message.channel_id, message.id, 2).limit(10).collect().await?;
/// # let _ = first_ten;
/// # Ok(())
/// # }
/// ```
#[must_use = "a pager does nothing until `next` or `collect` is awaited"]
#[derive(Debug)]
pub struct AnswerVoters {
    http: Http,
    channel: ChannelId,
    message: MessageId,
    answer: u32,
    pages: Paginator<User>,
}

/// The key users are paged by: their ID.
fn user_key(user: &User) -> Key {
    Key::from(user.id)
}

impl Http {
    /// The users who voted for answer `answer` of the poll on message
    /// `message` in `channel`, as a lazy [`AnswerVoters`] pager over
    /// [`get_answer_voters`](crate::client::Api::get_answer_voters).
    ///
    /// Answer IDs are numbered from 1 in the order the answers were added
    /// ([`Poll::answer`](crate::builders::poll::Poll::answer)); a
    /// received poll lists them in its answers' `answer_id`.
    pub fn answer_voters(
        &self,
        channel: ChannelId,
        message: MessageId,
        answer: u32,
    ) -> AnswerVoters {
        AnswerVoters {
            http: self.clone(),
            channel,
            message,
            answer,
            pages: Paginator::new(Order::Ascending, MAX_VOTERS_PAGE.into(), user_key),
        }
    }
}

impl AnswerVoters {
    /// Starts after the user `user`: only voters with a higher user ID are
    /// given. Use it to continue a walk from the last voter seen.
    pub fn after(mut self, user: UserId) -> Self {
        self.pages.set_start(Some(user.into()));
        self
    }

    /// Gives at most `limit` voters in total; the last page asks only for
    /// what is still needed. Without it every voter is given.
    pub fn limit(mut self, limit: usize) -> Self {
        self.pages.set_limit(Some(limit));
        self
    }

    /// How many voters to ask for per request, from 1 to 100 (the default);
    /// values outside that range are clamped into it.
    pub fn page_size(mut self, size: u8) -> Self {
        self.pages.set_page_size(size.into());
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

    /// Where the walk is: after the last voter given, or
    /// [`Cursor::end`] once every voter was given. Store it and pass it
    /// to [`resume`](Self::resume) of a new pager for the same answer to
    /// continue there.
    pub fn checkpoint(&self) -> Cursor {
        self.pages.cursor()
    }

    /// Continues a walk saved with [`checkpoint`](Self::checkpoint): only
    /// voters after its position are given, and nothing at all for a
    /// finished cursor.
    ///
    /// # Errors
    ///
    /// [`CursorError::WrongKind`] for a time cursor (voters are paged by
    /// user ID), which most likely came from another kind of pager.
    pub fn resume(mut self, cursor: Cursor) -> Result<Self, CursorError> {
        self.pages.resume(cursor, KeyKind::Id)?;
        Ok(self)
    }

    /// The next voter, fetching the next page when needed; `None` once the
    /// walk has ended.
    ///
    /// # Errors
    ///
    /// The error of a page request, such as an unknown message or answer,
    /// or missing access to the channel. The walk ends after an error.
    pub async fn next(&mut self) -> Option<Result<User, HttpError>> {
        while let Some(page) = self.pages.next_request() {
            match self.fetch(page).await {
                Ok(users) => {
                    self.pages.accept(users, None);
                    self.http.count_page(
                        "/channels/{channel_id}/polls/{message_id}/answers/{answer_id}",
                    );
                }
                Err(error) => {
                    self.pages.fail();
                    return Some(Err(error));
                }
            }
        }
        self.pages.pop().map(Ok)
    }

    /// Every remaining voter (up to the [`limit`](Self::limit)), fetching
    /// all the pages.
    ///
    /// # Errors
    ///
    /// The first failed page request; the voters fetched before it are
    /// dropped.
    pub async fn collect(mut self) -> Result<Vec<User>, HttpError> {
        let mut users = Vec::new();
        while let Some(user) = self.next().await {
            users.push(user?);
        }
        Ok(users)
    }

    async fn fetch(&self, page: PageRequest) -> Result<Vec<User>, HttpError> {
        let mut request = self
            .http
            .api()
            .get_answer_voters(self.channel, self.message, self.answer)
            .limit(page.size.into());
        if let Some(after) = page.from.and_then(Key::id::<UserMarker>) {
            request = request.after(after);
        }
        if let Some(priority) = page.priority {
            request = request.priority(priority);
        }
        Ok(request.await?.users)
    }
}

// discord: developers/resources/message.mdx, "Get Reactions": `limit` is
// 1 to 100 (default 25), `after` is a user ID, `type` 0 (normal) or 1
// (burst); users come in ascending ID order.
/// The most reacting users Discord returns in one page.
pub const MAX_REACTIONS_PAGE: u8 = 100;

/// The users who reacted to a message with one emoji, a page at a time,
/// in ascending order of user ID. From [`Http::reaction_users`].
///
/// It works like [`AnswerVoters`]: [`next`](Self::next) fetches a page of
/// up to [`page_size`](Self::page_size) users (100 by default) when the
/// last one is used up, and the walk ends at a short page, the
/// [`limit`](Self::limit) or the first error.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, message: rda_model::message::Message)
/// # -> Result<(), rda_http::error::HttpError> {
/// let thumbs_up = http.reaction_users(message.channel_id, message.id, "👍").collect().await?;
/// let custom = http.reaction_users(message.channel_id, message.id, "party:41771983429993937");
/// # let _ = (thumbs_up, custom);
/// # Ok(())
/// # }
/// ```
#[must_use = "a pager does nothing until `next` or `collect` is awaited"]
#[derive(Debug)]
pub struct ReactionUsers {
    http: Http,
    channel: ChannelId,
    message: MessageId,
    emoji: ReactionEmoji,
    kind: Option<ReactionType>,
    pages: Paginator<User>,
}

impl Http {
    /// The users who reacted with `emoji` to message `message` in
    /// `channel`, as a lazy [`ReactionUsers`] pager over
    /// [`list_message_reactions_by_emoji`](crate::client::Api::list_message_reactions_by_emoji).
    ///
    /// `emoji` is a Unicode emoji (`"👍"`), a custom emoji's
    /// [`EmojiId`](rda_model::id::EmojiId), or a custom emoji as text
    /// (`name:id` or `<:name:id>`).
    pub fn reaction_users(
        &self,
        channel: ChannelId,
        message: MessageId,
        emoji: impl Into<ReactionEmoji>,
    ) -> ReactionUsers {
        ReactionUsers {
            http: self.clone(),
            channel,
            message,
            emoji: emoji.into(),
            kind: None,
            pages: Paginator::new(Order::Ascending, MAX_REACTIONS_PAGE.into(), user_key),
        }
    }

    /// The pinned messages of `channel`, newest pin first, as a lazy
    /// [`Pins`] pager over [`list_pins`](crate::client::Api::list_pins).
    pub fn pinned_messages(&self, channel: ChannelId) -> Pins {
        Pins {
            http: self.clone(),
            channel,
            pages: Paginator::new(Order::Descending, MAX_PINS_PAGE.into(), |pin| {
                Key::from(pin.pinned_at)
            }),
        }
    }
}

impl ReactionUsers {
    /// Only super reactions ([`ReactionType::Burst`]) or only normal ones
    /// (the default).
    pub fn kind(mut self, kind: ReactionType) -> Self {
        self.kind = Some(kind);
        self
    }

    /// Starts after the user `user`: only users with a higher ID are given.
    pub fn after(mut self, user: UserId) -> Self {
        self.pages.set_start(Some(user.into()));
        self
    }

    /// Gives at most `limit` users in total.
    pub fn limit(mut self, limit: usize) -> Self {
        self.pages.set_limit(Some(limit));
        self
    }

    /// How many users to ask for per request, from 1 to 100 (the default);
    /// values outside that range are clamped into it.
    pub fn page_size(mut self, size: u8) -> Self {
        self.pages.set_page_size(size.into());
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

    /// Where the walk is: after the last user given, or [`Cursor::end`]
    /// once every user was given. Pass it to [`resume`](Self::resume) of
    /// a new pager for the same message and emoji to continue there.
    pub fn checkpoint(&self) -> Cursor {
        self.pages.cursor()
    }

    /// Continues a walk saved with [`checkpoint`](Self::checkpoint).
    ///
    /// # Errors
    ///
    /// [`CursorError::WrongKind`] for a time cursor (reacting users are
    /// paged by user ID).
    pub fn resume(mut self, cursor: Cursor) -> Result<Self, CursorError> {
        self.pages.resume(cursor, KeyKind::Id)?;
        Ok(self)
    }

    /// The next user, fetching the next page when needed; `None` once the
    /// walk has ended.
    ///
    /// # Errors
    ///
    /// The error of a page request, such as an unknown message or emoji.
    /// The walk ends after an error.
    pub async fn next(&mut self) -> Option<Result<User, HttpError>> {
        while let Some(page) = self.pages.next_request() {
            match self.fetch(page).await {
                Ok(users) => {
                    self.pages.accept(users, None);
                    self.http.count_page(
                        "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}",
                    );
                }
                Err(error) => {
                    self.pages.fail();
                    return Some(Err(error));
                }
            }
        }
        self.pages.pop().map(Ok)
    }

    /// Every remaining user (up to the [`limit`](Self::limit)).
    ///
    /// # Errors
    ///
    /// The first failed page request.
    pub async fn collect(mut self) -> Result<Vec<User>, HttpError> {
        let mut users = Vec::new();
        while let Some(user) = self.next().await {
            users.push(user?);
        }
        Ok(users)
    }

    async fn fetch(&self, page: PageRequest) -> Result<Vec<User>, HttpError> {
        let mut request = self
            .http
            .api()
            .list_message_reactions_by_emoji(self.channel, self.message, &self.emoji)
            .limit(page.size.into());
        if let Some(after) = page.from.and_then(Key::id::<UserMarker>) {
            request = request.after(after);
        }
        if let Some(kind) = self.kind {
            request = request.kind(kind);
        }
        if let Some(priority) = page.priority {
            request = request.priority(priority);
        }
        request.await
    }
}

// discord: developers/resources/message.mdx, "Get Channel Pins": `limit`
// is 1 to 50 (default 50), `before` an ISO8601 timestamp; pins come newest
// first, with `has_more` telling whether older ones exist.
/// The most pins Discord returns in one page.
pub const MAX_PINS_PAGE: u8 = 50;

/// The pinned messages of a channel, newest pin first, a page at a time.
/// From [`Http::pinned_messages`].
///
/// Each item is a [`PinnedMessage`]: the message and when it was pinned.
/// The walk follows Discord's `has_more` and ends at the
/// [`limit`](Self::limit) or the first error.
///
/// # Examples
///
/// ```no_run
/// # async fn run(http: rda_http::client::Http, channel: rda_model::id::ChannelId)
/// # -> Result<(), rda_http::error::HttpError> {
/// let mut pins = http.pinned_messages(channel);
/// while let Some(pin) = pins.next().await {
///     let pin = pin?;
///     println!("{} (pinned {})", pin.message.content, pin.pinned_at);
/// }
/// # Ok(())
/// # }
/// ```
#[must_use = "a pager does nothing until `next` or `collect` is awaited"]
#[derive(Debug)]
pub struct Pins {
    http: Http,
    channel: ChannelId,
    pages: Paginator<PinnedMessage>,
}

impl Pins {
    /// Starts with the pins made before `time`.
    pub fn before(mut self, time: Timestamp) -> Self {
        self.pages.set_start(Some(time.into()));
        self
    }

    /// Gives at most `limit` pins in total.
    pub fn limit(mut self, limit: usize) -> Self {
        self.pages.set_limit(Some(limit));
        self
    }

    /// How many pins to ask for per request, from 1 to 50 (the default);
    /// values outside that range are clamped into it.
    pub fn page_size(mut self, size: u8) -> Self {
        self.pages.set_page_size(size.into());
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

    /// Where the walk is: the pin time of the last pin given (pins are
    /// paged by when they were pinned), or [`Cursor::end`] once every pin
    /// was given. Pass it to [`resume`](Self::resume) of a new pager for
    /// the same channel to continue there.
    pub fn checkpoint(&self) -> Cursor {
        self.pages.cursor()
    }

    /// Continues a walk saved with [`checkpoint`](Self::checkpoint).
    ///
    /// # Errors
    ///
    /// [`CursorError::WrongKind`] for an ID cursor (pins are paged by pin
    /// time).
    pub fn resume(mut self, cursor: Cursor) -> Result<Self, CursorError> {
        self.pages.resume(cursor, KeyKind::Time)?;
        Ok(self)
    }

    /// The next pin, fetching the next page when needed; `None` once the
    /// walk has ended.
    ///
    /// # Errors
    ///
    /// The error of a page request, such as missing access to the
    /// channel. The walk ends after an error.
    pub async fn next(&mut self) -> Option<Result<PinnedMessage, HttpError>> {
        while let Some(page) = self.pages.next_request() {
            match self.fetch(page).await {
                Ok(pins) => {
                    self.pages.accept(pins.items, Some(pins.has_more));
                    self.http.count_page("/channels/{channel_id}/messages/pins");
                }
                Err(error) => {
                    self.pages.fail();
                    return Some(Err(error));
                }
            }
        }
        self.pages.pop().map(Ok)
    }

    /// Every remaining pin (up to the [`limit`](Self::limit)).
    ///
    /// # Errors
    ///
    /// The first failed page request.
    pub async fn collect(mut self) -> Result<Vec<PinnedMessage>, HttpError> {
        let mut pins = Vec::new();
        while let Some(pin) = self.next().await {
            pins.push(pin?);
        }
        Ok(pins)
    }

    async fn fetch(&self, page: PageRequest) -> Result<PinnedMessages, HttpError> {
        // `before` is a timestamp, which the generated request has no
        // setter for; the route is the same as `list_pins`.
        let route = crate::route::Route::new(
            crate::route::Method::Get,
            "/channels/{channel_id}/messages/pins",
            crate::route::Major::Channel(self.channel.get()),
            crate::route::RouteKind::Standard,
            crate::request::join(&[&"/channels/", &self.channel.get(), &"/messages/pins"]),
        );
        let mut request = crate::request::Request::<PinnedMessages>::new(&self.http, route)
            .query("limit", page.size);
        if let Some(before) = page.from.and_then(Key::time) {
            request = request.query("before", before);
        }
        if let Some(priority) = page.priority {
            request = request.priority(priority);
        }
        request.await
    }
}
