//! Auto moderation: auto moderation rules, their triggers and actions.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::automod::*;

use crate::id::{AutoModerationRuleId, ChannelId, GuildId, RoleId, UserId};

/// What every rule has, whatever it checks for. An `Option` is `None` only for
/// a rule of a kind this version of RDA does not know whose raw object does
/// not carry the field.
///
/// # Examples
///
/// ```
/// use rda_model::automod::AutoModerationRule;
/// use rda_model::id::AutoModerationRuleId;
///
/// /// The ID of the rule called `name`.
/// fn find(rules: &[AutoModerationRule], name: &str) -> Option<AutoModerationRuleId> {
///     rules.iter().find(|rule| rule.name() == Some(name))?.id()
/// }
/// # assert_eq!(find(&[], "Links"), None);
/// ```
impl AutoModerationRule {
    /// The ID of the rule.
    pub fn id(&self) -> Option<AutoModerationRuleId> {
        match self {
            Self::DefaultKeywordList(rule) => Some(rule.id.cast()),
            Self::Keyword(rule) => Some(rule.id.cast()),
            Self::MlSpam(rule) => Some(rule.id.cast()),
            Self::MentionSpam(rule) => Some(rule.id.cast()),
            Self::UserProfile(rule) => Some(rule.id.cast()),
            Self::Unknown { raw, .. } => raw.get("id")?.to_typed().ok(),
        }
    }

    /// The guild the rule belongs to.
    pub fn guild_id(&self) -> Option<GuildId> {
        match self {
            Self::DefaultKeywordList(rule) => Some(rule.guild_id),
            Self::Keyword(rule) => Some(rule.guild_id),
            Self::MlSpam(rule) => Some(rule.guild_id),
            Self::MentionSpam(rule) => Some(rule.guild_id),
            Self::UserProfile(rule) => Some(rule.guild_id),
            Self::Unknown { raw, .. } => raw.get("guild_id")?.to_typed().ok(),
        }
    }

    /// The name of the rule.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::DefaultKeywordList(rule) => Some(&rule.name),
            Self::Keyword(rule) => Some(&rule.name),
            Self::MlSpam(rule) => Some(&rule.name),
            Self::MentionSpam(rule) => Some(&rule.name),
            Self::UserProfile(rule) => Some(&rule.name),
            Self::Unknown { raw, .. } => raw.get("name")?.as_str(),
        }
    }

    /// Who first created the rule.
    pub fn creator_id(&self) -> Option<UserId> {
        match self {
            Self::DefaultKeywordList(rule) => Some(rule.creator_id),
            Self::Keyword(rule) => Some(rule.creator_id),
            Self::MlSpam(rule) => Some(rule.creator_id),
            Self::MentionSpam(rule) => Some(rule.creator_id),
            Self::UserProfile(rule) => Some(rule.creator_id),
            Self::Unknown { raw, .. } => raw.get("creator_id")?.to_typed().ok(),
        }
    }

    /// Whether the rule is turned on.
    pub fn enabled(&self) -> Option<bool> {
        match self {
            Self::DefaultKeywordList(rule) => Some(rule.enabled),
            Self::Keyword(rule) => Some(rule.enabled),
            Self::MlSpam(rule) => Some(rule.enabled),
            Self::MentionSpam(rule) => Some(rule.enabled),
            Self::UserProfile(rule) => Some(rule.enabled),
            Self::Unknown { raw, .. } => raw.get("enabled")?.to_typed().ok(),
        }
    }

    /// When the rule is checked.
    pub fn event_type(&self) -> Option<AutomodEventType> {
        match self {
            Self::DefaultKeywordList(rule) => Some(rule.event_type),
            Self::Keyword(rule) => Some(rule.event_type),
            Self::MlSpam(rule) => Some(rule.event_type),
            Self::MentionSpam(rule) => Some(rule.event_type),
            Self::UserProfile(rule) => Some(rule.event_type),
            Self::Unknown { raw, .. } => raw.get("event_type")?.to_typed().ok(),
        }
    }

    /// What the rule checks for.
    pub fn trigger_type(&self) -> Option<AutomodTriggerType> {
        match self {
            Self::DefaultKeywordList(rule) => Some(rule.trigger_type),
            Self::Keyword(rule) => Some(rule.trigger_type),
            Self::MlSpam(rule) => Some(rule.trigger_type),
            Self::MentionSpam(rule) => Some(rule.trigger_type),
            Self::UserProfile(rule) => Some(rule.trigger_type),
            Self::Unknown { raw, .. } => raw.get("trigger_type")?.to_typed().ok(),
        }
    }

    /// What happens when the rule triggers; empty for a rule of an unknown
    /// kind, whose raw object has them.
    pub fn actions(&self) -> &[AutoModerationAction] {
        match self {
            Self::DefaultKeywordList(rule) => &rule.actions,
            Self::Keyword(rule) => &rule.actions,
            Self::MlSpam(rule) => &rule.actions,
            Self::MentionSpam(rule) => &rule.actions,
            Self::UserProfile(rule) => &rule.actions,
            Self::Unknown { .. } => &[],
        }
    }

    /// The roles whose members the rule ignores; empty for a rule of an unknown
    /// kind, whose raw object has them.
    pub fn exempt_roles(&self) -> &[RoleId] {
        match self {
            Self::DefaultKeywordList(rule) => &rule.exempt_roles,
            Self::Keyword(rule) => &rule.exempt_roles,
            Self::MlSpam(rule) => &rule.exempt_roles,
            Self::MentionSpam(rule) => &rule.exempt_roles,
            Self::UserProfile(rule) => &rule.exempt_roles,
            Self::Unknown { .. } => &[],
        }
    }

    /// The channels the rule ignores; empty for a rule of an unknown kind,
    /// whose raw object has them.
    pub fn exempt_channels(&self) -> &[ChannelId] {
        match self {
            Self::DefaultKeywordList(rule) => &rule.exempt_channels,
            Self::Keyword(rule) => &rule.exempt_channels,
            Self::MlSpam(rule) => &rule.exempt_channels,
            Self::MentionSpam(rule) => &rule.exempt_channels,
            Self::UserProfile(rule) => &rule.exempt_channels,
            Self::Unknown { .. } => &[],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_of_rule_tells_what_all_have() {
        for kind in [1, 6, 99] {
            let json = format!(
                r#"{{"id": "7", "guild_id": "8", "name": "Links", "creator_id": "9", "event_type": 1,
                "trigger_type": {kind}, "trigger_metadata": {{"keyword_filter": [],
                "regex_patterns": [], "allow_list": []}}, "actions": [], "enabled": true,
                "exempt_roles": ["5"], "exempt_channels": []}}"#
            );
            let rule: AutoModerationRule = serde_json::from_str(&json).unwrap();
            assert_eq!(rule.id().map(|id| id.get()), Some(7), "{kind}");
            assert_eq!(rule.guild_id().map(|id| id.get()), Some(8));
            assert_eq!(rule.name(), Some("Links"));
            assert_eq!(rule.enabled(), Some(true));
            assert_eq!(
                rule.trigger_type(),
                Some(AutomodTriggerType::from_value(kind))
            );
            assert_eq!(rule.exempt_roles().len(), usize::from(kind != 99));
        }
    }
}
