//! Onboarding and welcome screen builders from
//! [`GuildIdExt`](super::GuildIdExt).

use std::fmt;
use std::future::IntoFuture;
use std::num::NonZeroU64;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    GuildWelcomeChannel, OnboardingPromptOptionRequest, UpdateGuildOnboardingRequest,
    UpdateOnboardingPromptRequest, WelcomeScreenPatchRequestPartial,
};
use rda_http::client::Http;
use rda_model::guild::{
    GuildOnboarding, GuildOnboardingMode, GuildWelcomeScreen, OnboardingPrompt,
    OnboardingPromptOption, OnboardingPromptType,
};
use rda_model::id::{
    ChannelId, EmojiId, GuildId, OnboardingPromptId, OnboardingPromptOptionId, RoleId,
};
use rda_model::limits;
use rda_model::permissions::Permissions;
use rda_model::utils::args::CustomEmoji;

use super::Gate;
use crate::error::{Error, Result};

// discord: discord-api-spec openapi.json, `UpdateGuildOnboardingRequest`
// (at most 15 prompts and 500 default channels),
// `UpdateOnboardingPromptRequest` (title 1-100 characters, 1 to 50
// options) and `OnboardingPromptOptionRequest` (title 1-50 characters,
// description up to 100, at most 50 channels and 50 roles).
const PROMPTS_MAX: usize = 15;
const DEFAULT_CHANNELS_MAX: usize = 500;
const PROMPT_TITLE_MAX: usize = 100;
const OPTIONS_MAX: usize = 50;
const OPTION_TITLE_MAX: usize = 50;
const OPTION_DESCRIPTION_MAX: usize = 100;
const OPTION_TARGETS_MAX: usize = 50;
// discord: developers/resources/guild.mdx, "Welcome Screen Structure" (up
// to 5 channels); discord-api-spec openapi.json,
// `WelcomeScreenPatchRequestPartial` (description up to 140 characters)
// and `GuildWelcomeChannel` (description 1-50 characters).
const WELCOME_CHANNELS_MAX: usize = limits::WELCOME_CHANNELS;
const WELCOME_DESCRIPTION_MAX: usize = limits::WELCOME_DESCRIPTION;
const WELCOME_CHANNEL_DESCRIPTION_MAX: usize = limits::WELCOME_CHANNEL_DESCRIPTION;

/// Fails with a user error when `text` is empty or longer than `max`
/// characters.
fn check_text(text: &str, max: usize, what: &str) -> Result {
    if text.is_empty() || text.chars().count() > max {
        return Err(Error::user(format!("{what} has 1 to {max} characters.")));
    }
    Ok(())
}

/// The emoji of a prompt option or welcome channel: a standard one by its
/// Unicode character, or a custom one.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ShownEmoji {
    Unicode(String),
    Custom {
        id: EmojiId,
        name: String,
        animated: bool,
    },
}

impl ShownEmoji {
    /// The emoji written as `text`: a custom one in its message form, else a
    /// standard emoji, taken as it is.
    fn written(text: String) -> Self {
        match CustomEmoji::parse(&text) {
            Some(emoji) => Self::Custom {
                id: emoji.id(),
                name: emoji.name().to_owned(),
                animated: emoji.animated(),
            },
            None => Self::Unicode(text),
        }
    }
}

/// An answer of an onboarding prompt, for
/// [`PromptDraft::option`]: choosing it adds the member to channels and
/// gives them roles.
///
/// Convert a fetched [`OnboardingPromptOption`] with `From` to keep it as
/// it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptOptionDraft {
    id: Option<OnboardingPromptOptionId>,
    title: String,
    description: Option<String>,
    channels: Vec<ChannelId>,
    roles: Vec<RoleId>,
    emoji: Option<ShownEmoji>,
}

impl PromptOptionDraft {
    /// An option labelled `title` (1 to 50 characters).
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            id: None,
            title: title.into(),
            description: None,
            channels: Vec::new(),
            roles: Vec::new(),
            emoji: None,
        }
    }

    /// A line of text under the title, up to 100 characters.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Channels (at most 50) a member who chooses the option is added to.
    pub fn channels(mut self, channels: impl IntoIterator<Item = ChannelId>) -> Self {
        self.channels.extend(channels);
        self
    }

    /// Roles (at most 50) a member who chooses the option gets.
    pub fn roles(mut self, roles: impl IntoIterator<Item = RoleId>) -> Self {
        self.roles.extend(roles);
        self
    }

    /// A standard emoji (such as `"🎮"`) shown with the option, or a custom
    /// one written as in a message (`<:name:id>`, `<a:name:id>`). Overrides
    /// an earlier [`custom_emoji`](Self::custom_emoji).
    pub fn emoji(mut self, emoji: impl Into<String>) -> Self {
        self.emoji = Some(ShownEmoji::written(emoji.into()));
        self
    }

    /// A custom emoji `id` named `name` shown with the option. Overrides
    /// an earlier [`emoji`](Self::emoji).
    pub fn custom_emoji(mut self, id: EmojiId, name: impl Into<String>, animated: bool) -> Self {
        self.emoji = Some(ShownEmoji::Custom {
            id,
            name: name.into(),
            animated,
        });
        self
    }

    fn request(self) -> Result<OnboardingPromptOptionRequest> {
        check_text(&self.title, OPTION_TITLE_MAX, "An onboarding option title")?;
        if let Some(description) = &self.description
            && description.chars().count() > OPTION_DESCRIPTION_MAX
        {
            return Err(Error::user(
                "An onboarding option description has at most 100 characters.",
            ));
        }
        if self.channels.len() > OPTION_TARGETS_MAX || self.roles.len() > OPTION_TARGETS_MAX {
            return Err(Error::user(
                "An onboarding option adds at most 50 channels and 50 roles.",
            ));
        }
        let mut option = OnboardingPromptOptionRequest::new(self.title)
            .channel_ids(dedup(self.channels))
            .role_ids(dedup(self.roles));
        if let Some(id) = self.id {
            option = option.id(id);
        }
        if let Some(description) = self.description {
            option = option.description(description);
        }
        // discord: developers/resources/guild.mdx, "Prompt Option
        // Structure": requests set the emoji through the emoji_* fields.
        match self.emoji {
            Some(ShownEmoji::Unicode(emoji)) => option = option.emoji_name(emoji),
            Some(ShownEmoji::Custom { id, name, animated }) => {
                option = option
                    .emoji_id(id)
                    .emoji_name(name)
                    .emoji_animated(animated);
            }
            None => {}
        }
        Ok(option)
    }
}

impl From<&OnboardingPromptOption> for PromptOptionDraft {
    fn from(option: &OnboardingPromptOption) -> Self {
        let emoji = option
            .emoji
            .as_ref()
            .and_then(|emoji| match (emoji.id, &emoji.name) {
                (Some(id), name) => Some(ShownEmoji::Custom {
                    id,
                    name: name.as_deref().unwrap_or_default().to_owned(),
                    animated: emoji.animated,
                }),
                (None, Some(name)) => Some(ShownEmoji::Unicode(name.to_string())),
                (None, None) => None,
            });
        Self {
            id: Some(option.id),
            title: option.title.to_string(),
            description: option.description.as_deref().map(str::to_owned),
            channels: option.channel_ids.clone(),
            roles: option.role_ids.clone(),
            emoji,
        }
    }
}

/// An onboarding prompt (a question), for
/// [`EditOnboarding::prompts`].
///
/// Convert a fetched [`OnboardingPrompt`] with `From` to keep it, or to
/// change it while keeping its ID.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptDraft {
    id: Option<OnboardingPromptId>,
    title: String,
    options: Vec<PromptOptionDraft>,
    kind: Option<OnboardingPromptType>,
    single_select: Option<bool>,
    required: Option<bool>,
    in_onboarding: Option<bool>,
}

impl PromptDraft {
    /// A new prompt asking `title` (1 to 100 characters). Add 1 to 50
    /// [options](Self::option).
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            id: None,
            title: title.into(),
            options: Vec::new(),
            kind: None,
            single_select: None,
            required: None,
            in_onboarding: None,
        }
    }

    /// Changes the question.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Adds an option.
    pub fn option(mut self, option: PromptOptionDraft) -> Self {
        self.options.push(option);
        self
    }

    /// Replaces the options.
    pub fn options(mut self, options: impl IntoIterator<Item = PromptOptionDraft>) -> Self {
        self.options = options.into_iter().collect();
        self
    }

    /// Shows the options as a dropdown instead of buttons.
    pub fn dropdown(mut self) -> Self {
        self.kind = Some(OnboardingPromptType::Dropdown);
        self
    }

    /// Whether a member may choose only one option.
    pub fn single_select(mut self, single_select: bool) -> Self {
        self.single_select = Some(single_select);
        self
    }

    /// Whether a member must answer before finishing onboarding.
    pub fn required(mut self, required: bool) -> Self {
        self.required = Some(required);
        self
    }

    /// Whether the prompt is part of the onboarding flow; when `false` it
    /// only appears in the Channels & Roles page.
    pub fn in_onboarding(mut self, in_onboarding: bool) -> Self {
        self.in_onboarding = Some(in_onboarding);
        self
    }

    fn request(self, id: OnboardingPromptId) -> Result<UpdateOnboardingPromptRequest> {
        check_text(&self.title, PROMPT_TITLE_MAX, "An onboarding prompt title")?;
        if self.options.is_empty() || self.options.len() > OPTIONS_MAX {
            return Err(Error::user("An onboarding prompt has 1 to 50 options."));
        }
        let options = self
            .options
            .into_iter()
            .map(PromptOptionDraft::request)
            .collect::<Result<Vec<_>>>()?;
        let mut prompt = UpdateOnboardingPromptRequest::new(id, options, self.title);
        if let Some(kind) = self.kind {
            prompt = prompt.kind(kind);
        }
        if let Some(single_select) = self.single_select {
            prompt = prompt.single_select(single_select);
        }
        if let Some(required) = self.required {
            prompt = prompt.required(required);
        }
        if let Some(in_onboarding) = self.in_onboarding {
            prompt = prompt.in_onboarding(in_onboarding);
        }
        Ok(prompt)
    }
}

impl From<&OnboardingPrompt> for PromptDraft {
    fn from(prompt: &OnboardingPrompt) -> Self {
        Self {
            id: Some(prompt.id),
            title: prompt.title.to_string(),
            options: prompt.options.iter().map(PromptOptionDraft::from).collect(),
            kind: Some(prompt.kind),
            single_select: Some(prompt.single_select),
            required: Some(prompt.required),
            in_onboarding: Some(prompt.in_onboarding),
        }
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

/// A change to a guild's onboarding, from
/// [`GuildIdExt::edit_onboarding`](super::GuildIdExt::edit_onboarding);
/// await it for the onboarding as it is afterwards. Only what is set
/// changes; [`prompts`](Self::prompts) replaces all prompts.
#[must_use = "nothing changes until it is awaited"]
pub struct EditOnboarding {
    http: Http,
    gate: Gate,
    guild: GuildId,
    enabled: Option<bool>,
    mode: Option<GuildOnboardingMode>,
    default_channels: Option<Vec<ChannelId>>,
    prompts: Option<Vec<PromptDraft>>,
    reason: Option<String>,
}

impl EditOnboarding {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId) -> Self {
        Self {
            http,
            gate,
            guild,
            enabled: None,
            mode: None,
            default_channels: None,
            prompts: None,
            reason: None,
        }
    }

    /// Turns onboarding on or off. To be turned on, Discord requires at
    /// least 7 default channels, 5 of which `@everyone` can send messages
    /// in; the [`mode`](Self::mode) decides whether prompts count too.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = Some(enabled);
        self
    }

    /// What counts towards the requirements for turning onboarding on:
    /// only the default channels, or the prompts' channels too.
    pub fn mode(mut self, mode: GuildOnboardingMode) -> Self {
        self.mode = Some(mode);
        self
    }

    /// Replaces the channels every new member is added to (at most 500).
    pub fn default_channels(mut self, channels: impl IntoIterator<Item = ChannelId>) -> Self {
        self.default_channels = Some(channels.into_iter().collect());
        self
    }

    /// Replaces all prompts (at most 15). Prompts missing from the list
    /// are removed; pass fetched prompts through [`PromptDraft::from`] to
    /// keep them.
    pub fn prompts(mut self, prompts: impl IntoIterator<Item = PromptDraft>) -> Self {
        self.prompts = Some(prompts.into_iter().collect());
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditOnboarding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditOnboarding")
            .field("guild", &self.guild)
            .field("enabled", &self.enabled)
            .field("mode", &self.mode)
            .field("default_channels", &self.default_channels)
            .field("prompts", &self.prompts)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditOnboarding {
    type Output = Result<GuildOnboarding>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for more than 15 prompts or
    /// 500 default channels, a prompt title outside 1 to 100 characters,
    /// a prompt without options or with more than 50, an option title
    /// outside 1 to 50 characters, an option description over 100, or an
    /// option with more than 50 channels or roles; a `MissingPermissions`
    /// user error when the preflight knows the bot lacks Manage Guild or
    /// Manage Roles; otherwise when Discord rejects it, for example when
    /// onboarding is turned on without enough default channels.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = UpdateGuildOnboardingRequest::new();
            if let Some(prompts) = self.prompts {
                if prompts.len() > PROMPTS_MAX {
                    return Err(Error::user("Onboarding has at most 15 prompts."));
                }
                // New prompts need an ID too; small numbers never collide
                // with the snowflakes of existing prompts.
                let mut requests = Vec::with_capacity(prompts.len());
                for (index, prompt) in (1u64..).zip(prompts) {
                    let id = prompt.id.unwrap_or_else(|| {
                        OnboardingPromptId::from_nonzero(NonZeroU64::MIN.saturating_add(index - 1))
                    });
                    requests.push(prompt.request(id)?);
                }
                body = body.prompts(requests);
            }
            if let Some(channels) = self.default_channels {
                let channels = dedup(channels);
                if channels.len() > DEFAULT_CHANNELS_MAX {
                    return Err(Error::user("Onboarding has at most 500 default channels."));
                }
                body = body.default_channel_ids(channels);
            }
            if let Some(enabled) = self.enabled {
                body = body.enabled(enabled);
            }
            if let Some(mode) = self.mode {
                body = body.mode(mode);
            }
            // discord: developers/resources/guild.mdx, "Modify Guild
            // Onboarding" (MANAGE_GUILD and MANAGE_ROLES).
            self.gate.guild(
                self.guild,
                Permissions::MANAGE_GUILD | Permissions::MANAGE_ROLES,
            )?;
            let mut request = self.http.api().put_guilds_onboarding(self.guild, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A channel shown on the welcome screen, for
/// [`EditWelcomeScreen::channels`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WelcomeChannel {
    channel: ChannelId,
    description: String,
    emoji: Option<ShownEmoji>,
}

impl WelcomeChannel {
    /// `channel`, described as `description` (1 to 50 characters).
    pub fn new(channel: ChannelId, description: impl Into<String>) -> Self {
        Self {
            channel,
            description: description.into(),
            emoji: None,
        }
    }

    /// A standard emoji (such as `"📜"`) shown with the channel, or a custom
    /// one written as in a message (`<:name:id>`, `<a:name:id>`). Overrides
    /// an earlier [`custom_emoji`](Self::custom_emoji).
    pub fn emoji(mut self, emoji: impl Into<String>) -> Self {
        self.emoji = Some(ShownEmoji::written(emoji.into()));
        self
    }

    /// A custom emoji `id` named `name` shown with the channel. Overrides
    /// an earlier [`emoji`](Self::emoji).
    pub fn custom_emoji(mut self, id: EmojiId, name: impl Into<String>) -> Self {
        self.emoji = Some(ShownEmoji::Custom {
            id,
            name: name.into(),
            animated: false,
        });
        self
    }

    fn request(self) -> Result<GuildWelcomeChannel> {
        check_text(
            &self.description,
            WELCOME_CHANNEL_DESCRIPTION_MAX,
            "A welcome screen channel description",
        )?;
        let mut channel = GuildWelcomeChannel::new(self.channel, self.description);
        match self.emoji {
            Some(ShownEmoji::Unicode(emoji)) => channel = channel.emoji_name(emoji),
            Some(ShownEmoji::Custom { id, name, .. }) => {
                channel = channel.emoji_id(id).emoji_name(name);
            }
            None => {}
        }
        Ok(channel)
    }
}

/// A change to a guild's welcome screen, from
/// [`GuildIdExt::edit_welcome_screen`](super::GuildIdExt::edit_welcome_screen);
/// await it for the welcome screen as it is afterwards. Only what is set
/// changes.
#[must_use = "nothing changes until it is awaited"]
pub struct EditWelcomeScreen {
    http: Http,
    gate: Gate,
    guild: GuildId,
    enabled: Option<bool>,
    /// `Some(None)` removes the description.
    description: Option<Option<String>>,
    channels: Option<Vec<WelcomeChannel>>,
    reason: Option<String>,
}

impl EditWelcomeScreen {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId) -> Self {
        Self {
            http,
            gate,
            guild,
            enabled: None,
            description: None,
            channels: None,
            reason: None,
        }
    }

    /// Turns the welcome screen on or off.
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = Some(enabled);
        self
    }

    /// The server description shown on the welcome screen (1 to 140
    /// characters).
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(Some(description.into()));
        self
    }

    /// Removes the description.
    pub fn clear_description(mut self) -> Self {
        self.description = Some(None);
        self
    }

    /// Replaces the channels shown (at most 5), in order.
    pub fn channels(mut self, channels: impl IntoIterator<Item = WelcomeChannel>) -> Self {
        self.channels = Some(channels.into_iter().collect());
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditWelcomeScreen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditWelcomeScreen")
            .field("guild", &self.guild)
            .field("enabled", &self.enabled)
            .field("description", &self.description)
            .field("channels", &self.channels)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditWelcomeScreen {
    type Output = Result<GuildWelcomeScreen>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a description outside 1
    /// to 140 characters, more than 5 channels or a channel description
    /// outside 1 to 50 characters; a `MissingPermissions` user error when
    /// the preflight knows the bot lacks Manage Guild; otherwise when
    /// Discord rejects it, for example in a guild without the Community
    /// feature.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = WelcomeScreenPatchRequestPartial::new();
            match self.description {
                Some(Some(description)) => {
                    check_text(
                        &description,
                        WELCOME_DESCRIPTION_MAX,
                        "A welcome screen description",
                    )?;
                    body = body.description(description);
                }
                Some(None) => body = body.clear_description(),
                None => {}
            }
            if let Some(channels) = self.channels {
                if channels.len() > WELCOME_CHANNELS_MAX {
                    return Err(Error::user("A welcome screen shows at most 5 channels."));
                }
                let channels = channels
                    .into_iter()
                    .map(WelcomeChannel::request)
                    .collect::<Result<Vec<_>>>()?;
                body = body.welcome_channels(channels);
            }
            if let Some(enabled) = self.enabled {
                body = body.enabled(enabled);
            }
            // discord: developers/resources/guild.mdx, "Modify Guild
            // Welcome Screen" (MANAGE_GUILD, X-Audit-Log-Reason).
            self.gate.guild(self.guild, Permissions::MANAGE_GUILD)?;
            let mut request = self
                .http
                .api()
                .update_guild_welcome_screen(self.guild, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}
