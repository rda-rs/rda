//! Auto moderation rule builders from [`GuildIdExt`](super::GuildIdExt):
//! creating, editing and deleting a guild's rules.

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    AutoModerationActionRequest, BlockMessageAction, BlockMessageActionMetadata,
    CreateAutoModerationRuleRequest, DefaultKeywordListTriggerMetadata,
    DefaultKeywordListUpsertRequest, DefaultKeywordListUpsertRequestPartial, FlagToChannelAction,
    FlagToChannelActionMetadata, KeywordTriggerMetadata, KeywordUpsertRequest,
    KeywordUpsertRequestPartial, MentionSpamTriggerMetadata, MentionSpamUpsertRequest,
    MentionSpamUpsertRequestPartial, MlSpamUpsertRequest, MlSpamUpsertRequestPartial,
    QuarantineUserAction, UpdateAutoModerationRuleRequest, UserCommunicationDisabledAction,
    UserCommunicationDisabledActionMetadata, UserProfileMetadata, UserProfileUpsertRequest,
    UserProfileUpsertRequestPartial,
};
use rda_http::client::Http;
use rda_model::automod::{
    AutoModerationRule, AutomodActionType, AutomodEventType, AutomodKeywordPresetType,
    AutomodTriggerType,
};
use rda_model::id::{AutoModerationRuleId, ChannelId, GuildId, RoleId};
use rda_model::limits;
use rda_model::permissions::Permissions;
use rda_model::str::Str;

use super::{Gate, whole_seconds};
use crate::error::{Error, Result};

// discord: discord-api-spec openapi.json, `KeywordUpsertRequest` and the
// other rule bodies: `name` up to 100 characters, 1 to 5 `actions`;
// developers/resources/auto-moderation.mdx, "Auto Moderation Rule
// Structure" (at most 20 exempt roles and 50 exempt channels), "Trigger
// Metadata Field Limits" and "Action Metadata".
const NAME_MAX: usize = limits::AUTOMOD_RULE_NAME;
const ACTIONS_MAX: usize = limits::AUTOMOD_ACTIONS;
const EXEMPT_ROLES_MAX: usize = limits::AUTOMOD_EXEMPT_ROLES;
const EXEMPT_CHANNELS_MAX: usize = limits::AUTOMOD_EXEMPT_CHANNELS;
const KEYWORDS_MAX: usize = limits::AUTOMOD_KEYWORDS;
const KEYWORD_CHARS_MAX: usize = limits::AUTOMOD_KEYWORD;
const REGEX_MAX: usize = limits::AUTOMOD_REGEX_PATTERNS;
const REGEX_CHARS_MAX: usize = limits::AUTOMOD_REGEX_PATTERN;
const KEYWORD_ALLOW_MAX: usize = 100;
const PRESET_ALLOW_MAX: usize = 1000;
const MENTION_LIMIT_MAX: u8 = 50;
const CUSTOM_MESSAGE_MAX: usize = limits::AUTOMOD_CUSTOM_MESSAGE;
const TIMEOUT_MAX: Duration = Duration::from_secs(2_419_200);

/// What an auto moderation rule looks for, with the settings of that kind
/// of rule. A guild can have up to 6 keyword rules and one rule of each
/// other kind.
///
/// Most rules check messages as members send or edit them; a
/// [member profile](Self::member_profile) rule checks members' profiles
/// instead, when they join or edit them.
///
/// # Examples
///
/// ```
/// use rda::ext::AutoModTrigger;
/// use rda::model::automod::AutomodKeywordPresetType;
///
/// let invites = AutoModTrigger::keywords(["discord.gg/*"]).allow(["discord.gg/rda"]);
/// let slurs = AutoModTrigger::presets([AutomodKeywordPresetType::Slurs]);
/// let mentions = AutoModTrigger::mention_spam(10).raid_protection(true);
/// let profiles = AutoModTrigger::member_profile(["*discord.gg*"]);
/// # let _ = (invites, slurs, mentions, profiles);
/// ```
// discord: developers/resources/auto-moderation.mdx, "Trigger Types" and
// "Trigger Metadata".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutoModTrigger {
    kind: AutomodTriggerType,
    keywords: Vec<String>,
    regex: Vec<String>,
    allow: Vec<String>,
    presets: Vec<AutomodKeywordPresetType>,
    mention_limit: u8,
    raid_protection: Option<bool>,
}

impl AutoModTrigger {
    fn of(kind: AutomodTriggerType) -> Self {
        Self {
            kind,
            keywords: Vec::new(),
            regex: Vec::new(),
            allow: Vec::new(),
            presets: Vec::new(),
            mention_limit: 0,
            raid_protection: None,
        }
    }

    /// A keyword rule: messages containing one of `keywords` (at most
    /// 1000, each up to 60 characters). Keywords match whole words, case
    /// insensitive; a `*` at the start or end matches the rest of a word
    /// (`cat*`, `*cat`), on both sides anywhere in one (`*cat*`). Add
    /// [`regex`](Self::regex) patterns and [`allow`](Self::allow)ed words
    /// as needed; `keywords([])` with patterns is a regex-only rule.
    pub fn keywords(keywords: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let mut trigger = Self::of(AutomodTriggerType::Keyword);
        trigger.keywords = keywords.into_iter().map(Into::into).collect();
        trigger
    }

    /// A rule against member profiles containing one of `keywords` (at
    /// most 1000, each up to 60 characters), matched like
    /// [`keywords`](Self::keywords). It is checked when a member joins or
    /// edits their profile, not on messages. Add [`regex`](Self::regex)
    /// patterns and [`allow`](Self::allow)ed words (at most 100) as
    /// needed. A guild can have one such rule.
    ///
    /// Its usual action is
    /// [`block_interactions`](AutoModAction::block_interactions), which
    /// keeps the member from talking until the profile is fixed, often
    /// with an [`alert`](AutoModAction::alert); it cannot
    /// [time members out](AutoModAction::timeout).
    // discord: developers/resources/auto-moderation.mdx, "Trigger Types"
    // (MEMBER_PROFILE = 6, one per guild), "Trigger Metadata Field
    // Limits" and "Event Types" (MEMBER_UPDATE = 2).
    pub fn member_profile(keywords: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let mut trigger = Self::of(AutomodTriggerType::UserProfile);
        trigger.keywords = keywords.into_iter().map(Into::into).collect();
        trigger
    }

    /// A rule against messages Discord considers generic spam. It has no
    /// settings.
    pub fn spam() -> Self {
        Self::of(AutomodTriggerType::MlSpam)
    }

    /// A rule against the words of Discord's own word lists, such as
    /// [`Profanity`](AutomodKeywordPresetType::Profanity). Exclude words
    /// with [`allow`](Self::allow).
    pub fn presets(presets: impl IntoIterator<Item = AutomodKeywordPresetType>) -> Self {
        let mut trigger = Self::of(AutomodTriggerType::DefaultKeywordList);
        for preset in presets {
            if !trigger.presets.contains(&preset) {
                trigger.presets.push(preset);
            }
        }
        trigger
    }

    /// A rule against messages with more than `limit` distinct user and
    /// role mentions (at most 50).
    pub fn mention_spam(limit: u8) -> Self {
        let mut trigger = Self::of(AutomodTriggerType::MentionSpam);
        trigger.mention_limit = limit;
        trigger
    }

    /// Adds regular expressions (at most 10, each up to 260 characters,
    /// in Rust regex syntax) to a [keyword](Self::keywords) or
    /// [member profile](Self::member_profile) rule. Other kinds of rules
    /// have no patterns; awaiting one with patterns fails.
    ///
    /// Awaiting the builder checks the number of patterns and the length
    /// of each before anything is sent, but not their syntax: Discord
    /// compiles the patterns and refuses the rule with an HTTP error if
    /// one does not compile. Test a pattern against Rust's `regex` crate
    /// syntax first to avoid that round trip.
    pub fn regex(mut self, patterns: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.regex.extend(patterns.into_iter().map(Into::into));
        self
    }

    /// Adds words and phrases that never trigger the rule, written like
    /// keywords (each up to 60 characters): at most 100 for a
    /// [keyword](Self::keywords) or [member profile](Self::member_profile)
    /// rule, 1000 for a [preset](Self::presets) rule. Other kinds of rules have no allow list; awaiting one with
    /// allowed words fails.
    pub fn allow(mut self, words: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.allow.extend(words.into_iter().map(Into::into));
        self
    }

    /// Whether a [mention spam](Self::mention_spam) rule also detects
    /// mention raids by itself. Awaiting another kind of rule with it
    /// fails.
    pub fn raid_protection(mut self, enabled: bool) -> Self {
        self.raid_protection = Some(enabled);
        self
    }

    /// The kind of rule.
    pub fn kind(&self) -> AutomodTriggerType {
        self.kind
    }

    /// Fails with a user error for a setting outside its limits or one
    /// this kind of rule does not have.
    fn check(&self) -> Result {
        let keyword = matches!(
            self.kind,
            AutomodTriggerType::Keyword | AutomodTriggerType::UserProfile
        );
        let preset = self.kind == AutomodTriggerType::DefaultKeywordList;
        let mention = self.kind == AutomodTriggerType::MentionSpam;
        if !self.regex.is_empty() && !keyword {
            return Err(Error::user(
                "Only keyword and member profile auto moderation rules have regex patterns.",
            ));
        }
        if !self.allow.is_empty() && !keyword && !preset {
            return Err(Error::user(
                "Only keyword, member profile and preset auto moderation rules have an allow \
                 list.",
            ));
        }
        if self.raid_protection.is_some() && !mention {
            return Err(Error::user(
                "Only mention spam auto moderation rules have raid protection.",
            ));
        }
        check_list(&self.keywords, KEYWORDS_MAX, KEYWORD_CHARS_MAX, "keywords")?;
        check_list(&self.regex, REGEX_MAX, REGEX_CHARS_MAX, "regex patterns")?;
        let allow_max = if preset {
            PRESET_ALLOW_MAX
        } else {
            KEYWORD_ALLOW_MAX
        };
        check_list(&self.allow, allow_max, KEYWORD_CHARS_MAX, "allowed words")?;
        if mention && self.mention_limit > MENTION_LIMIT_MAX {
            return Err(Error::user(
                "A mention spam rule allows at most 50 mentions per message.",
            ));
        }
        Ok(())
    }

    fn strings(list: &[String]) -> Vec<Str> {
        list.iter().map(|text| Str::from(text.as_str())).collect()
    }

    fn keyword_metadata(&self) -> KeywordTriggerMetadata {
        let mut metadata =
            KeywordTriggerMetadata::new().keyword_filter(Self::strings(&self.keywords));
        if !self.regex.is_empty() {
            metadata = metadata.regex_patterns(Self::strings(&self.regex));
        }
        if !self.allow.is_empty() {
            metadata = metadata.allow_list(Self::strings(&self.allow));
        }
        metadata
    }

    fn profile_metadata(&self) -> UserProfileMetadata {
        let mut metadata = UserProfileMetadata::new().keyword_filter(Self::strings(&self.keywords));
        if !self.regex.is_empty() {
            metadata = metadata.regex_patterns(Self::strings(&self.regex));
        }
        if !self.allow.is_empty() {
            metadata = metadata.allow_list(Self::strings(&self.allow));
        }
        metadata
    }

    fn preset_metadata(&self) -> DefaultKeywordListTriggerMetadata {
        let mut metadata = DefaultKeywordListTriggerMetadata::new().presets(self.presets.clone());
        if !self.allow.is_empty() {
            metadata = metadata.allow_list(Self::strings(&self.allow));
        }
        metadata
    }

    fn mention_metadata(&self) -> MentionSpamTriggerMetadata {
        let mut metadata =
            MentionSpamTriggerMetadata::new().mention_total_limit(self.mention_limit.into());
        if let Some(enabled) = self.raid_protection {
            metadata = metadata.mention_raid_protection_enabled(enabled);
        }
        metadata
    }
}

/// Fails with a user error for more than `max` entries or an entry that is
/// empty or longer than `chars` characters.
fn check_list(list: &[String], max: usize, chars: usize, what: &str) -> Result {
    if list.len() > max {
        return Err(Error::user(format!(
            "An auto moderation rule takes at most {max} {what}."
        )));
    }
    if list
        .iter()
        .any(|entry| entry.is_empty() || entry.chars().count() > chars)
    {
        return Err(Error::user(format!(
            "Each of an auto moderation rule's {what} has 1 to {chars} characters."
        )));
    }
    Ok(())
}

/// What happens when an auto moderation rule triggers.
// discord: developers/resources/auto-moderation.mdx, "Action Types" and
// "Action Metadata".
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AutoModAction {
    /// Blocks the message, showing the author `custom_message` (up to 150
    /// characters) if set.
    BlockMessage {
        /// The explanation shown to the author.
        custom_message: Option<String>,
    },
    /// Posts the offending content to a channel, for moderators.
    Alert(ChannelId),
    /// Times the author out for up to 28 days. Only keyword and mention
    /// spam rules can time out, and the bot needs Moderate Members.
    Timeout(Duration),
    /// Keeps the member from using text, voice or other interactions in
    /// the guild until a moderator steps in or the member fixes what
    /// triggered the rule; meant for
    /// [member profile](AutoModTrigger::member_profile) rules.
    BlockInteractions,
}

impl AutoModAction {
    /// Blocks the message.
    pub fn block() -> Self {
        Self::BlockMessage {
            custom_message: None,
        }
    }

    /// Blocks the message and tells the author why (up to 150
    /// characters).
    pub fn block_with(custom_message: impl Into<String>) -> Self {
        Self::BlockMessage {
            custom_message: Some(custom_message.into()),
        }
    }

    /// Posts the offending content to `channel`.
    pub fn alert(channel: ChannelId) -> Self {
        Self::Alert(channel)
    }

    /// Times the author out for `duration` (whole seconds, up to 28
    /// days).
    pub fn timeout(duration: Duration) -> Self {
        Self::Timeout(duration)
    }

    /// Keeps the member from using text, voice or other interactions, the
    /// usual action of a [member profile](AutoModTrigger::member_profile)
    /// rule.
    // discord: developers/resources/auto-moderation.mdx, "Action Types"
    // (BLOCK_MEMBER_INTERACTION = 4, no metadata).
    pub fn block_interactions() -> Self {
        Self::BlockInteractions
    }

    fn request(&self) -> Result<AutoModerationActionRequest> {
        Ok(match self {
            Self::BlockMessage { custom_message } => {
                let mut metadata = BlockMessageActionMetadata::new();
                if let Some(message) = custom_message {
                    if message.chars().count() > CUSTOM_MESSAGE_MAX {
                        return Err(Error::user(
                            "An auto moderation block message has at most 150 characters.",
                        ));
                    }
                    metadata = metadata.custom_message(message.as_str());
                }
                BlockMessageAction::new(AutomodActionType::BlockMessage)
                    .metadata(metadata)
                    .into()
            }
            Self::Alert(channel) => FlagToChannelAction::new(
                FlagToChannelActionMetadata::new(*channel),
                AutomodActionType::FlagToChannel,
            )
            .into(),
            Self::Timeout(duration) => {
                if duration.is_zero() || *duration > TIMEOUT_MAX {
                    return Err(Error::user(
                        "An auto moderation timeout lasts from 1 second to 28 days.",
                    ));
                }
                let seconds = whole_seconds(*duration);
                UserCommunicationDisabledAction::new(
                    UserCommunicationDisabledActionMetadata::new().duration_seconds(seconds),
                    AutomodActionType::UserCommunicationDisabled,
                )
                .into()
            }
            Self::BlockInteractions => {
                QuarantineUserAction::new(AutomodActionType::QuarantineUser).into()
            }
        })
    }
}

/// The settings shared by [`CreateAutoModRule`] and [`EditAutoModRule`].
#[derive(Clone, Debug, Default)]
struct Settings {
    actions: Option<Vec<AutoModAction>>,
    enabled: Option<bool>,
    exempt_roles: Option<Vec<RoleId>>,
    exempt_channels: Option<Vec<ChannelId>>,
}

/// The checked parts of [`Settings`], ready for a request body.
struct Checked {
    actions: Option<Vec<AutoModerationActionRequest>>,
    enabled: Option<bool>,
    exempt_roles: Option<Vec<RoleId>>,
    exempt_channels: Option<Vec<ChannelId>>,
}

impl Settings {
    /// Checks the settings for a rule of `kind` (`None` when unknown) and
    /// returns the permissions its actions need besides Manage Guild.
    fn check(self, kind: Option<AutomodTriggerType>) -> Result<(Checked, Permissions)> {
        let mut extra = Permissions::empty();
        let actions = match self.actions {
            Some(actions) => {
                if actions.is_empty() || actions.len() > ACTIONS_MAX {
                    return Err(Error::user("An auto moderation rule has 1 to 5 actions."));
                }
                if actions
                    .iter()
                    .any(|action| matches!(action, AutoModAction::Timeout(_)))
                {
                    // discord: developers/resources/auto-moderation.mdx,
                    // "Action Types": TIMEOUT only on KEYWORD and
                    // MENTION_SPAM rules, with MODERATE_MEMBERS.
                    if kind.is_some_and(|kind| {
                        kind != AutomodTriggerType::Keyword
                            && kind != AutomodTriggerType::MentionSpam
                    }) {
                        return Err(Error::user(
                            "Only keyword and mention spam auto moderation rules can time \
                             members out; member profile, spam and preset rules cannot.",
                        ));
                    }
                    extra |= Permissions::MODERATE_MEMBERS;
                }
                Some(
                    actions
                        .iter()
                        .map(AutoModAction::request)
                        .collect::<Result<Vec<_>>>()?,
                )
            }
            None => None,
        };
        let exempt_roles = self.exempt_roles.map(dedup);
        if exempt_roles
            .as_ref()
            .is_some_and(|roles| roles.len() > EXEMPT_ROLES_MAX)
        {
            return Err(Error::user(
                "An auto moderation rule exempts at most 20 roles.",
            ));
        }
        let exempt_channels = self.exempt_channels.map(dedup);
        if exempt_channels
            .as_ref()
            .is_some_and(|channels| channels.len() > EXEMPT_CHANNELS_MAX)
        {
            return Err(Error::user(
                "An auto moderation rule exempts at most 50 channels.",
            ));
        }
        Ok((
            Checked {
                actions,
                enabled: self.enabled,
                exempt_roles,
                exempt_channels,
            },
            extra,
        ))
    }
}

/// `list` without repeats, in the order first given.
fn dedup<T: PartialEq>(list: Vec<T>) -> Vec<T> {
    let mut unique = Vec::with_capacity(list.len());
    for item in list {
        if !unique.contains(&item) {
            unique.push(item);
        }
    }
    unique
}

/// Fails with a user error for a rule name that is empty or longer than
/// 100 characters.
fn check_name(name: &str) -> Result {
    if name.is_empty() || name.chars().count() > NAME_MAX {
        return Err(Error::user(
            "An auto moderation rule name has 1 to 100 characters.",
        ));
    }
    Ok(())
}

/// Applies the [`Checked`] settings to a generated rule body.
macro_rules! apply {
    ($body:expr, $checked:expr) => {{
        let mut body = $body;
        let checked = $checked;
        if let Some(actions) = checked.actions {
            body = body.actions(actions);
        }
        if let Some(enabled) = checked.enabled {
            body = body.enabled(enabled);
        }
        if let Some(roles) = checked.exempt_roles {
            body = body.exempt_roles(roles);
        }
        if let Some(channels) = checked.exempt_channels {
            body = body.exempt_channels(channels);
        }
        body
    }};
}

/// A new auto moderation rule, from
/// [`GuildIdExt::create_automod_rule`](super::GuildIdExt::create_automod_rule);
/// await it for the rule. A new rule is disabled unless
/// [`enabled`](Self::enabled) turns it on.
#[must_use = "no rule is created until it is awaited"]
pub struct CreateAutoModRule {
    http: Http,
    gate: Gate,
    guild: GuildId,
    name: String,
    trigger: AutoModTrigger,
    settings: Settings,
    reason: Option<String>,
}

impl CreateAutoModRule {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        guild: GuildId,
        name: String,
        trigger: AutoModTrigger,
    ) -> Self {
        Self {
            http,
            gate,
            guild,
            name,
            trigger,
            settings: Settings::default(),
            reason: None,
        }
    }

    /// Adds an action taken when the rule triggers; a rule has 1 to 5.
    pub fn action(mut self, action: AutoModAction) -> Self {
        self.settings
            .actions
            .get_or_insert_with(Vec::new)
            .push(action);
        self
    }

    /// Whether the rule is active. Discord creates rules disabled unless
    /// this is `true`.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.settings.enabled = Some(enabled);
        self
    }

    /// Members with one of `roles` (at most 20) are not checked.
    pub fn exempt_roles(mut self, roles: impl IntoIterator<Item = RoleId>) -> Self {
        self.settings.exempt_roles = Some(roles.into_iter().collect());
        self
    }

    /// Messages in `channels` (at most 50) are not checked.
    pub fn exempt_channels(mut self, channels: impl IntoIterator<Item = ChannelId>) -> Self {
        self.settings.exempt_channels = Some(channels.into_iter().collect());
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for CreateAutoModRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateAutoModRule")
            .field("guild", &self.guild)
            .field("name", &self.name)
            .field("trigger", &self.trigger)
            .field("settings", &self.settings)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateAutoModRule {
    type Output = Result<AutoModerationRule>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Creates the rule.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name outside 1 to 100
    /// characters, no action or more than 5, a trigger or action setting
    /// outside its limits or one its kind of rule does not have, a
    /// timeout on a member profile, spam or preset rule, or more than 20 exempt roles or
    /// 50 exempt channels; a `MissingPermissions` user error when the
    /// preflight knows the bot lacks Manage Guild (and Moderate Members
    /// for a timeout); otherwise when Discord rejects it, for example
    /// when the guild already has as many rules of this kind as it can.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            check_name(&self.name)?;
            if self.settings.actions.is_none() {
                return Err(Error::user(
                    "An auto moderation rule needs at least one action; add it with `action`.",
                ));
            }
            let trigger = self.trigger;
            trigger.check()?;
            let (checked, extra) = self.settings.check(Some(trigger.kind))?;
            // discord: developers/resources/auto-moderation.mdx, "Auto
            // Moderation Permission Requirements" (MANAGE_GUILD).
            self.gate
                .guild(self.guild, Permissions::MANAGE_GUILD | extra)?;
            // discord: developers/resources/auto-moderation.mdx, "Event
            // Types": member profiles are checked on MEMBER_UPDATE (2),
            // everything else on MESSAGE_SEND (1).
            let event = if trigger.kind == AutomodTriggerType::UserProfile {
                AutomodEventType::GuildMemberJoinOrUpdate
            } else {
                AutomodEventType::MessageSend
            };
            let name = self.name;
            let body: CreateAutoModerationRuleRequest = match trigger.kind {
                AutomodTriggerType::Keyword => apply!(
                    KeywordUpsertRequest::new(event, name, trigger.kind)
                        .trigger_metadata(trigger.keyword_metadata()),
                    checked
                )
                .into(),
                AutomodTriggerType::DefaultKeywordList => apply!(
                    DefaultKeywordListUpsertRequest::new(
                        event,
                        name,
                        trigger.preset_metadata(),
                        trigger.kind
                    ),
                    checked
                )
                .into(),
                AutomodTriggerType::MentionSpam => apply!(
                    MentionSpamUpsertRequest::new(event, name, trigger.kind)
                        .trigger_metadata(trigger.mention_metadata()),
                    checked
                )
                .into(),
                AutomodTriggerType::UserProfile => apply!(
                    UserProfileUpsertRequest::new(
                        event,
                        name,
                        trigger.profile_metadata(),
                        trigger.kind
                    ),
                    checked
                )
                .into(),
                _ => apply!(MlSpamUpsertRequest::new(event, name, trigger.kind), checked).into(),
            };
            let mut request = self
                .http
                .api()
                .create_auto_moderation_rule(self.guild, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A change to an auto moderation rule, from
/// [`GuildIdExt::edit_automod_rule`](super::GuildIdExt::edit_automod_rule);
/// await it for the rule as it is afterwards. Only what is set changes.
#[must_use = "nothing changes until it is awaited"]
pub struct EditAutoModRule {
    http: Http,
    gate: Gate,
    guild: GuildId,
    rule: AutoModerationRuleId,
    name: Option<String>,
    trigger: Option<AutoModTrigger>,
    settings: Settings,
    reason: Option<String>,
}

impl EditAutoModRule {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, rule: AutoModerationRuleId) -> Self {
        Self {
            http,
            gate,
            guild,
            rule,
            name: None,
            trigger: None,
            settings: Settings::default(),
            reason: None,
        }
    }

    /// Renames the rule (1 to 100 characters).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Replaces the trigger's settings (keywords, patterns, allowed words,
    /// presets or mention limit). The kind of rule cannot change:
    /// `trigger` must be of the rule's kind, or Discord rejects the edit.
    /// Rules without settings ([`spam`](AutoModTrigger::spam)) need no
    /// call.
    pub fn trigger(mut self, trigger: AutoModTrigger) -> Self {
        self.trigger = Some(trigger);
        self
    }

    /// Replaces the rule's actions with `actions` (1 to 5).
    pub fn actions(mut self, actions: impl IntoIterator<Item = AutoModAction>) -> Self {
        self.settings.actions = Some(actions.into_iter().collect());
        self
    }

    /// Turns the rule on or off.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.settings.enabled = Some(enabled);
        self
    }

    /// Replaces the exempt roles (at most 20); an empty list removes them.
    pub fn exempt_roles(mut self, roles: impl IntoIterator<Item = RoleId>) -> Self {
        self.settings.exempt_roles = Some(roles.into_iter().collect());
        self
    }

    /// Replaces the exempt channels (at most 50); an empty list removes
    /// them.
    pub fn exempt_channels(mut self, channels: impl IntoIterator<Item = ChannelId>) -> Self {
        self.settings.exempt_channels = Some(channels.into_iter().collect());
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditAutoModRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditAutoModRule")
            .field("guild", &self.guild)
            .field("rule", &self.rule)
            .field("name", &self.name)
            .field("trigger", &self.trigger)
            .field("settings", &self.settings)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditAutoModRule {
    type Output = Result<AutoModerationRule>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for the same limits as
    /// [`CreateAutoModRule`] (a timeout is checked against the rule's kind
    /// only when [`trigger`](EditAutoModRule::trigger) is set); a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Guild (and Moderate Members for a timeout); otherwise
    /// when Discord rejects it, for example for an unknown rule.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            if let Some(name) = &self.name {
                check_name(name)?;
            }
            if let Some(trigger) = &self.trigger {
                trigger.check()?;
            }
            let kind = self.trigger.as_ref().map(AutoModTrigger::kind);
            let (checked, extra) = self.settings.check(kind)?;
            self.gate
                .guild(self.guild, Permissions::MANAGE_GUILD | extra)?;
            macro_rules! partial {
                ($body:expr) => {{
                    let mut body = apply!($body, checked);
                    if let Some(name) = self.name {
                        body = body.name(name);
                    }
                    body
                }};
            }
            // Each kind of rule has its own body; without a trigger any of
            // them carries the shared fields.
            let body: UpdateAutoModerationRuleRequest = match self.trigger {
                Some(trigger) if trigger.kind == AutomodTriggerType::DefaultKeywordList => {
                    partial!(
                        DefaultKeywordListUpsertRequestPartial::new()
                            .trigger_metadata(trigger.preset_metadata())
                    )
                    .into()
                }
                Some(trigger) if trigger.kind == AutomodTriggerType::MentionSpam => partial!(
                    MentionSpamUpsertRequestPartial::new()
                        .trigger_metadata(trigger.mention_metadata())
                )
                .into(),
                Some(trigger) if trigger.kind == AutomodTriggerType::UserProfile => partial!(
                    UserProfileUpsertRequestPartial::new()
                        .trigger_metadata(trigger.profile_metadata())
                )
                .into(),
                Some(trigger) if trigger.kind == AutomodTriggerType::MlSpam => {
                    partial!(MlSpamUpsertRequestPartial::new()).into()
                }
                Some(trigger) => partial!(
                    KeywordUpsertRequestPartial::new().trigger_metadata(trigger.keyword_metadata())
                )
                .into(),
                None => partial!(KeywordUpsertRequestPartial::new()).into(),
            };
            let mut request = self
                .http
                .api()
                .update_auto_moderation_rule(self.guild, self.rule, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// An auto moderation rule deletion, from
/// [`GuildIdExt::delete_automod_rule`](super::GuildIdExt::delete_automod_rule);
/// await it to delete.
#[must_use = "nothing is deleted until it is awaited"]
pub struct DeleteAutoModRule {
    http: Http,
    gate: Gate,
    guild: GuildId,
    rule: AutoModerationRuleId,
    reason: Option<String>,
}

impl DeleteAutoModRule {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, rule: AutoModerationRuleId) -> Self {
        Self {
            http,
            gate,
            guild,
            rule,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for DeleteAutoModRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteAutoModRule")
            .field("guild", &self.guild)
            .field("rule", &self.rule)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for DeleteAutoModRule {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Deletes the rule.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Guild; otherwise when Discord rejects it, for example
    /// for an unknown rule.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.gate.guild(self.guild, Permissions::MANAGE_GUILD)?;
            let mut request = self
                .http
                .api()
                .delete_auto_moderation_rule(self.guild, self.rule);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            request.await?;
            Ok(())
        })
    }
}
