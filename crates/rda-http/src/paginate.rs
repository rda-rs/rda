//! Lists that Discord returns a page at a time, walked lazily.
//!
//! A pager fetches the next page only when the items already fetched are
//! used up, so stopping early sends no more requests. Call `next().await`
//! in a loop, or `collect` for every item at once.

use std::collections::VecDeque;

use rda_model::id::{ChannelId, MessageId, UserId};
use rda_model::user::User;

use crate::client::{Http, Priority};
use crate::error::HttpError;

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
