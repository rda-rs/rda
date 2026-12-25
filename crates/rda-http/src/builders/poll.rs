//! Polls: a question with up to ten answers that members vote on.
//!
//! Build one with [`Poll`] and send it with a message through
//! [`Reply::poll`](super::Reply::poll). Discord counts the votes; the poll
//! closes by itself after its [duration](Poll::duration), or earlier when
//! the bot ends it.

use std::time::Duration;

use rda_model::id::EmojiId;
use rda_model::limits;
use rda_model::str::Str;
use rda_model::utils::args::{AnyEmoji, CustomEmoji};

use super::ValidationError;
use crate::api::{
    PollAnswerCreateRequest, PollCreateRequest, PollEmojiCreateRequest, PollMedia,
    PollMediaCreateRequest,
};

// discord: developers/resources/poll.mdx, "Poll Media Object" (question up
// to 300 characters, an answer up to 55), "Poll Answer Object" (at most 10
// answers) and "Poll Create Request Object" (duration in hours, up to 32
// days); discord-api-spec `PollCreateRequest` (1 to 10 answers, duration
// 1 to 768), `PollMediaCreateRequest` (text at least 1 character) and
// `PollEmojiCreateRequest` (emoji name up to 32 characters).
/// The longest poll question, in characters.
pub const MAX_QUESTION_CHARS: usize = limits::POLL_QUESTION;
/// The longest poll answer, in characters.
pub const MAX_ANSWER_CHARS: usize = limits::POLL_ANSWER;
/// The most answers in one poll.
pub const MAX_ANSWERS: usize = limits::POLL_ANSWERS;
/// The longest a poll can stay open: 768 hours (32 days).
pub const MAX_DURATION: Duration = Duration::from_secs(768 * HOUR);
/// The longest name of a Unicode answer emoji, in characters.
pub const MAX_EMOJI_NAME_CHARS: usize = 32;

const HOUR: u64 = 3600;

/// The emoji shown before a poll answer: a Unicode emoji or one of the
/// guild's (or application's) custom emoji.
///
/// Converts from a string, from an [`EmojiId`] (custom) and from an
/// [`AnyEmoji`] that a user entered, so [`Poll::answer_with_emoji`] takes them
/// directly. A string is a Unicode emoji, or a custom one written as in a
/// message (`<:name:id>`, `<a:name:id>`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AnswerEmoji {
    /// A Unicode emoji such as `"🍕"`.
    Unicode(Str),
    /// A custom emoji, by its ID. The bot must be able to use it.
    Custom(EmojiId),
}

impl From<&str> for AnswerEmoji {
    fn from(emoji: &str) -> Self {
        match CustomEmoji::parse(emoji) {
            Some(emoji) => Self::Custom(emoji.id()),
            None => Self::Unicode(emoji.into()),
        }
    }
}

impl From<String> for AnswerEmoji {
    fn from(emoji: String) -> Self {
        Self::from(emoji.as_str())
    }
}

impl From<&AnyEmoji> for AnswerEmoji {
    fn from(emoji: &AnyEmoji) -> Self {
        match emoji {
            AnyEmoji::Custom(emoji) => Self::Custom(emoji.id()),
            emoji => Self::Unicode(emoji.into()),
        }
    }
}

impl From<AnyEmoji> for AnswerEmoji {
    fn from(emoji: AnyEmoji) -> Self {
        Self::from(&emoji)
    }
}

impl From<EmojiId> for AnswerEmoji {
    fn from(emoji: EmojiId) -> Self {
        Self::Custom(emoji)
    }
}

/// One answer of a [`Poll`].
#[derive(Clone, Debug, PartialEq, Eq)]
struct Answer {
    text: Str,
    emoji: Option<AnswerEmoji>,
}

/// A poll to send with a message: a question, its answers, how long it
/// stays open and whether members may pick more than one answer.
///
/// Attach it to a message with [`Reply::poll`](super::Reply::poll). The
/// poll is checked against Discord's limits when the message is sent (or
/// with [`validate`](Self::validate)): a question of 1 to 300 characters,
/// 1 to 10 answers of 1 to 55 characters each, and a duration of whole
/// hours from 1 hour to 32 days (768 hours). Without
/// [`duration`](Self::duration) Discord keeps the poll open for 24 hours.
///
/// A poll cannot be changed once sent: Discord does not allow editing a
/// poll message, only [ending](crate::client::Api::poll_expire) the poll
/// early. Bots cannot vote. In a server, sending a poll needs the Send
/// Polls permission besides Send Messages.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use rda_http::builders::Reply;
/// use rda_http::builders::poll::Poll;
///
/// let poll = Poll::new("Where should we eat?")
///     .answer("Burgers")
///     .answer_with_emoji("Pizza", "🍕")
///     .duration(Duration::from_secs(4 * 3600))
///     .multiselect();
/// let reply = Reply::new().poll(poll);
/// assert!(reply.validate().is_ok());
///
/// let half_hour = Poll::new("Lunch?").answer("Yes").duration(Duration::from_secs(1800));
/// assert!(half_hour.validate().is_err(), "half an hour is not a whole hour");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[must_use]
pub struct Poll {
    question: Str,
    answers: Vec<Answer>,
    duration: Option<Duration>,
    multiselect: bool,
}

impl Poll {
    /// A poll asking `question`, with no answers yet: add 1 to 10 with
    /// [`answer`](Self::answer).
    pub fn new(question: impl Into<Str>) -> Self {
        Self {
            question: question.into(),
            answers: Vec::new(),
            duration: None,
            multiselect: false,
        }
    }

    /// Adds an answer with `text`. Answers are shown in the order they are
    /// added; Discord numbers them from 1 in that order, and those numbers
    /// are the answer IDs that voter lists and vote events use.
    pub fn answer(mut self, text: impl Into<Str>) -> Self {
        self.answers.push(Answer {
            text: text.into(),
            emoji: None,
        });
        self
    }

    /// Adds an answer with `text` and an emoji shown before it: a Unicode
    /// emoji such as `"🍕"`, or a custom emoji's [`EmojiId`].
    pub fn answer_with_emoji(
        mut self,
        text: impl Into<Str>,
        emoji: impl Into<AnswerEmoji>,
    ) -> Self {
        self.answers.push(Answer {
            text: text.into(),
            emoji: Some(emoji.into()),
        });
        self
    }

    /// Sets how long the poll stays open, in whole hours from 1 hour to 32
    /// days (768 hours); see [`MAX_DURATION`]. Discord's default is 24
    /// hours. A duration that is not a whole number of hours fails
    /// [validation](Self::validate) rather than being rounded.
    pub fn duration(mut self, duration: Duration) -> Self {
        self.duration = Some(duration);
        self
    }

    /// Lets members pick more than one answer. By default each member picks
    /// one.
    pub fn multiselect(self) -> Self {
        self.multiselect_if(true)
    }

    /// Lets members pick more than one answer if `condition` is true and
    /// only one if it is false, undoing an earlier
    /// [`multiselect`](Self::multiselect). Use it when the poll's author
    /// chooses, for example through a command option.
    pub fn multiselect_if(mut self, condition: bool) -> Self {
        self.multiselect = condition;
        self
    }

    /// The question.
    pub fn question(&self) -> &str {
        &self.question
    }

    /// How many answers the poll has.
    pub fn answer_count(&self) -> usize {
        self.answers.len()
    }

    /// Checks the poll against Discord's limits, so a mistake fails here
    /// instead of as a rejected request. Paths in the error start with
    /// `poll`, such as `poll.answers[2].text`.
    ///
    /// # Errors
    ///
    /// The first rule broken: a question that is empty or over 300
    /// characters; no answers or more than 10; an answer that is empty or
    /// over 55 characters; a Unicode answer emoji that is empty or over 32
    /// characters; a duration under 1 hour, over 768 hours, or not a whole
    /// number of hours.
    pub fn validate(&self) -> Result<(), ValidationError> {
        let question = self.question.chars().count();
        if question == 0 || question > MAX_QUESTION_CHARS {
            return Err(ValidationError::new(
                "poll.question",
                "question characters (1 to 300)",
                MAX_QUESTION_CHARS,
                question,
            ));
        }
        if self.answers.is_empty() || self.answers.len() > MAX_ANSWERS {
            return Err(ValidationError::new(
                "poll.answers",
                "answers (1 to 10)",
                MAX_ANSWERS,
                self.answers.len(),
            ));
        }
        for (index, answer) in self.answers.iter().enumerate() {
            let chars = answer.text.chars().count();
            if chars == 0 || chars > MAX_ANSWER_CHARS {
                return Err(ValidationError::new(
                    format!("poll.answers[{index}].text"),
                    "answer characters (1 to 55)",
                    MAX_ANSWER_CHARS,
                    chars,
                ));
            }
            if let Some(AnswerEmoji::Unicode(name)) = &answer.emoji {
                let chars = name.chars().count();
                if chars == 0 || chars > MAX_EMOJI_NAME_CHARS {
                    return Err(ValidationError::new(
                        format!("poll.answers[{index}].emoji"),
                        "emoji characters (1 to 32)",
                        MAX_EMOJI_NAME_CHARS,
                        chars,
                    ));
                }
            }
        }
        if let Some(duration) = self.duration {
            if duration.as_secs() % HOUR != 0 || duration.subsec_nanos() != 0 {
                return Err(ValidationError::invalid(
                    "poll.duration",
                    "a poll lasts whole hours; round the duration",
                ));
            }
            let hours = duration.as_secs() / HOUR;
            if hours == 0 || duration > MAX_DURATION {
                return Err(ValidationError::new(
                    "poll.duration",
                    "hours (1 to 768)",
                    768,
                    usize::try_from(hours).unwrap_or(usize::MAX),
                ));
            }
        }
        Ok(())
    }
}

impl From<Poll> for PollCreateRequest {
    /// The request object Discord takes. It does not check the limits; see
    /// [`Poll::validate`].
    fn from(poll: Poll) -> Self {
        let answers = poll.answers.into_iter().map(|answer| {
            let mut media = PollMediaCreateRequest::new().text(answer.text);
            // discord: developers/resources/poll.mdx, "Poll Media Object":
            // an answer emoji is sent as only `id` (custom) or only `name`
            // (Unicode).
            match answer.emoji {
                Some(AnswerEmoji::Unicode(name)) => {
                    media = media.emoji(PollEmojiCreateRequest::new().name(name));
                }
                Some(AnswerEmoji::Custom(id)) => {
                    media = media.emoji(PollEmojiCreateRequest::new().id(id.cast()));
                }
                None => {}
            }
            PollAnswerCreateRequest::new(media)
        });
        let mut body = PollCreateRequest::new(answers, PollMedia::new().text(poll.question));
        if let Some(duration) = poll.duration {
            // Whole hours after validation; i64 always holds them.
            let hours = i64::try_from(duration.as_secs() / HOUR).unwrap_or(i64::MAX);
            body = body.duration(hours);
        }
        if poll.multiselect {
            body = body.allow_multiselect(true);
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hours(hours: u64) -> Duration {
        Duration::from_secs(hours * HOUR)
    }

    #[test]
    fn multiselect_with_a_condition_matches_the_plain_setter() {
        assert_eq!(
            Poll::new("Lunch?").multiselect_if(true),
            Poll::new("Lunch?").multiselect()
        );
        assert_eq!(
            Poll::new("Lunch?").multiselect().multiselect_if(false),
            Poll::new("Lunch?")
        );
    }

    #[test]
    fn a_poll_serializes_to_the_create_request() {
        let poll = Poll::new("Lunch?")
            .answer("Burgers")
            .answer_with_emoji("Pizza", "🍕")
            .answer_with_emoji("Tacos", EmojiId::new(41771983429993937).unwrap())
            .duration(hours(48))
            .multiselect();
        let json = serde_json::to_value(PollCreateRequest::from(poll)).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "allow_multiselect": true,
                "answers": [
                    {"poll_media": {"text": "Burgers"}},
                    {"poll_media": {"emoji": {"name": "🍕"}, "text": "Pizza"}},
                    {"poll_media": {"emoji": {"id": "41771983429993937"}, "text": "Tacos"}},
                ],
                "duration": 48,
                "question": {"text": "Lunch?"},
            })
        );
        let plain = serde_json::to_value(PollCreateRequest::from(Poll::new("Q").answer("A")));
        assert_eq!(
            plain.unwrap(),
            serde_json::json!({"answers": [{"poll_media": {"text": "A"}}], "question": {"text": "Q"}}),
            "defaults are left to Discord"
        );
    }

    #[test]
    fn every_limit_is_checked() {
        let ok = || Poll::new("Q").answer("A");
        assert!(ok().validate().is_ok());
        assert!(ok().duration(hours(1)).validate().is_ok());
        assert!(ok().duration(MAX_DURATION).validate().is_ok());

        let path = |poll: Poll| poll.validate().unwrap_err().path;
        assert_eq!(path(Poll::new("").answer("A")), "poll.question");
        assert_eq!(
            path(Poll::new("q".repeat(301)).answer("A")),
            "poll.question"
        );
        assert!(Poll::new("q".repeat(300)).answer("A").validate().is_ok());
        assert_eq!(path(Poll::new("Q")), "poll.answers");
        let eleven = (0..11).fold(Poll::new("Q"), |poll, n| poll.answer(n.to_string()));
        assert_eq!(path(eleven), "poll.answers");
        let ten = (0..10).fold(Poll::new("Q"), |poll, n| poll.answer(n.to_string()));
        assert!(ten.validate().is_ok());
        assert_eq!(path(ok().answer("a".repeat(56))), "poll.answers[1].text");
        assert!(ok().answer("a".repeat(55)).validate().is_ok());
        assert_eq!(path(ok().answer("")), "poll.answers[1].text");
        assert_eq!(
            path(ok().answer_with_emoji("B", "")),
            "poll.answers[1].emoji"
        );
        assert_eq!(path(ok().duration(Duration::ZERO)), "poll.duration");
        assert_eq!(path(ok().duration(hours(769))), "poll.duration");
        assert_eq!(
            path(ok().duration(Duration::from_secs(5400))),
            "poll.duration"
        );
        assert_eq!(
            path(ok().duration(Duration::from_millis(3_600_001))),
            "poll.duration"
        );
    }

    #[test]
    fn the_error_says_what_to_fix() {
        let error = Poll::new("Q")
            .answer("A")
            .duration(hours(800))
            .validate()
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "poll.duration: hours (1 to 768) is 800, the limit is 768"
        );
    }

    #[test]
    fn an_answer_reads_a_custom_emoji_as_messages_write_it() {
        let id = EmojiId::new(392_938_283_556_143_104).unwrap();
        for written in [
            "<:party:392938283556143104>",
            "<a:a_long_name_for_an_emoji:392938283556143104>",
        ] {
            assert_eq!(AnswerEmoji::from(written), AnswerEmoji::Custom(id));
            let entered = AnyEmoji::parse(written).unwrap();
            assert_eq!(AnswerEmoji::from(&entered), AnswerEmoji::Custom(id));
            assert_eq!(AnswerEmoji::from(entered), AnswerEmoji::Custom(id));
            assert_eq!(
                AnswerEmoji::from(written.to_owned()),
                AnswerEmoji::Custom(id)
            );
        }
        assert_eq!(
            AnswerEmoji::from(AnyEmoji::parse("\u{1f355}").unwrap()),
            AnswerEmoji::from("\u{1f355}")
        );
        assert_eq!(
            AnswerEmoji::from("\u{1f355}"),
            AnswerEmoji::Unicode("\u{1f355}".into())
        );
    }
}
