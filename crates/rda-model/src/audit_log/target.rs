//! What an audit log entry is about, and what happened to it.

use super::{AuditLogActionType, AuditLogEntry};
use crate::gateway::GuildAuditLogEntryCreate;
use crate::id::{
    AutoModerationRuleId, ChannelId, EmojiId, GenericId, GuildId, IntegrationId, RoleId,
    ScheduledEventId, SoundboardSoundId, StageInstanceId, StickerId, UserId, WebhookId,
};

/// Whether an audit log entry is about something that was created, changed or
/// deleted; from [`AuditLogActionType::change_kind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AuditLogChangeKind {
    /// It was created.
    Create,
    /// It existed before and still does.
    Update,
    /// It was deleted.
    Delete,
}

/// What an audit log entry is about, with the ID in its own type; from
/// [`AuditLogEntry::target`] and
/// [`GuildAuditLogEntryCreate::target`](crate::gateway::GuildAuditLogEntryCreate::target).
///
/// It may be deleted by now, or have been deleted by the very action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AuditLogTarget {
    /// The server itself.
    Guild(GuildId),
    /// A channel or thread. Also for the permission overwrites in a channel,
    /// and for messages that were deleted together.
    Channel(ChannelId),
    /// A user: a member, someone banned or unbanned, or the author of a
    /// message that was deleted by itself, pinned or unpinned.
    User(UserId),
    /// A role.
    Role(RoleId),
    /// A webhook.
    Webhook(WebhookId),
    /// A custom emoji.
    Emoji(EmojiId),
    /// A sticker.
    Sticker(StickerId),
    /// A soundboard sound.
    SoundboardSound(SoundboardSoundId),
    /// An integration, such as a bot or a linked Twitch account.
    Integration(IntegrationId),
    /// A stage instance.
    StageInstance(StageInstanceId),
    /// A scheduled event.
    ScheduledEvent(ScheduledEventId),
    /// An auto moderation rule.
    AutoModerationRule(AutoModerationRuleId),
    /// Something else, or an action this version of RDA does not know. For
    /// changed command permissions it is the ID of the command or of its app.
    Other(GenericId),
}

impl AuditLogActionType {
    /// Whether the action created, changed or deleted something, going by the
    /// name Discord gives it. `None` for actions that are none of the three,
    /// such as a kick, a ban, a voice move or a pin, and for one this version
    /// of RDA does not know.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::audit_log::{AuditLogActionType, AuditLogChangeKind};
    ///
    /// let deleted = AuditLogActionType::RoleDelete.change_kind();
    /// assert_eq!(deleted, Some(AuditLogChangeKind::Delete));
    /// assert_eq!(AuditLogActionType::MemberKick.change_kind(), None);
    /// ```
    // No `_` arm in these two, so that a new action is decided on.
    pub const fn change_kind(self) -> Option<AuditLogChangeKind> {
        use AuditLogChangeKind::{Create, Delete, Update};

        Some(match self {
            Self::ChannelCreate
            | Self::ChannelOverwriteCreate
            | Self::RoleCreate
            | Self::InviteCreate
            | Self::WebhookCreate
            | Self::EmojiCreate
            | Self::IntegrationCreate
            | Self::StageInstanceCreate
            | Self::StickerCreate
            | Self::GuildScheduledEventCreate
            | Self::ThreadCreate
            | Self::SoundboardSoundCreate
            | Self::AutoModerationRuleCreate
            | Self::CreatorMonetizationRequestCreated
            | Self::OnboardingPromptCreate
            | Self::OnboardingCreate
            | Self::HomeSettingsCreate
            | Self::VoiceChannelStatusCreate
            | Self::GuildScheduledEventExceptionCreate => Create,
            Self::GuildUpdate
            | Self::ChannelUpdate
            | Self::ChannelOverwriteUpdate
            | Self::ChannelPositionUpdate
            | Self::MemberUpdate
            | Self::MemberRoleUpdate
            | Self::RoleUpdate
            | Self::RolePositionUpdate
            | Self::InviteUpdate
            | Self::WebhookUpdate
            | Self::EmojiUpdate
            | Self::IntegrationUpdate
            | Self::StageInstanceUpdate
            | Self::StickerUpdate
            | Self::GuildScheduledEventUpdate
            | Self::ThreadUpdate
            | Self::ApplicationCommandPermissionUpdate
            | Self::SoundboardSoundUpdate
            | Self::AutoModerationRuleUpdate
            | Self::OnboardingPromptUpdate
            | Self::OnboardingUpdate
            | Self::HomeSettingsUpdate
            | Self::GuildScheduledEventExceptionUpdate
            | Self::GuildProfileUpdate => Update,
            Self::ChannelDelete
            | Self::ChannelOverwriteDelete
            | Self::RoleDelete
            | Self::InviteDelete
            | Self::WebhookDelete
            | Self::EmojiDelete
            | Self::MessageDelete
            | Self::MessageBulkDelete
            | Self::IntegrationDelete
            | Self::StageInstanceDelete
            | Self::StickerDelete
            | Self::GuildScheduledEventDelete
            | Self::ThreadDelete
            | Self::SoundboardSoundDelete
            | Self::AutoModerationRuleDelete
            | Self::OnboardingPromptDelete
            | Self::VoiceChannelStatusDelete
            | Self::GuildScheduledEventExceptionDelete => Delete,
            Self::MemberKick
            | Self::MemberPrune
            | Self::MemberBanAdd
            | Self::MemberBanRemove
            | Self::MemberMove
            | Self::MemberDisconnect
            | Self::BotAdd
            | Self::MessagePin
            | Self::MessageUnpin
            | Self::AutoModerationBlockMessage
            | Self::AutoModerationFlagToChannel
            | Self::AutoModerationUserCommDisabled
            | Self::AutoModerationQuarantineUser
            | Self::CreatorMonetizationTermsAccepted
            | Self::GuildHomeFeatureItem
            | Self::GuildHomeRemoveItem
            | Self::HarmfulLinksBlockedMessage
            | Self::Unknown(_) => return None,
        })
    }

    // discord: developers/resources/audit-log.mdx, "Audit Log Events" (the
    // object each action is about) and "Audit Log Entry Object" (command
    // permissions). It does not say what the target of the message actions
    // is; Discord sends the author, and the channel for a bulk delete.
    const fn target(self, id: GenericId) -> AuditLogTarget {
        use AuditLogTarget as Target;

        match self {
            Self::GuildUpdate => Target::Guild(id.cast()),
            Self::ChannelCreate
            | Self::ChannelUpdate
            | Self::ChannelDelete
            | Self::ChannelOverwriteCreate
            | Self::ChannelOverwriteUpdate
            | Self::ChannelOverwriteDelete
            | Self::MessageBulkDelete
            | Self::ThreadCreate
            | Self::ThreadUpdate
            | Self::ThreadDelete => Target::Channel(id.cast()),
            Self::MemberKick
            | Self::MemberBanAdd
            | Self::MemberBanRemove
            | Self::MemberUpdate
            | Self::MemberRoleUpdate
            | Self::BotAdd
            | Self::MessageDelete
            | Self::MessagePin
            | Self::MessageUnpin
            | Self::AutoModerationBlockMessage
            | Self::AutoModerationFlagToChannel
            | Self::AutoModerationUserCommDisabled
            | Self::AutoModerationQuarantineUser => Target::User(id.cast()),
            Self::RoleCreate | Self::RoleUpdate | Self::RoleDelete => Target::Role(id.cast()),
            Self::WebhookCreate | Self::WebhookUpdate | Self::WebhookDelete => {
                Target::Webhook(id.cast())
            }
            Self::EmojiCreate | Self::EmojiUpdate | Self::EmojiDelete => Target::Emoji(id.cast()),
            Self::StickerCreate | Self::StickerUpdate | Self::StickerDelete => {
                Target::Sticker(id.cast())
            }
            Self::SoundboardSoundCreate
            | Self::SoundboardSoundUpdate
            | Self::SoundboardSoundDelete => Target::SoundboardSound(id.cast()),
            Self::IntegrationCreate | Self::IntegrationUpdate | Self::IntegrationDelete => {
                Target::Integration(id.cast())
            }
            Self::StageInstanceCreate | Self::StageInstanceUpdate | Self::StageInstanceDelete => {
                Target::StageInstance(id.cast())
            }
            Self::GuildScheduledEventCreate
            | Self::GuildScheduledEventUpdate
            | Self::GuildScheduledEventDelete => Target::ScheduledEvent(id.cast()),
            Self::AutoModerationRuleCreate
            | Self::AutoModerationRuleUpdate
            | Self::AutoModerationRuleDelete => Target::AutoModerationRule(id.cast()),
            Self::ChannelPositionUpdate
            | Self::MemberPrune
            | Self::MemberMove
            | Self::MemberDisconnect
            | Self::RolePositionUpdate
            | Self::InviteCreate
            | Self::InviteUpdate
            | Self::InviteDelete
            | Self::ApplicationCommandPermissionUpdate
            | Self::CreatorMonetizationRequestCreated
            | Self::CreatorMonetizationTermsAccepted
            | Self::OnboardingPromptCreate
            | Self::OnboardingPromptUpdate
            | Self::OnboardingPromptDelete
            | Self::OnboardingCreate
            | Self::OnboardingUpdate
            | Self::GuildHomeFeatureItem
            | Self::GuildHomeRemoveItem
            | Self::HarmfulLinksBlockedMessage
            | Self::HomeSettingsCreate
            | Self::HomeSettingsUpdate
            | Self::VoiceChannelStatusCreate
            | Self::VoiceChannelStatusDelete
            | Self::GuildScheduledEventExceptionCreate
            | Self::GuildScheduledEventExceptionUpdate
            | Self::GuildScheduledEventExceptionDelete
            | Self::GuildProfileUpdate
            | Self::Unknown(_) => Target::Other(id),
        }
    }
}

macro_rules! targets {
    ($($module:ident::$entry:ident),*) => {$(
        impl $entry {
            /// What the entry is about, by its action:
            /// [`target_id`](Self::target_id) as the kind of ID it is. `None`
            /// for an entry without a target, such as an invite, a prune or
            /// members moved to another voice channel.
            ///
            /// # Examples
            ///
            /// ```
            /// use rda_model::audit_log::AuditLogTarget;
            #[doc = concat!("use rda_model::", stringify!($module), "::", stringify!($entry), ";")]
            ///
            #[doc = concat!("fn about(entry: &", stringify!($entry), ") -> String {")]
            ///     match entry.target() {
            ///         Some(AuditLogTarget::User(user)) => user.mention().to_string(),
            ///         Some(AuditLogTarget::Channel(channel)) => channel.mention().to_string(),
            ///         Some(AuditLogTarget::Role(role)) => role.mention().to_string(),
            ///         _ => "something else".to_owned(),
            ///     }
            /// }
            /// # let _ = about;
            /// ```
            pub fn target(&self) -> Option<AuditLogTarget> {
                let id = self.target_id?;
                Some(match self.action_type {
                    Some(action) => action.target(id),
                    None => AuditLogTarget::Other(id),
                })
            }
        }
    )*};
}

targets!(audit_log::AuditLogEntry, gateway::GuildAuditLogEntryCreate);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_has_the_type_of_its_action() {
        let target = |action: u32| {
            let json = format!(
                r#"{{"id": "1", "action_type": {action}, "target_id": "5", "user_id": "6"}}"#
            );
            let entry: AuditLogEntry = serde_json::from_str(&json).unwrap();
            entry.target().unwrap()
        };
        let id = GenericId::new(5).unwrap();
        assert_eq!(target(1), AuditLogTarget::Guild(id.cast()));
        assert_eq!(target(13), AuditLogTarget::Channel(id.cast()));
        assert_eq!(target(22), AuditLogTarget::User(id.cast()));
        assert_eq!(target(32), AuditLogTarget::Role(id.cast()));
        assert_eq!(target(72), AuditLogTarget::User(id.cast()));
        assert_eq!(target(73), AuditLogTarget::Channel(id.cast()));
        assert_eq!(target(121), AuditLogTarget::Other(id));
        assert_eq!(target(9999), AuditLogTarget::Other(id));
        let none = r#"{"id": "1", "action_type": 21, "target_id": null, "user_id": "6"}"#;
        let entry: AuditLogEntry = serde_json::from_str(none).unwrap();
        assert_eq!(entry.target(), None);
    }

    /// The names Discord gives the actions say it as well.
    #[test]
    fn the_kind_of_a_change_follows_the_name() {
        for value in 0..400 {
            let action = AuditLogActionType::from_value(value);
            let name = format!("{action:?}");
            let expected = if matches!(action, AuditLogActionType::Unknown(_)) {
                None
            } else if name.ends_with("Create") || name.ends_with("Created") {
                Some(AuditLogChangeKind::Create)
            } else if name.ends_with("Update") {
                Some(AuditLogChangeKind::Update)
            } else if name.ends_with("Delete") {
                Some(AuditLogChangeKind::Delete)
            } else {
                None
            };
            assert_eq!(action.change_kind(), expected, "{name}");
        }
    }
}
