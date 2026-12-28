//! Searching a guild's messages from [`GuildIdExt`](super::GuildIdExt).

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_model::id::{ChannelId, GuildId, MessageId, UserId};
use rda_model::message::{SearchHasOption, SearchMessage, SearchSortingMode, SearchSortingOrder};

use crate::error::{Error, Result};

// discord: developers/resources/message.mdx, "Search Guild Messages":
// limit 1 to 25, offset at most 9975, content at most 1024 characters, at
// most 500 channels and 100 authors or mentioned users.
const LIMIT: std::ops::RangeInclusive<u16> = 1..=25;
const OFFSET_MAX: u16 = 9975;
const CONTENT_MAX: usize = 1024;
const CHANNELS_MAX: usize = 500;
const USERS_MAX: usize = 100;
/// How long a search waits for Discord's index unless told otherwise.
const INDEX_WAIT: Duration = Duration::from_secs(30);
/// The pause when Discord answers `retry_after: 0` ("a short delay").
const SHORT_DELAY: Duration = Duration::from_secs(1);

/// A message search from
/// [`GuildIdExt::search_messages`](super::GuildIdExt::search_messages);
/// set what to look for, then await it for the [`FoundMessages`].
///
/// Every filter narrows the search; several values in one filter match any
/// of them. For the filters without a method here (embed and attachment
/// details, replies, author types), use
/// [`Api::search_guild_messages`](rda_http::client::Api::search_guild_messages).
#[must_use = "nothing is searched until it is awaited"]
#[derive(Clone)]
pub struct SearchMessages {
    http: Http,
    guild: GuildId,
    content: Option<String>,
    authors: Vec<UserId>,
    channels: Vec<ChannelId>,
    mentions: Vec<UserId>,
    has: Vec<SearchHasOption>,
    pinned: Option<bool>,
    before: Option<MessageId>,
    after: Option<MessageId>,
    sort: Option<(SearchSortingMode, SearchSortingOrder)>,
    age_restricted: bool,
    limit: u16,
    offset: u16,
    index_wait: Duration,
}

impl SearchMessages {
    pub(super) fn new(http: Http, guild: GuildId) -> Self {
        Self {
            http,
            guild,
            content: None,
            authors: Vec::new(),
            channels: Vec::new(),
            mentions: Vec::new(),
            has: Vec::new(),
            pinned: None,
            before: None,
            after: None,
            sort: None,
            age_restricted: false,
            limit: *LIMIT.end(),
            offset: 0,
            index_wait: INDEX_WAIT,
        }
    }

    /// Finds messages with these words, up to 1024 characters.
    pub fn content(mut self, content: impl Into<String>) -> Self {
        self.content = Some(content.into());
        self
    }

    /// Finds messages written by one of `authors` (up to 100).
    pub fn authors(mut self, authors: impl IntoIterator<Item = UserId>) -> Self {
        self.authors.extend(authors);
        self
    }

    /// Finds messages in one of `channels` (up to 500). Without it, every
    /// channel the bot can read is searched.
    pub fn channels(mut self, channels: impl IntoIterator<Item = ChannelId>) -> Self {
        self.channels.extend(channels);
        self
    }

    /// Finds messages that mention one of `users` (up to 100).
    pub fn mentions(mut self, users: impl IntoIterator<Item = UserId>) -> Self {
        self.mentions.extend(users);
        self
    }

    /// Finds messages with (or, with the `No..` variants, without) an
    /// image, a link, a poll and so on.
    pub fn has(mut self, things: impl IntoIterator<Item = SearchHasOption>) -> Self {
        self.has.extend(things);
        self
    }

    /// Finds only pinned messages, or only messages that are not pinned.
    pub fn pinned(mut self, pinned: bool) -> Self {
        self.pinned = Some(pinned);
        self
    }

    /// Finds messages older than `message`.
    pub fn before(mut self, message: MessageId) -> Self {
        self.before = Some(message);
        self
    }

    /// Finds messages newer than `message`.
    pub fn after(mut self, message: MessageId) -> Self {
        self.after = Some(message);
        self
    }

    /// Returns the oldest matches first instead of the newest. Replaces
    /// [`most_relevant_first`](Self::most_relevant_first).
    pub fn oldest_first(mut self) -> Self {
        self.sort = Some((SearchSortingMode::Timestamp, SearchSortingOrder::Asc));
        self
    }

    /// Returns the messages that fit [`content`](Self::content) best
    /// first instead of the newest. Replaces
    /// [`oldest_first`](Self::oldest_first).
    pub fn most_relevant_first(mut self) -> Self {
        self.sort = Some((SearchSortingMode::Relevance, SearchSortingOrder::Desc));
        self
    }

    /// Also searches age-restricted channels, which are left out
    /// otherwise.
    pub fn include_age_restricted(mut self) -> Self {
        self.age_restricted = true;
        self
    }

    /// Returns at most `limit` messages, 1 to 25 (25 when not set).
    pub fn limit(mut self, limit: u16) -> Self {
        self.limit = limit;
        self
    }

    /// Skips the first `offset` matches (at most 9975), to read the next
    /// page: page `n` starts at `n * limit`. Discord may return fewer
    /// messages than the limit in the middle of the results, so count
    /// pages by the limit, not by the messages received.
    pub fn offset(mut self, offset: u16) -> Self {
        self.offset = offset;
        self
    }

    /// How long to wait, in total, while Discord prepares the search
    /// index; 30 seconds when not set, and zero never waits. Discord
    /// builds the index the first time a server is searched.
    pub fn index_wait(mut self, wait: Duration) -> Self {
        self.index_wait = wait;
        self
    }

    /// Fails with a user error for a value Discord would reject.
    fn check(&self) -> Result {
        let problem = if self
            .content
            .as_ref()
            .is_some_and(|content| content.chars().count() > CONTENT_MAX)
        {
            "A message search takes at most 1024 characters of text."
        } else if !LIMIT.contains(&self.limit) {
            "A message search returns 1 to 25 messages; pick a limit in that range."
        } else if self.offset > OFFSET_MAX {
            "A message search can skip at most 9975 messages; narrow it down instead."
        } else if self.authors.len() > USERS_MAX || self.mentions.len() > USERS_MAX {
            "A message search takes at most 100 authors and 100 mentioned users."
        } else if self.channels.len() > CHANNELS_MAX {
            "A message search takes at most 500 channels."
        } else {
            return Ok(());
        };
        Err(Error::user(problem))
    }

    /// Sends the search once.
    async fn send(&self) -> Result<rda_model::guild::GuildSearch, HttpError> {
        let mut request = self
            .http
            .api()
            .search_guild_messages(self.guild)
            .author_id(self.authors.iter().copied())
            .channel_id(self.channels.iter().copied())
            .mentions(self.mentions.iter().copied())
            .has(self.has.iter().cloned())
            .limit(u64::from(self.limit));
        if let Some(content) = &self.content {
            request = request.content(content);
        }
        if let Some(pinned) = self.pinned {
            request = request.pinned(pinned);
        }
        if let Some(before) = self.before {
            request = request.max_id(before);
        }
        if let Some(after) = self.after {
            request = request.min_id(after);
        }
        if let Some((mode, order)) = &self.sort {
            request = request.sort_by(mode.clone()).sort_order(order.clone());
        }
        if self.age_restricted {
            request = request.include_nsfw(true);
        }
        if self.offset > 0 {
            request = request.offset(u64::from(self.offset));
        }
        request.await
    }
}

impl fmt::Debug for SearchMessages {
    /// Leaves out the searched text, which may be a user's.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SearchMessages")
            .field("guild", &self.guild)
            .field("authors", &self.authors)
            .field("channels", &self.channels)
            .field("limit", &self.limit)
            .field("offset", &self.offset)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for SearchMessages {
    type Output = Result<FoundMessages>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the search, again after a pause while Discord says its index
    /// is not ready.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a value outside the
    /// limits named on the methods, and one asking to try again later when
    /// the index is not ready within [`index_wait`](SearchMessages::index_wait);
    /// otherwise when Discord rejects the request, for example for missing
    /// Read Message History.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.check()?;
            let mut left = self.index_wait;
            loop {
                let error = match self.send().await {
                    Ok(found) => return Ok(FoundMessages::new(found)),
                    Err(error) => error,
                };
                let Some(answer) = error.search_index_not_ready() else {
                    return Err(error.into());
                };
                let pause = match u64::try_from(answer.retry_after) {
                    Ok(seconds) if seconds > 0 => Duration::from_secs(seconds),
                    _ => SHORT_DELAY,
                };
                left = left.checked_sub(pause).ok_or_else(|| {
                    Error::user(
                        "Discord is still preparing this server's message search. Try again in \
                         a few minutes.",
                    )
                })?;
                self.http.clock().sleep(pause).await;
            }
        })
    }
}

/// The result of a [`SearchMessages`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct FoundMessages {
    /// The messages of this page, newest first unless the search asked for
    /// another order. They come without their reactions.
    pub messages: Vec<SearchMessage>,
    /// How many messages match in total, across all pages. Not exact while
    /// messages are being written or deleted.
    pub total: u64,
    /// Whether Discord is still indexing the server's older messages, so
    /// that a later search may find more.
    pub still_indexing: bool,
}

impl FoundMessages {
    fn new(found: rda_model::guild::GuildSearch) -> Self {
        Self {
            messages: found.messages.into_iter().flatten().collect(),
            total: u64::try_from(found.total_results).unwrap_or(0),
            still_indexing: found.doing_deep_historical_index,
        }
    }
}
