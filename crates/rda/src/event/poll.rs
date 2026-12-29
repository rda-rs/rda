//! The end of a poll, as one event.

use rda_model::gateway::{DispatchEvent, EventKind, MessageCreate};
use rda_model::id::{ChannelId, EmojiId, GuildId, MessageId};
use rda_model::message::{EmbedType, MessageEmbed, MessageType, ReactionEmoji};

use super::{Event, EventImpl};

/// A poll ended and its votes are counted. Made from the poll result
/// message Discord posts once the final tally is done, so it comes once
/// per poll, with the final numbers. The bot's own polls are included,
/// also when the client leaves out the bot's own messages.
///
/// It needs the intent for messages where the poll is (Guild Messages or
/// Direct Messages), which registering a handler adds. The result is in an
/// embed of that message, which Discord hides without the privileged
/// Message Content intent: without it, only the ends of the bot's own polls
/// and of polls in DMs arrive here. The full per-answer
/// counts are on the poll message itself: get it with
/// [`fetch_poll`](Self::fetch_poll).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PollEnded {
    /// The channel of the poll.
    pub channel_id: ChannelId,
    /// The guild of the poll; `None` in a DM.
    pub guild_id: Option<GuildId>,
    /// The message that holds the poll.
    pub poll_message_id: MessageId,
    /// The poll result message Discord posted.
    pub result_message_id: MessageId,
    /// The poll's question.
    pub question: String,
    /// How many votes the poll got in total.
    pub total_votes: u64,
    /// The votes of the answer, or answers, with the most votes.
    pub winning_votes: u64,
    /// The answer with the most votes; `None` when there is no single
    /// winner, such as a tie or a poll nobody voted in.
    pub winner: Option<PollWinner>,
}

/// The winning answer of a [`PollEnded`] poll.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PollWinner {
    /// The answer's ID within the poll.
    pub answer_id: u32,
    /// The answer's text.
    pub text: Option<String>,
    /// The answer's emoji, if it has one.
    pub emoji: Option<ReactionEmoji>,
}

impl PollEnded {
    /// The event for a poll result message, or `None` for any other
    /// message or one that lacks the poll result.
    pub fn from_message(message: &MessageCreate) -> Option<Self> {
        if message.kind != MessageType::PollResult {
            return None;
        }
        // discord: developers/resources/message.mdx, "Poll result messages":
        // `message_reference` points to the poll message, and the message
        // has a `poll_result` embed.
        let poll_message_id = message.message_reference.as_ref()?.message_id?;
        let embed = message
            .embeds
            .iter()
            .find(|embed| embed.kind == Some(EmbedType::PollResult))?;
        let field = |name: &str| field(embed, name);
        let number = |name: &str| field(name).and_then(|value| value.parse::<u64>().ok());
        let answer = field("victor_answer_id").and_then(|id| id.parse().ok());
        let winner = answer.map(|answer_id| PollWinner {
            answer_id,
            text: field("victor_answer_text").map(str::to_owned),
            emoji: field("victor_answer_emoji_name").map(|name| {
                match number("victor_answer_emoji_id").and_then(EmojiId::new) {
                    Some(id) if field("victor_answer_emoji_animated") == Some("true") => {
                        ReactionEmoji::custom(id, name).animated()
                    }
                    Some(id) => ReactionEmoji::custom(id, name),
                    None => ReactionEmoji::unicode(name),
                }
            }),
        });
        Some(Self {
            channel_id: message.channel_id,
            guild_id: message.guild_id,
            poll_message_id,
            result_message_id: message.id,
            question: field("poll_question_text")?.to_owned(),
            total_votes: number("total_votes").unwrap_or(0),
            winning_votes: number("victor_answer_votes").unwrap_or(0),
            winner,
        })
    }
}

/// The value of the embed field `name`.
// discord: developers/resources/message.mdx, "Poll Result Embed Fields".
fn field<'a>(embed: &'a MessageEmbed, name: &str) -> Option<&'a str> {
    embed
        .fields
        .as_ref()?
        .iter()
        .find(|field| field.name.as_str() == name)
        .map(|field| field.value.as_str())
}

impl PollEnded {
    /// Fetches the poll message, with the final count of every answer in
    /// its `poll.results`.
    ///
    /// # Errors
    ///
    /// When the request fails, such as when the message was deleted.
    pub async fn fetch_poll(
        &self,
        via: &impl crate::ext::AsHttp,
    ) -> crate::Result<rda_model::message::Message> {
        Ok(via
            .as_http()
            .api()
            .get_message(self.channel_id, self.poll_message_id)
            .await?)
    }

    /// The users who voted for answer `answer`, as a lazy pager (see
    /// [`AnswerVoters`](rda_http::paginate::AnswerVoters)).
    pub fn voters(
        &self,
        via: &impl crate::ext::AsHttp,
        answer: u32,
    ) -> rda_http::paginate::AnswerVoters {
        via.as_http()
            .answer_voters(self.channel_id, self.poll_message_id, answer)
    }

    /// A link to the poll message.
    pub fn poll_link(&self) -> String {
        rda_model::format::message_link(self.guild_id, self.channel_id, self.poll_message_id)
    }
}

impl Event for PollEnded {
    const KINDS: &'static [EventKind] = &[EventKind::MessageCreate];

    fn from_dispatch(dispatch: &DispatchEvent) -> Option<Self> {
        match dispatch {
            DispatchEvent::MessageCreate(message) => Self::from_message(message),
            _ => None,
        }
    }
}

impl EventImpl for PollEnded {
    // discord: developers/resources/message.mdx, "Poll result messages":
    // "The author will be the same as the author of the poll", so the
    // result of the bot's own poll is a message of the bot.
    const OWN_MESSAGES: bool = true;
}

#[cfg(test)]
mod tests {
    use rda_model::json::FromJson as _;

    use super::*;

    fn message(kind: u8, fields: &str) -> MessageCreate {
        let json = format!(
            r#"{{"id": "60", "channel_id": "20", "guild_id": "5", "type": {kind},
            "author": {{"id": "2", "username": "a", "discriminator": "0"}}, "content": "",
            "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null, "tts": false,
            "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
            "pinned": false, "flags": 0, "components": [],
            "message_reference": {{"type": 0, "message_id": "50", "channel_id": "20"}},
            "embeds": [{{"type": "poll_result", "fields": [{fields}]}}]}}"#
        );
        MessageCreate::from_json(&mut json.into_bytes()).unwrap()
    }

    fn field(name: &str, value: &str) -> String {
        format!(r#"{{"name": "{name}", "value": "{value}", "inline": false}}"#)
    }

    #[test]
    fn a_poll_result_message_becomes_poll_ended() {
        let fields = [
            field("poll_question_text", "Lunch?"),
            field("victor_answer_votes", "4"),
            field("total_votes", "7"),
            field("victor_answer_id", "2"),
            field("victor_answer_text", "Pizza"),
            field("victor_answer_emoji_name", "🍕"),
        ]
        .join(",");
        let ended = PollEnded::from_message(&message(46, &fields)).unwrap();
        assert_eq!(ended.poll_message_id.get(), 50);
        assert_eq!(ended.result_message_id.get(), 60);
        assert_eq!(ended.guild_id.map(|id| id.get()), Some(5));
        assert_eq!(ended.poll_link(), "https://discord.com/channels/5/20/50");
        assert_eq!(ended.question, "Lunch?");
        assert_eq!((ended.total_votes, ended.winning_votes), (7, 4));
        let winner = ended.winner.unwrap();
        assert_eq!(winner.answer_id, 2);
        assert_eq!(winner.text.as_deref(), Some("Pizza"));
        assert_eq!(winner.emoji, Some(ReactionEmoji::unicode("🍕")));
    }

    #[test]
    fn a_tie_has_no_winner_and_other_messages_are_ignored() {
        let fields = [
            field("poll_question_text", "Lunch?"),
            field("victor_answer_votes", "3"),
            field("total_votes", "6"),
        ]
        .join(",");
        let tie = PollEnded::from_message(&message(46, &fields)).unwrap();
        assert!(tie.winner.is_none());
        assert!(PollEnded::from_message(&message(0, &fields)).is_none());
        assert!(
            PollEnded::from_message(&message(46, "")).is_none(),
            "no question"
        );
    }
}
