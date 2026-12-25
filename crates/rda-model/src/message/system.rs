//! What system messages say, what can be done with a message, and whom
//! messages mention.

use super::{Message, MessageType};
use crate::id::UserId;

impl Message {
    /// What a system message says, such as "Nelly pinned a message.", in
    /// English and without formatting; `None` for a message somebody wrote
    /// (or a bot sent) and for types this version does not know.
    ///
    /// Discord sends system messages without a text: the client makes it from
    /// the type and the other fields, in the reader's language. This is for
    /// logs, exports and bridges to other chats. The words are RDA's own, not
    /// those of the client, and may change; to act on such a message, look at
    /// its [`kind`](Self::kind).
    ///
    /// People are named by their
    /// [display name](crate::user::User::display_name). The names, and texts
    /// like a new channel name, are what users chose: escape them where
    /// markdown matters.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::message::Message;
    ///
    /// fn line(message: &Message) -> String {
    ///     match message.system_text() {
    ///         Some(text) => format!("* {text}"),
    ///         None => format!("{}: {}", message.author.display_name(), message.content),
    ///     }
    /// }
    /// ```
    // discord: developers/resources/message.mdx, "Message Types", "Embed
    // Fields by Embed Type" (poll results), "Role Subscription Data Object".
    pub fn system_text(&self) -> Option<String> {
        use MessageType as Kind;
        let who = self.author.display_name();
        let content = &self.content;
        // The other person of a change to a group or a thread.
        let whom = || match self.mentions.first() {
            Some(user) if user.id != self.author.id => user.display_name(),
            _ => "someone",
        };
        let boosted = |level: Option<u8>| {
            let times = match content.as_str() {
                "" | "1" => String::new(),
                times => format!(" {times} times"),
            };
            let level = level.map(|level| format!(" It has reached level {level}."));
            format!(
                "{who} boosted the server{times}.{}",
                level.unwrap_or_default()
            )
        };
        Some(match self.kind {
            Kind::RecipientAdd => format!("{who} added {}.", whom()),
            Kind::RecipientRemove => match self.mentions.first() {
                Some(user) if user.id != self.author.id => {
                    format!("{who} removed {}.", user.display_name())
                }
                _ => format!("{who} left."),
            },
            Kind::Call => match self.call.as_ref().and_then(|call| call.ended_timestamp) {
                Some(_) => format!("{who} started a call, which has ended."),
                None => format!("{who} started a call."),
            },
            Kind::ChannelNameChange => format!("{who} changed the name to \"{content}\"."),
            Kind::ChannelIconChange => format!("{who} changed the icon."),
            Kind::ChannelPinnedMessage => format!("{who} pinned a message."),
            Kind::UserJoin => format!("{who} joined the server."),
            Kind::GuildBoost => boosted(None),
            Kind::GuildBoostTier1 => boosted(Some(1)),
            Kind::GuildBoostTier2 => boosted(Some(2)),
            Kind::GuildBoostTier3 => boosted(Some(3)),
            Kind::ChannelFollowAdd => {
                format!("{who} followed {content}; its announcements appear here.")
            }
            Kind::GuildDiscoveryDisqualified => {
                "The server was removed from Server Discovery: it no longer meets the requirements."
                    .to_owned()
            }
            Kind::GuildDiscoveryRequalified => {
                "The server meets the requirements of Server Discovery again and is listed."
                    .to_owned()
            }
            Kind::GuildDiscoveryGracePeriodInitialWarning => {
                "The server has not met the requirements of Server Discovery for a week.".to_owned()
            }
            Kind::GuildDiscoveryGracePeriodFinalWarning => {
                "The server has not met the requirements of Server Discovery for three weeks; it \
                 is removed after one more."
                    .to_owned()
            }
            Kind::ThreadCreated => format!("{who} started the thread \"{content}\"."),
            Kind::ThreadStarterMessage => "The first message of the thread.".to_owned(),
            Kind::GuildInviteReminder => "A reminder to invite people to the server.".to_owned(),
            Kind::AutoModerationAction => format!("AutoMod acted on a message by {who}."),
            Kind::RoleSubscriptionPurchase => match &self.role_subscription_data {
                Some(data) => {
                    let what = if data.is_renewal {
                        "renewed"
                    } else {
                        "subscribed to"
                    };
                    let months = match data.total_months_subscribed {
                        1 => "1 month".to_owned(),
                        months => format!("{months} months"),
                    };
                    format!("{who} {what} {} ({months} in all).", data.tier_name)
                }
                None => format!("{who} bought a role subscription."),
            },
            Kind::InteractionPremiumUpsell => {
                format!("{who} used something that needs a purchase.")
            }
            Kind::StageStart => format!("{who} started the stage \"{content}\"."),
            Kind::StageEnd => format!("{who} ended the stage \"{content}\"."),
            Kind::StageSpeaker => format!("{who} is now a speaker."),
            Kind::StageTopic => format!("{who} changed the stage's topic to \"{content}\"."),
            Kind::GuildApplicationPremiumSubscription => {
                format!("{who} bought a subscription to an app for the server.")
            }
            Kind::GuildIncidentAlertModeEnabled => {
                format!("{who} turned on security actions until {content}.")
            }
            Kind::GuildIncidentAlertModeDisabled => format!("{who} turned off security actions."),
            Kind::GuildIncidentReportRaid => format!("{who} reported a raid."),
            Kind::GuildIncidentReportFalseAlarm => format!("{who} reported a false alarm."),
            Kind::PollResult => {
                let field = |name: &str| {
                    let fields = self.embeds.first()?.fields.as_ref()?;
                    let field = fields.iter().find(|field| field.name.as_str() == name)?;
                    Some(field.value.as_str())
                };
                let question = field("poll_question_text").unwrap_or_default();
                match field("victor_answer_text") {
                    Some(answer) => {
                        format!("The poll \"{question}\" by {who} has ended. Most votes: {answer}.")
                    }
                    None => format!("The poll \"{question}\" by {who} has ended."),
                }
            }
            Kind::HdStreamingUpgraded => format!("{who} upgraded the quality of streams."),
            Kind::PurchaseNotification => {
                let purchase = self.purchase_notification.as_ref();
                match purchase.and_then(|purchase| purchase.guild_product_purchase.as_ref()) {
                    Some(product) => format!("{who} bought {}.", product.product_name),
                    None => format!("{who} bought something."),
                }
            }
            _ => return None,
        })
    }
}

impl MessageType {
    /// Whether Discord wrote the message, such as "Nelly pinned a message.",
    /// and not a user or a bot. False for normal messages, replies and the
    /// answers to commands.
    ///
    /// The message a thread starts with, when the thread was made from a
    /// message, counts as one: it is empty and only refers to the message in
    /// the parent channel. A type this version does not know counts as one
    /// too, since every type added after the first few is one.
    ///
    /// ```
    /// use rda_model::message::MessageType;
    ///
    /// assert!(MessageType::UserJoin.is_system());
    /// assert!(!MessageType::Reply.is_system());
    /// ```
    pub const fn is_system(self) -> bool {
        !matches!(
            self,
            Self::Default | Self::Reply | Self::ChatInputCommand | Self::ContextMenuCommand
        )
    }

    /// Whether a message of this type can be deleted. Discord refuses it for
    /// a few system messages: calls, changes of a group DM or of a channel's
    /// name or picture, and the message a thread starts with.
    ///
    /// True for a type this version does not know. It says nothing about
    /// permissions; the notice of an AutoMod action needs Manage Messages.
    ///
    /// ```
    /// use rda_model::message::MessageType;
    ///
    /// assert!(MessageType::ChannelPinnedMessage.is_deletable());
    /// assert!(!MessageType::ThreadStarterMessage.is_deletable());
    /// ```
    // discord: developers/resources/message.mdx, "Message Types", the column
    // "Deletable".
    pub const fn is_deletable(self) -> bool {
        !matches!(
            self,
            Self::RecipientAdd
                | Self::RecipientRemove
                | Self::Call
                | Self::ChannelNameChange
                | Self::ChannelIconChange
                | Self::ThreadStarterMessage
        )
    }
}

impl Message {
    /// Whether Discord wrote the message and not a user or a bot; see
    /// [`MessageType::is_system`]. [`system_text`](Self::system_text) says
    /// what it means.
    pub const fn is_system(&self) -> bool {
        self.kind.is_system()
    }

    /// Whether Discord lets the message be forwarded, as far as the message
    /// itself says: not for system messages, nor for one with a poll, a call
    /// or an activity.
    ///
    /// The bot must also be able to read the message's content; Discord
    /// refuses the request otherwise.
    // discord: developers/resources/message.mdx, "Message Reference Types"
    // (FORWARD).
    pub const fn is_forwardable(&self) -> bool {
        !self.kind.is_system()
            && self.poll.is_none()
            && self.call.is_none()
            && self.activity.is_none()
    }

    /// Whether the message mentions `user` by name: with `<@id>` in its
    /// text, or as a reply that pings its author. Mentions through a role,
    /// `@everyone` or `@here` do not count.
    pub fn mentions_user(&self, user: UserId) -> bool {
        self.mentions.iter().any(|mentioned| mentioned.id == user)
    }
}

impl crate::gateway::MessageCreate {
    /// Whether the message mentions `user` by name; see
    /// [`Message::mentions_user`].
    pub fn mentions_user(&self, user: UserId) -> bool {
        self.mentions.iter().any(|mentioned| mentioned.id == user)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: i64, more: &str) -> Message {
        let json = format!(
            r#"{{"id":"1","channel_id":"2","type":{kind},"content":"","tts":false,
            "author":{{"id":"3","username":"nelly","discriminator":"0","global_name":"Nelly","avatar":null}},
            "timestamp":"2026-01-01T00:00:00+00:00","edited_timestamp":null,"mention_everyone":false,
            "mentions":[],"mention_roles":[],"attachments":[],"embeds":[],"components":[],
            "pinned":false,"flags":0}}"#
        );
        let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let more: serde_json::Value = serde_json::from_str(more).unwrap();
        for (key, part) in more.as_object().unwrap() {
            value[key] = part.clone();
        }
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn system_messages_say_what_happened() {
        let karl = r#"{"mentions":[{"id":"4","username":"karl","discriminator":"0","global_name":null,"avatar":null}]}"#;
        for (kind, more, text) in [
            (1, karl, "Nelly added karl."),
            (2, karl, "Nelly removed karl."),
            (2, "{}", "Nelly left."),
            (
                4,
                r#"{"content":"plans"}"#,
                "Nelly changed the name to \"plans\".",
            ),
            (6, "{}", "Nelly pinned a message."),
            (7, "{}", "Nelly joined the server."),
            (8, "{}", "Nelly boosted the server."),
            (
                10,
                r#"{"content":"3"}"#,
                "Nelly boosted the server 3 times. It has reached level 2.",
            ),
            (
                46,
                r#"{"embeds":[{"type":"poll_result","fields":[
                    {"name":"poll_question_text","value":"Pizza?"},
                    {"name":"victor_answer_text","value":"Yes"}]}]}"#,
                "The poll \"Pizza?\" by Nelly has ended. Most votes: Yes.",
            ),
            (44, "{}", "Nelly bought something."),
        ] {
            let message = message(kind, more);
            assert_eq!(message.system_text().as_deref(), Some(text), "type {kind}");
        }
    }

    #[test]
    fn what_people_write_is_no_system_message() {
        for kind in [0, 19, 20, 23, 9_999] {
            assert_eq!(message(kind, "{}").system_text(), None, "type {kind}");
        }
    }

    #[test]
    fn types_say_what_can_be_done() {
        for kind in 0..200 {
            let found = MessageType::from_value(kind);
            let system = !matches!(kind, 0 | 19 | 20 | 23);
            assert_eq!(found.is_system(), system, "type {kind}");
            let deletable = !matches!(kind, 1..=5 | 21);
            assert_eq!(found.is_deletable(), deletable, "type {kind}");
            assert_eq!(message(kind, "{}").is_forwardable(), !system);
        }
        let activity = message(0, r#"{"activity":{"type":3}}"#);
        assert!(!activity.is_forwardable() && !activity.is_system());
    }

    #[test]
    fn every_known_system_type_has_a_text() {
        for kind in 0..200 {
            let known = !matches!(MessageType::from_value(kind), MessageType::Unknown(_));
            let written = matches!(kind, 0 | 19 | 20 | 23);
            if known && !written {
                assert!(message(kind, "{}").system_text().is_some(), "type {kind}");
            }
        }
    }
}
