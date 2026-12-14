//! Lists that Discord returns a page at a time, walked lazily.
//!
//! A pager fetches the next page only when the items already fetched are
//! used up, so stopping early sends no more requests. Call `next().await`
//! in a loop, or `collect` for every item at once.

use std::collections::VecDeque;

use rda_model::id::{ChannelId, MessageId, UserId};
use rda_model::message::{PinnedMessage, PinnedMessages, ReactionType};
use rda_model::timestamp::Timestamp;
use rda_model::user::User;

use crate::client::{Http, Priority};
use crate::error::HttpError;

mod cursor;
mod engine;

pub use cursor::{Bound, Cursor, CursorError, Key};
pub use engine::{Order, PageRequest, Paginator};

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
    answer: u64,
    after: Option<UserId>,
    page_size: u8,
    left: Option<usize>,
    priority: Option<Priority>,
    buffered: VecDeque<User>,
    done: bool,
}

impl Http {
    /// The users who voted for answer `answer` of the poll on message
    /// `message` in `channel`, as a lazy [`AnswerVoters`] pager over
    /// [`get_answer_voters`](Self::get_answer_voters).
    ///
    /// Answer IDs are numbered from 1 in the order the answers were added
    /// ([`Poll::answer`](crate::builders::poll::Poll::answer)); a
    /// received poll lists them in its answers' `answer_id`.
    pub fn answer_voters(
        &self,
        channel: ChannelId,
        message: MessageId,
        answer: u64,
    ) -> AnswerVoters {
        AnswerVoters {
            http: self.clone(),
            channel,
            message,
            answer,
            after: None,
            page_size: MAX_VOTERS_PAGE,
            left: None,
            priority: None,
            buffered: VecDeque::new(),
            done: false,
        }
    }
}

impl AnswerVoters {
    /// Starts after the user `user`: only voters with a higher user ID are
    /// given. Use it to continue a walk from the last voter seen.
    pub fn after(mut self, user: UserId) -> Self {
        self.after = Some(user);
        self
    }

    /// Gives at most `limit` voters in total; the last page asks only for
    /// what is still needed. Without it every voter is given.
    pub fn limit(mut self, limit: usize) -> Self {
        self.left = Some(limit);
        self
    }

    /// How many voters to ask for per request, from 1 to 100 (the default);
    /// values outside that range are clamped into it.
    pub fn page_size(mut self, size: u8) -> Self {
        self.page_size = size.clamp(1, MAX_VOTERS_PAGE);
        self
    }

    /// The priority of the page requests (see
    /// [`Request::priority`](crate::request::Request::priority)); a long
    /// walk nobody waits on can use [`Priority::Background`].
    pub fn priority(mut self, priority: Priority) -> Self {
        self.priority = Some(priority);
        self
    }

    /// The next voter, fetching the next page when needed; `None` once the
    /// walk has ended.
    ///
    /// # Errors
    ///
    /// The error of a page request, such as an unknown message or answer,
    /// or missing access to the channel. The walk ends after an error.
    pub async fn next(&mut self) -> Option<Result<User, HttpError>> {
        if self.left == Some(0) {
            return None;
        }
        if self.buffered.is_empty()
            && !self.done
            && let Err(error) = self.fetch().await
        {
            self.done = true;
            return Some(Err(error));
        }
        let user = self.buffered.pop_front()?;
        if let Some(left) = &mut self.left {
            *left -= 1;
        }
        Some(Ok(user))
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

    /// Fetches the next page into the buffer, or marks the walk done.
    async fn fetch(&mut self) -> Result<(), HttpError> {
        let wanted = match self.left {
            Some(left) => left.min(usize::from(self.page_size)),
            None => usize::from(self.page_size),
        };
        let mut request = self
            .http
            .get_answer_voters(self.channel, self.message, self.answer)
            .limit(u64::try_from(wanted).unwrap_or(u64::from(MAX_VOTERS_PAGE)));
        if let Some(after) = self.after {
            request = request.after(after);
        }
        if let Some(priority) = self.priority {
            request = request.priority(priority);
        }
        let page = request.await?.users;
        // A short page is the last one.
        self.done = page.len() < wanted;
        let before = self.after;
        for user in page {
            // Users come in ascending ID order after `after`; anything at or
            // below it was given already.
            if before.is_some_and(|after| user.id <= after) {
                continue;
            }
            if self.after.is_none_or(|after| user.id > after) {
                self.after = Some(user.id);
            }
            self.buffered.push_back(user);
        }
        // A page that did not move the cursor would repeat forever.
        if self.after == before {
            self.done = true;
        }
        Ok(())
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
    emoji: String,
    kind: Option<ReactionType>,
    after: Option<UserId>,
    page_size: u8,
    left: Option<usize>,
    priority: Option<Priority>,
    buffered: VecDeque<User>,
    done: bool,
}

impl Http {
    /// The users who reacted with `emoji` to message `message` in
    /// `channel`, as a lazy [`ReactionUsers`] pager over
    /// [`list_message_reactions_by_emoji`](Self::list_message_reactions_by_emoji).
    ///
    /// `emoji` is a Unicode emoji (`"👍"`) or a custom emoji as
    /// `name:id`; it is escaped for the URL.
    pub fn reaction_users(
        &self,
        channel: ChannelId,
        message: MessageId,
        emoji: impl Into<String>,
    ) -> ReactionUsers {
        ReactionUsers {
            http: self.clone(),
            channel,
            message,
            emoji: emoji.into(),
            kind: None,
            after: None,
            page_size: MAX_REACTIONS_PAGE,
            left: None,
            priority: None,
            buffered: VecDeque::new(),
            done: false,
        }
    }

    /// The pinned messages of `channel`, newest pin first, as a lazy
    /// [`Pins`] pager over [`list_pins`](Self::list_pins).
    pub fn pinned_messages(&self, channel: ChannelId) -> Pins {
        Pins {
            http: self.clone(),
            channel,
            before: None,
            page_size: MAX_PINS_PAGE,
            left: None,
            priority: None,
            buffered: VecDeque::new(),
            done: false,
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
        self.after = Some(user);
        self
    }

    /// Gives at most `limit` users in total.
    pub fn limit(mut self, limit: usize) -> Self {
        self.left = Some(limit);
        self
    }

    /// How many users to ask for per request, from 1 to 100 (the default);
    /// values outside that range are clamped into it.
    pub fn page_size(mut self, size: u8) -> Self {
        self.page_size = size.clamp(1, MAX_REACTIONS_PAGE);
        self
    }

    /// The priority of the page requests.
    pub fn priority(mut self, priority: Priority) -> Self {
        self.priority = Some(priority);
        self
    }

    /// The next user, fetching the next page when needed; `None` once the
    /// walk has ended.
    ///
    /// # Errors
    ///
    /// The error of a page request, such as an unknown message or emoji.
    /// The walk ends after an error.
    pub async fn next(&mut self) -> Option<Result<User, HttpError>> {
        if self.left == Some(0) {
            return None;
        }
        if self.buffered.is_empty()
            && !self.done
            && let Err(error) = self.fetch().await
        {
            self.done = true;
            return Some(Err(error));
        }
        let user = self.buffered.pop_front()?;
        if let Some(left) = &mut self.left {
            *left -= 1;
        }
        Some(Ok(user))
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

    async fn fetch(&mut self) -> Result<(), HttpError> {
        let wanted = self.left.map_or(usize::from(self.page_size), |left| {
            left.min(usize::from(self.page_size))
        });
        let mut request = self
            .http
            .list_message_reactions_by_emoji(self.channel, self.message, &self.emoji)
            .limit(u64::try_from(wanted).unwrap_or(u64::from(MAX_REACTIONS_PAGE)));
        if let Some(after) = self.after {
            request = request.after(after);
        }
        if let Some(kind) = self.kind {
            request = request.kind(kind);
        }
        if let Some(priority) = self.priority {
            request = request.priority(priority);
        }
        let page = request.await?;
        self.done = page.len() < wanted;
        let before = self.after;
        for user in page {
            if before.is_some_and(|after| user.id <= after) {
                continue;
            }
            if self.after.is_none_or(|after| user.id > after) {
                self.after = Some(user.id);
            }
            self.buffered.push_back(user);
        }
        if self.after == before {
            self.done = true;
        }
        Ok(())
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
    before: Option<Timestamp>,
    page_size: u8,
    left: Option<usize>,
    priority: Option<Priority>,
    buffered: VecDeque<PinnedMessage>,
    done: bool,
}

impl Pins {
    /// Starts with the pins made before `time`.
    pub fn before(mut self, time: Timestamp) -> Self {
        self.before = Some(time);
        self
    }

    /// Gives at most `limit` pins in total.
    pub fn limit(mut self, limit: usize) -> Self {
        self.left = Some(limit);
        self
    }

    /// How many pins to ask for per request, from 1 to 50 (the default);
    /// values outside that range are clamped into it.
    pub fn page_size(mut self, size: u8) -> Self {
        self.page_size = size.clamp(1, MAX_PINS_PAGE);
        self
    }

    /// The priority of the page requests.
    pub fn priority(mut self, priority: Priority) -> Self {
        self.priority = Some(priority);
        self
    }

    /// The next pin, fetching the next page when needed; `None` once the
    /// walk has ended.
    ///
    /// # Errors
    ///
    /// The error of a page request, such as missing access to the
    /// channel. The walk ends after an error.
    pub async fn next(&mut self) -> Option<Result<PinnedMessage, HttpError>> {
        if self.left == Some(0) {
            return None;
        }
        if self.buffered.is_empty()
            && !self.done
            && let Err(error) = self.fetch().await
        {
            self.done = true;
            return Some(Err(error));
        }
        let pin = self.buffered.pop_front()?;
        if let Some(left) = &mut self.left {
            *left -= 1;
        }
        Some(Ok(pin))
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

    async fn fetch(&mut self) -> Result<(), HttpError> {
        let wanted = self.left.map_or(usize::from(self.page_size), |left| {
            left.min(usize::from(self.page_size))
        });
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
            .query("limit", wanted);
        if let Some(before) = self.before {
            request = request.query("before", before);
        }
        if let Some(priority) = self.priority {
            request = request.priority(priority);
        }
        let page = request.await?;
        let before = self.before;
        for pin in page.items {
            if self.before.is_none_or(|oldest| pin.pinned_at < oldest) {
                self.before = Some(pin.pinned_at);
            }
            self.buffered.push_back(pin);
        }
        // No more pages, or a page that did not move the cursor.
        self.done = !page.has_more || self.before == before;
        Ok(())
    }
}
