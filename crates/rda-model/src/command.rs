//! Application command definitions: [`CommandSpec`], its validation, and
//! the normalized form command sync compares.
//!
//! A [`CommandSpec`] describes one command the bot registers: a slash
//! command with its options, or a user or message context-menu entry.
//! [`CommandSpec::validate`] checks it against Discord's limits before
//! anything is sent, and [`CommandSpec::normalized`] turns it into a
//! [`NormalizedCommand`]: the same JSON shape Discord returns, with
//! defaults and ignorable differences removed, so a local definition and
//! the registered one compare equal exactly when registering again would
//! change nothing.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use serde_json::{Map, Value};

use crate::application::ApplicationIntegrationType;
use crate::channel::ChannelType;
use crate::interaction::{
    ApplicationCommandHandler, ApplicationCommandOptionType, ApplicationCommandType,
    InteractionContextType,
};
use crate::permissions::Permissions;
use crate::user::Locale;

// discord: developers/interactions/application-commands.mdx, "Application
// Command Object" and "Application Command Naming".
const NAME_MAX: usize = 32;
const DESCRIPTION_MAX: usize = 100;
const OPTIONS_MAX: usize = 25;
const CHOICES_MAX: usize = 25;
const CHOICE_TEXT_MAX: usize = 100;
const TOTAL_CHARS_MAX: usize = 8000;
// discord: developers/interactions/application-commands.mdx, "Application
// Command Option Structure": `min_length` 0-6000, `max_length` 1-6000.
const LENGTH_MAX: u16 = 6000;
// discord: developers/interactions/application-commands.mdx, "Application
// Command Option Type": NUMBER is "Any double between -2^53 and 2^53".
/// The largest magnitude of a NUMBER option's value: 2^53.
const NUMBER_MAX: f64 = 9_007_199_254_740_992.0;
// discord: developers/interactions/application-commands.mdx, "Application
// Command Option Type": INTEGER is "Any integer between -2^53+1 and
// 2^53-1".
/// The largest magnitude of an [`Integer`](OptionKind::Integer) option's
/// value, choice or bound: 2^53 - 1. Discord accepts values from
/// `-INTEGER_MAX` to `INTEGER_MAX`.
pub const INTEGER_MAX: i64 = (1 << 53) - 1;

/// What kind of command a [`CommandSpec`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CommandKind {
    /// A slash command (`CHAT_INPUT`, type 1).
    Slash,
    /// An entry in a user's context menu (type 2).
    User,
    /// An entry in a message's context menu (type 3).
    Message,
    /// The primary entry point of an app with an Activity (type 4): the
    /// command that launches the Activity from the App Launcher. An app
    /// has at most one, and it can only be registered globally.
    EntryPoint,
}

impl CommandKind {
    /// Discord's number for the kind.
    pub fn value(self) -> u8 {
        match self {
            Self::Slash => 1,
            Self::User => 2,
            Self::Message => 3,
            Self::EntryPoint => 4,
        }
    }
}

impl From<CommandKind> for ApplicationCommandType {
    fn from(kind: CommandKind) -> Self {
        Self::from_value(kind.value().into())
    }
}

impl CommandKind {
    /// The kind for a command type Discord sent; `None` for one this
    /// version of RDA does not know.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::command::CommandKind;
    /// use rda_model::interaction::ApplicationCommandType;
    ///
    /// let kind = CommandKind::from_type(ApplicationCommandType::User);
    /// assert_eq!(kind, Some(CommandKind::User));
    /// assert_eq!(ApplicationCommandType::from(CommandKind::User), ApplicationCommandType::User);
    /// ```
    pub fn from_type(kind: ApplicationCommandType) -> Option<Self> {
        match kind {
            ApplicationCommandType::Chat => Some(Self::Slash),
            ApplicationCommandType::User => Some(Self::User),
            ApplicationCommandType::Message => Some(Self::Message),
            ApplicationCommandType::PrimaryEntryPoint => Some(Self::EntryPoint),
            ApplicationCommandType::Unknown(_) => None,
        }
    }
}

/// The type of a [`CommandOption`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OptionKind {
    /// A subcommand; its options are its parameters.
    SubCommand,
    /// A group of subcommands.
    SubCommandGroup,
    /// Text.
    String,
    /// A whole number, from -(2^53 - 1) to 2^53 - 1 ([`INTEGER_MAX`]).
    Integer,
    /// True or false.
    Boolean,
    /// A user.
    User,
    /// A channel.
    Channel,
    /// A role.
    Role,
    /// A user or a role.
    Mentionable,
    /// Any number (a double), from -2^53 to 2^53.
    Number,
    /// An uploaded file.
    Attachment,
}

impl OptionKind {
    /// Discord's number for the type.
    pub fn value(self) -> u8 {
        self as u8 + 1
    }

    fn is_subcommand(self) -> bool {
        matches!(self, Self::SubCommand | Self::SubCommandGroup)
    }
}

impl From<OptionKind> for ApplicationCommandOptionType {
    fn from(kind: OptionKind) -> Self {
        Self::from_value(kind.value().into())
    }
}

impl OptionKind {
    /// The kind for an option type Discord sent; `None` for one this
    /// version of RDA does not know.
    pub fn from_type(kind: ApplicationCommandOptionType) -> Option<Self> {
        Some(match kind {
            ApplicationCommandOptionType::SubCommand => Self::SubCommand,
            ApplicationCommandOptionType::SubCommandGroup => Self::SubCommandGroup,
            ApplicationCommandOptionType::String => Self::String,
            ApplicationCommandOptionType::Integer => Self::Integer,
            ApplicationCommandOptionType::Boolean => Self::Boolean,
            ApplicationCommandOptionType::User => Self::User,
            ApplicationCommandOptionType::Channel => Self::Channel,
            ApplicationCommandOptionType::Role => Self::Role,
            ApplicationCommandOptionType::Mentionable => Self::Mentionable,
            ApplicationCommandOptionType::Number => Self::Number,
            ApplicationCommandOptionType::Attachment => Self::Attachment,
            ApplicationCommandOptionType::Unknown(_) => return None,
        })
    }
}

/// The value of a predefined choice.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ChoiceValue {
    /// For a [`String`](OptionKind::String) option.
    String(String),
    /// For an [`Integer`](OptionKind::Integer) option.
    Integer(i64),
    /// For a [`Number`](OptionKind::Number) option.
    Number(f64),
}

/// The JSON value that Discord takes for the choice.
impl From<ChoiceValue> for crate::raw::RawValue {
    fn from(value: ChoiceValue) -> Self {
        match value {
            ChoiceValue::String(text) => Self::String(text.into()),
            ChoiceValue::Integer(number) => Self::Int(number),
            ChoiceValue::Number(number) => Self::Float(number),
        }
    }
}

/// A localized text: the default and its translations by Discord locale.
#[derive(Clone, Debug, Default, PartialEq)]
struct Text {
    default: String,
    localized: BTreeMap<Locale, String>,
}

impl Text {
    fn new(default: impl Into<String>) -> Self {
        Self {
            default: default.into(),
            localized: BTreeMap::new(),
        }
    }

    /// Whether the default and every translation are within `range`
    /// characters.
    fn all_lengths_in(&self, range: std::ops::RangeInclusive<usize>) -> bool {
        self.localized
            .values()
            .chain([&self.default])
            .all(|text| range.contains(&text.chars().count()))
    }

    /// Discord counts the longest variant toward the total size.
    fn longest(&self) -> usize {
        self.localized
            .values()
            .chain([&self.default])
            .map(|text| text.chars().count())
            .max()
            .unwrap_or(0)
    }
}

/// A parameter, subcommand or subcommand group of a slash command.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct CommandOption {
    kind: OptionKind,
    name: Text,
    description: Text,
    required: bool,
    autocomplete: bool,
    choices: Vec<(Text, ChoiceValue)>,
    options: Vec<CommandOption>,
    channel_types: Vec<ChannelType>,
    file_types: Vec<String>,
    min_value: Option<f64>,
    max_value: Option<f64>,
    min_length: Option<u16>,
    max_length: Option<u16>,
    /// Whether the command this option was made from (with
    /// [`CommandSpec::into_option`]) had settings only a top-level command
    /// can have; [`CommandSpec::validate`] reports it.
    top_level_settings: bool,
}

impl CommandOption {
    /// An optional parameter (or a subcommand) named `name`.
    pub fn new(kind: OptionKind, name: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            kind,
            name: Text::new(name),
            description: Text::new(description),
            required: false,
            autocomplete: false,
            choices: Vec::new(),
            options: Vec::new(),
            channel_types: Vec::new(),
            file_types: Vec::new(),
            min_value: None,
            max_value: None,
            min_length: None,
            max_length: None,
            top_level_settings: false,
        }
    }

    /// A text parameter; limit its length with
    /// [`min_length`](Self::min_length) and
    /// [`max_length`](Self::max_length).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::command::{CommandOption, CommandSpec};
    ///
    /// let roll = CommandSpec::slash("roll", "Rolls a die")
    ///     .option(CommandOption::integer("sides", "Number of sides").min_value(2.0).max_value(100.0))
    ///     .option(CommandOption::string("label", "Shown with the result").max_length(50));
    /// assert!(roll.validate().is_ok());
    /// ```
    pub fn string(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::new(OptionKind::String, name, description)
    }

    /// A whole-number parameter; limit it with
    /// [`min_value`](Self::min_value) and [`max_value`](Self::max_value).
    pub fn integer(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::new(OptionKind::Integer, name, description)
    }

    /// A number parameter (a double).
    pub fn number(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::new(OptionKind::Number, name, description)
    }

    /// A true-or-false parameter.
    pub fn boolean(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::new(OptionKind::Boolean, name, description)
    }

    /// A user parameter.
    pub fn user(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::new(OptionKind::User, name, description)
    }

    /// A channel parameter; limit the kinds with
    /// [`channel_types`](Self::channel_types).
    pub fn channel(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::new(OptionKind::Channel, name, description)
    }

    /// A role parameter.
    pub fn role(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::new(OptionKind::Role, name, description)
    }

    /// A user-or-role parameter.
    pub fn mentionable(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::new(OptionKind::Mentionable, name, description)
    }

    /// An uploaded-file parameter.
    pub fn attachment(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::new(OptionKind::Attachment, name, description)
    }

    /// Makes the parameter required. Required parameters must come before
    /// optional ones.
    pub fn required(self) -> Self {
        self.required_if(true)
    }

    /// Makes the parameter required if `condition` is true and optional if
    /// it is false. Use it when commands are built from data, such as a
    /// configuration file that says which parameters are needed.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::command::{CommandOption, OptionKind};
    ///
    /// let needs_reason = true;
    /// let reason = CommandOption::new(OptionKind::String, "reason", "Why")
    ///     .required_if(needs_reason);
    /// assert_eq!(
    ///     reason,
    ///     CommandOption::new(OptionKind::String, "reason", "Why").required()
    /// );
    /// ```
    pub fn required_if(mut self, condition: bool) -> Self {
        self.required = condition;
        self
    }

    /// Makes the parameter optional again (the default).
    pub fn optional(self) -> Self {
        self.optional_if(true)
    }

    /// Makes the parameter optional if `condition` is true and required if
    /// it is false: the opposite of [`required_if`](Self::required_if).
    pub fn optional_if(self, condition: bool) -> Self {
        self.required_if(!condition)
    }

    /// Asks the bot for suggestions while the user types (not together
    /// with choices).
    pub fn autocomplete(self) -> Self {
        self.autocomplete_if(true)
    }

    /// Asks the bot for suggestions like
    /// [`autocomplete`](Self::autocomplete) if `condition` is true and
    /// turns them off if it is false.
    pub fn autocomplete_if(mut self, condition: bool) -> Self {
        self.autocomplete = condition;
        self
    }

    /// Adds a predefined choice (at most 25). The name the user sees and a
    /// text value have 1-100 characters.
    pub fn choice(mut self, name: impl Into<String>, value: ChoiceValue) -> Self {
        self.choices.push((Text::new(name), value));
        self
    }

    /// Adds a predefined choice like [`choice`](Self::choice) with
    /// translations of its name. Users whose language has none see `name`;
    /// the bot gets `value` in every language.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::command::{ChoiceValue, CommandOption, CommandSpec};
    /// use rda_model::user::Locale;
    ///
    /// let color = CommandOption::string("color", "The color of the role").choice_localized(
    ///     "Red",
    ///     ChoiceValue::String("red".into()),
    ///     [(Locale::De, "Rot"), (Locale::Fr, "Rouge")],
    /// );
    /// let paint = CommandSpec::slash("paint", "Paints a role").option(color);
    /// assert!(paint.validate().is_ok());
    /// ```
    pub fn choice_localized(
        mut self,
        name: impl Into<String>,
        value: ChoiceValue,
        translations: impl IntoIterator<Item = (Locale, impl Into<String>)>,
    ) -> Self {
        let mut name = Text::new(name);
        for (locale, text) in translations {
            name.localized.insert(locale, text.into());
        }
        self.choices.push((name, value));
        self
    }

    /// Adds a parameter of a subcommand, or a subcommand of a group.
    pub fn option(mut self, option: CommandOption) -> Self {
        self.options.push(option);
        self
    }

    /// Limits a channel parameter to these channel types: Discord offers
    /// only such channels. Without it every channel is offered.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::channel::ChannelType;
    /// use rda_model::command::CommandOption;
    ///
    /// let option = CommandOption::channel("stage", "Where to talk")
    ///     .channel_types([ChannelType::GuildVoice, ChannelType::GuildStageVoice]);
    /// # let _ = option;
    /// ```
    pub fn channel_types(mut self, types: impl IntoIterator<Item = ChannelType>) -> Self {
        self.channel_types = types.into_iter().collect();
        self
    }

    // discord: developers/interactions/application-commands.mdx,
    // "Application Command Option Structure": `file_types` for ATTACHMENT
    // options, and developers/reference.mdx, "File Type Filtering".
    /// Limits the files an attachment parameter offers to pick: each
    /// value is a group (`image`, `video` or `audio`) or a dot-prefixed
    /// extension such as `.pdf`; at most 10. Discord matches only the
    /// file name's extension, in its client, so check the file itself
    /// before trusting it.
    pub fn file_types<S: Into<String>>(mut self, types: impl IntoIterator<Item = S>) -> Self {
        let lower = |kind: S| kind.into().to_ascii_lowercase();
        self.file_types = types.into_iter().map(lower).collect();
        self
    }

    /// The smallest and largest value a number parameter accepts.
    pub fn value_range(mut self, min: Option<f64>, max: Option<f64>) -> Self {
        self.min_value = min;
        self.max_value = max;
        self
    }

    /// Sets the smallest value a number parameter accepts, keeping the
    /// largest as it is (unlike [`value_range`](Self::value_range), which
    /// sets both).
    pub fn min_value(mut self, min: f64) -> Self {
        self.min_value = Some(min);
        self
    }

    /// Sets the largest value a number parameter accepts, keeping the
    /// smallest as it is.
    pub fn max_value(mut self, max: f64) -> Self {
        self.max_value = Some(max);
        self
    }

    /// Sets the shortest text a string parameter accepts (0-6000), keeping the
    /// longest as it is.
    pub fn min_length(mut self, min: u16) -> Self {
        self.min_length = Some(min);
        self
    }

    /// Sets the longest text a string parameter accepts (1-6000), keeping the
    /// shortest as it is.
    pub fn max_length(mut self, max: u16) -> Self {
        self.max_length = Some(max);
        self
    }

    /// The shortest (0-6000) and longest (1-6000) text a string parameter
    /// accepts.
    pub fn length_range(mut self, min: Option<u16>, max: Option<u16>) -> Self {
        self.min_length = min;
        self.max_length = max;
        self
    }

    /// Adds a translation of the name for a language. Take a tag that is
    /// only known at run time through [`Locale::from_value`].
    /// A translation equal to the default name is left out of the
    /// definition, as Discord ignores it.
    pub fn name_localization(mut self, locale: Locale, name: impl Into<String>) -> Self {
        self.name.localized.insert(locale, name.into());
        self
    }

    /// Adds a translation of the description for a language. A
    /// translation equal to the default description is left out of the
    /// definition, as Discord ignores it.
    pub fn description_localization(
        mut self,
        locale: Locale,
        description: impl Into<String>,
    ) -> Self {
        self.description
            .localized
            .insert(locale, description.into());
        self
    }
}

/// The definition of one application command.
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct CommandSpec {
    kind: CommandKind,
    name: Text,
    description: Text,
    options: Vec<CommandOption>,
    default_member_permissions: Option<Permissions>,
    contexts: Option<Vec<InteractionContextType>>,
    integration_types: Option<Vec<ApplicationIntegrationType>>,
    nsfw: bool,
    /// Who answers an entry point command; `None` for other kinds.
    handler: Option<ApplicationCommandHandler>,
}

impl CommandSpec {
    /// A slash command. The name follows Discord's rules for slash command
    /// names: lowercase letters, digits, `-` and `_`, at most 32 characters.
    pub fn slash(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::new(CommandKind::Slash, name, description.into())
    }

    /// A user context-menu entry; the name may contain spaces and capitals.
    pub fn user(name: impl Into<String>) -> Self {
        Self::new(CommandKind::User, name, String::new())
    }

    /// A message context-menu entry; the name may contain spaces and
    /// capitals.
    pub fn message(name: impl Into<String>) -> Self {
        Self::new(CommandKind::Message, name, String::new())
    }

    /// The primary entry point command of an app with an Activity: the
    /// command that opens the Activity from the App Launcher. An app has at
    /// most one; Discord accepts it only as a global command, and only for
    /// an app with Activities enabled. The name may contain spaces and
    /// capitals (Discord's default is "Launch"); the description is
    /// required and takes no options.
    ///
    /// By default the app answers the command itself
    /// ([`ApplicationCommandHandler::AppHandler`]), usually by launching
    /// the Activity; use [`handler`](Self::handler) to let Discord launch it
    /// instead.
    pub fn entry_point(name: impl Into<String>, description: impl Into<String>) -> Self {
        let mut spec = Self::new(CommandKind::EntryPoint, name, description.into());
        spec.handler = Some(ApplicationCommandHandler::AppHandler);
        spec
    }

    /// Who answers an entry point command:
    /// [`AppHandler`](ApplicationCommandHandler::AppHandler), the default,
    /// sends the interaction to the bot, which answers it (for example by
    /// launching the Activity); with
    /// [`DiscordLaunchActivity`](ApplicationCommandHandler::DiscordLaunchActivity)
    /// Discord launches the Activity and posts a message itself, and the
    /// bot receives nothing. Ignored for other kinds of commands.
    pub fn handler(mut self, handler: ApplicationCommandHandler) -> Self {
        if self.kind == CommandKind::EntryPoint {
            self.handler = Some(handler);
        }
        self
    }

    fn new(kind: CommandKind, name: impl Into<String>, description: String) -> Self {
        Self {
            kind,
            name: Text::new(name),
            description: Text::new(description),
            options: Vec::new(),
            default_member_permissions: None,
            contexts: None,
            integration_types: None,
            nsfw: false,
            handler: None,
        }
    }

    /// The command's kind.
    pub fn kind(&self) -> CommandKind {
        self.kind
    }

    /// The command's name.
    pub fn name(&self) -> &str {
        &self.name.default
    }

    /// Whether the command is a group: its options are subcommands or
    /// subcommand groups, so every use runs one of those rather than the
    /// command itself.
    ///
    /// ```
    /// use rda_model::command::CommandSpec;
    ///
    /// let ping = CommandSpec::slash("ping", "Checks the latency");
    /// assert!(!ping.has_subcommands());
    /// let show = CommandSpec::slash("show", "Shows the settings");
    /// let config = CommandSpec::slash("config", "Changes the settings").option(show.into_option());
    /// assert!(config.has_subcommands());
    /// ```
    pub fn has_subcommands(&self) -> bool {
        self.options
            .iter()
            .any(|option| option.kind.is_subcommand())
    }

    /// Adds an option (at most 25).
    pub fn option(mut self, option: CommandOption) -> Self {
        self.options.push(option);
        self
    }

    /// Adds several options, in order.
    pub fn options(mut self, options: impl IntoIterator<Item = CommandOption>) -> Self {
        self.options.extend(options);
        self
    }

    /// Shows the command only to members with these permissions by default
    /// (server admins can change it). `Permissions::empty()` hides it from
    /// everyone but administrators.
    pub fn default_member_permissions(mut self, permissions: Permissions) -> Self {
        self.default_member_permissions = Some(permissions);
        self
    }

    /// Where the command can be used (servers, the bot's DMs, other DMs).
    /// Only global commands use it; guild commands are synced without it.
    pub fn contexts(mut self, contexts: impl IntoIterator<Item = InteractionContextType>) -> Self {
        self.contexts = Some(contexts.into_iter().collect());
        self
    }

    /// Which installations offer the command (server install, user
    /// install). Only global commands use it.
    ///
    /// Left out, a new command gets the installation types the
    /// application is configured for, and command sync keeps those of an
    /// already registered command as they are (see
    /// [`NormalizedCommand::with_registered_defaults`]); set it to change
    /// them.
    pub fn integration_types(
        mut self,
        types: impl IntoIterator<Item = ApplicationIntegrationType>,
    ) -> Self {
        self.integration_types = Some(types.into_iter().collect());
        self
    }

    /// Marks the command age-restricted.
    pub fn nsfw(self) -> Self {
        self.nsfw_if(true)
    }

    /// Marks the command age-restricted if `condition` is true and leaves
    /// it unrestricted if it is false, undoing an earlier
    /// [`nsfw`](Self::nsfw). Use it when commands are built from data.
    pub fn nsfw_if(mut self, condition: bool) -> Self {
        self.nsfw = condition;
        self
    }

    /// Adds a translation of the name for a language. Take a tag that is
    /// only known at run time through [`Locale::from_value`].
    /// A translation equal to the default name is left out of the
    /// definition, as Discord ignores it.
    pub fn name_localization(mut self, locale: Locale, name: impl Into<String>) -> Self {
        self.name.localized.insert(locale, name.into());
        self
    }

    /// Adds a translation of the description for a language. A
    /// translation equal to the default description is left out of the
    /// definition, as Discord ignores it.
    pub fn description_localization(
        mut self,
        locale: Locale,
        description: impl Into<String>,
    ) -> Self {
        self.description
            .localized
            .insert(locale, description.into());
        self
    }

    /// The permissions set with
    /// [`default_member_permissions`](Self::default_member_permissions):
    /// `None` when everyone may use the command, and an empty set when only
    /// administrators may.
    pub fn default_permissions(&self) -> Option<Permissions> {
        self.default_member_permissions
    }

    /// Whether the command has settings that only a top-level command can
    /// have: [default member permissions](Self::default_member_permissions),
    /// [contexts](Self::contexts),
    /// [installation types](Self::integration_types) or the
    /// [age restriction](Self::nsfw). Discord applies them to a whole
    /// command, never to one subcommand.
    pub fn has_top_level_settings(&self) -> bool {
        self.default_member_permissions.is_some()
            || self.contexts.is_some()
            || self.integration_types.is_some()
            || self.nsfw
    }

    /// This command as an option of a parent command: a subcommand, or a
    /// subcommand group if its options are all subcommands.
    ///
    /// Settings only a top-level command can have (see
    /// [`has_top_level_settings`](Self::has_top_level_settings)) cannot
    /// apply to a subcommand. They are not carried over, and
    /// [`validate`](Self::validate) on the parent fails if the command had
    /// any: a subcommand meant for moderators that silently loses its
    /// default permissions would be shown to everyone. Set them on the
    /// parent instead.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::command::CommandSpec;
    /// use rda_model::permissions::Permissions;
    ///
    /// let ban = CommandSpec::slash("ban", "Ban a member");
    /// let moderation = CommandSpec::slash("mod", "Moderation")
    ///     .option(ban.clone().into_option())
    ///     .default_member_permissions(Permissions::BAN_MEMBERS);
    /// assert!(moderation.validate().is_ok());
    ///
    /// // The permissions belong on `mod`, not on its subcommand.
    /// let misplaced = CommandSpec::slash("mod", "Moderation").option(
    ///     ban.default_member_permissions(Permissions::BAN_MEMBERS).into_option(),
    /// );
    /// assert!(misplaced.validate().is_err());
    /// ```
    pub fn into_option(self) -> CommandOption {
        let top_level_settings = self.has_top_level_settings();
        let is_group = !self.options.is_empty()
            && self
                .options
                .iter()
                .all(|option| option.kind == OptionKind::SubCommand);
        let kind = if is_group {
            OptionKind::SubCommandGroup
        } else {
            OptionKind::SubCommand
        };
        let mut option = CommandOption::new(kind, "", "");
        option.name = self.name;
        option.description = self.description;
        option.options = self.options;
        option.top_level_settings = top_level_settings;
        option
    }

    /// Fills in the command's translations from `lookup`, which answers a
    /// translation key in a locale (`lookup(locale, key)`), for each of
    /// `locales`. Translations already set in code are kept; a key without
    /// a translation is skipped, so a partly translated locale is fine.
    ///
    /// The keys follow the command's structure, with every name made into
    /// a key part by [`localization_key`]:
    ///
    /// | What | Key |
    /// |---|---|
    /// | Command name and description | `cmd-roll-name`, `cmd-roll-desc` |
    /// | Option name and description | `cmd-roll-opt-sides-name`, `cmd-roll-opt-sides-desc` |
    /// | Choice name (by its value) | `cmd-roll-opt-color-choice-red` |
    /// | Subcommand or group | `cmd-tag-add-name`, `cmd-tag-add-opt-text-desc` |
    /// | User menu `Report user` | `user-cmd-report-user-name` |
    /// | Message menu `Report` | `msg-cmd-report-name` |
    /// | Entry point `Launch` | `entry-cmd-launch-name`, `entry-cmd-launch-desc` |
    ///
    /// Each kind of command has its own prefix ([`localization_prefix`]):
    /// Discord lets a slash command, a user menu and a message menu share a
    /// name, and each needs its own translations. Context-menu commands
    /// have only a name key. Call
    /// [`validate`](Self::validate) afterwards: translated names follow
    /// the same rules as the default ones.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::command::{CommandOption, CommandSpec, OptionKind};
    /// use rda_model::user::Locale;
    ///
    /// let spec = CommandSpec::slash("roll", "Roll a die")
    ///     .option(CommandOption::new(OptionKind::Integer, "sides", "Number of sides"))
    ///     .localized(&[Locale::De], |_locale, key| match key {
    ///         "cmd-roll-name" => Some("wuerfeln".into()),
    ///         "cmd-roll-opt-sides-desc" => Some("Anzahl der Seiten".into()),
    ///         _ => None,
    ///     });
    /// let json = spec.normalized();
    /// assert_eq!(json.as_value()["name_localizations"]["de"], "wuerfeln");
    /// assert_eq!(
    ///     json.as_value()["options"][0]["description_localizations"]["de"],
    ///     "Anzahl der Seiten"
    /// );
    /// ```
    pub fn localized(
        mut self,
        locales: &[Locale],
        lookup: impl Fn(&Locale, &str) -> Option<String>,
    ) -> Self {
        let path = format!(
            "{}{}",
            localization_prefix(self.kind),
            localization_key(&self.name.default)
        );
        let has_description = matches!(self.kind, CommandKind::Slash | CommandKind::EntryPoint);
        for locale in locales {
            translate(&mut self.name, locale, &format!("{path}-name"), &lookup);
            if has_description {
                translate(
                    &mut self.description,
                    locale,
                    &format!("{path}-desc"),
                    &lookup,
                );
            }
        }
        localize_options(&mut self.options, &path, locales, &lookup);
        self
    }

    /// Checks the command against Discord's limits: names and their
    /// characters, descriptions, option and choice counts, option order and
    /// nesting, locale tags, and the 8000-character total.
    ///
    /// Each option may only set the fields its kind takes, with values in
    /// range: choices and autocomplete on string, integer and number
    /// options, with choice values of the option's type; `min_value` and
    /// `max_value` on integer options (whole numbers within
    /// ±[`INTEGER_MAX`]) and number options (within ±2^53), the minimum not
    /// above the maximum; `min_length` (0-6000) and `max_length` (1-6000)
    /// on string options, likewise in order; channel types on channel
    /// options and file types on attachment options.
    ///
    /// # Errors
    ///
    /// The first [`CommandError`] found.
    pub fn validate(&self) -> Result<(), CommandError> {
        let path = self.name.default.clone();
        let fail = |path: &str, what| {
            Err(CommandError {
                path: path.to_owned(),
                what,
            })
        };
        match self.kind {
            CommandKind::Slash => {
                check_name(&self.name, &path)?;
                check_description(&self.description, &path)?;
            }
            // discord: interactions/application-commands.mdx, "Entry Point
            // Commands": an option-less command of type 4.
            CommandKind::EntryPoint => {
                if !self.name.all_lengths_in(1..=NAME_MAX) {
                    return fail(&path, "the name must be 1-32 characters");
                }
                check_locales(&self.name, &path)?;
                check_description(&self.description, &path)?;
                if !self.options.is_empty() {
                    return fail(&path, "an entry point command has no options");
                }
            }
            _ => {
                if !self.name.all_lengths_in(1..=NAME_MAX) {
                    return fail(&path, "the name must be 1-32 characters");
                }
                if !self.description.default.is_empty() || !self.options.is_empty() {
                    return fail(
                        &path,
                        "a context-menu command has no description or options",
                    );
                }
                check_locales(&self.name, &path)?;
            }
        }
        check_options(&self.options, &path, 0)?;
        let total = self.name.longest()
            + self.description.longest()
            + self.options.iter().map(option_chars).sum::<usize>();
        if total > TOTAL_CHARS_MAX {
            return fail(
                &path,
                "names, descriptions and choices exceed 8000 characters",
            );
        }
        Ok(())
    }

    /// The normalized form command sync compares and sends.
    pub fn normalized(&self) -> NormalizedCommand {
        // Built in normalized form directly: what normalization would
        // remove (`false` flags, empty lists and translation maps,
        // translations equal to the default text) is never inserted, sets
        // are sorted and whole numbers written as integers here. Building
        // everything only to clean it up again was most of the cost of
        // comparing large command sets.
        let mut object = Map::new();
        object.insert("type".into(), self.kind.value().into());
        put_text(&mut object, "name", &self.name);
        put_text(&mut object, "description", &self.description);
        put(
            &mut object,
            "options",
            self.options.iter().map(option_json).collect(),
        );
        if let Some(permissions) = self.default_member_permissions {
            put(
                &mut object,
                "default_member_permissions",
                to_value(&permissions),
            );
        }
        if let Some(contexts) = &self.contexts {
            put(&mut object, "contexts", to_value(contexts));
        }
        if let Some(types) = &self.integration_types {
            put(&mut object, "integration_types", to_value(types));
        }
        put(&mut object, "nsfw", self.nsfw.into());
        if let Some(handler) = self.handler {
            object.insert("handler".into(), handler.value().into());
        }
        sort_sets(&mut object);
        let value = Value::Object(object);
        debug_assert_eq!(
            NormalizedCommand::from_value(value.clone()).value,
            value,
            "a command spec builds its normalized form"
        );
        NormalizedCommand { value }
    }
}

fn to_value(value: &impl serde_core::Serialize) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Puts `value` under `key` unless normalization removes it ([`kept`]).
fn put(object: &mut Map<String, Value>, key: &str, value: Value) {
    if kept(key, &value) {
        object.insert(key.into(), value);
    }
}

/// Puts `text` under `key` and its translations under
/// `<key>_localizations`, leaving out what normalization removes: an
/// empty description, translations equal to the default text
/// ([`drop_default_translations`]) and an empty translation map.
fn put_text(object: &mut Map<String, Value>, key: &str, text: &Text) {
    let localized: Map<String, Value> = text
        .localized
        .iter()
        .filter(|(_, translation)| **translation != text.default)
        .map(|(locale, translation)| {
            let tag = locale.value().to_owned();
            (tag, Value::from(translation.clone()))
        })
        .filter(|(locale, translation)| kept(locale, translation))
        .collect();
    if !localized.is_empty() {
        object.insert(format!("{key}_localizations"), Value::Object(localized));
    }
    put(object, key, text.default.clone().into());
}

/// A number as normalization writes it: a whole number up to 2^53 as an
/// integer, a number that is not finite as `null` (which is then left
/// out).
fn number(value: f64) -> Value {
    let mut value = Value::from(value);
    whole_as_integer(&mut value);
    value
}

fn option_json(option: &CommandOption) -> Value {
    let mut object = Map::new();
    object.insert("type".into(), option.kind.value().into());
    put_text(&mut object, "name", &option.name);
    put_text(&mut object, "description", &option.description);
    put(&mut object, "required", option.required.into());
    put(&mut object, "autocomplete", option.autocomplete.into());
    let choices = option.choices.iter().map(|(name, value)| {
        let mut choice = Map::new();
        put_text(&mut choice, "name", name);
        let value = match value {
            ChoiceValue::String(text) => Value::from(text.clone()),
            ChoiceValue::Integer(number) => Value::from(*number),
            ChoiceValue::Number(value) => number(*value),
        };
        put(&mut choice, "value", value);
        Value::Object(choice)
    });
    put(&mut object, "choices", choices.collect());
    put(
        &mut object,
        "options",
        option.options.iter().map(option_json).collect(),
    );
    if !option.channel_types.is_empty() {
        object.insert("channel_types".into(), {
            let types = option.channel_types.iter().map(|kind| kind.value());
            to_value(&types.collect::<Vec<_>>())
        });
    }
    if !option.file_types.is_empty() {
        put(&mut object, "file_types", to_value(&option.file_types));
    }
    for (key, value) in [
        ("min_value", option.min_value),
        ("max_value", option.max_value),
    ] {
        if let Some(value) = value {
            put(&mut object, key, number(value));
        }
    }
    for (key, value) in [
        ("min_length", option.min_length),
        ("max_length", option.max_length),
    ] {
        if let Some(value) = value {
            object.insert(key.into(), Value::from(value));
        }
    }
    sort_sets(&mut object);
    Value::Object(object)
}

fn option_chars(option: &CommandOption) -> usize {
    let choices: usize = option
        .choices
        .iter()
        .map(|(name, value)| match value {
            ChoiceValue::String(text) => name.longest() + text.chars().count(),
            _ => name.longest(),
        })
        .sum();
    option.name.longest()
        + option.description.longest()
        + choices
        + option.options.iter().map(option_chars).sum::<usize>()
}

/// Whether `c` may appear in a slash command or option name.
///
/// Discord's pattern is `^[-_\u02BC\p{L}\p{N}\p{sc=Deva}\p{sc=Thai}]{1,32}$`
/// with lowercase letters wherever a letter has a lowercase form. The
/// standard library has no General_Category lookup, so letters and
/// numbers are approximated with [`char::is_alphanumeric`]: the
/// Alphabetic and Numeric properties, which hold every `L*` and `N*`
/// character but also the Other_Alphabetic marks (such as the vowel signs
/// of Bengali or Tamil). Such a mark outside Devanagari and Thai passes
/// here and is rejected by Discord. The case rule is checked per
/// character: lowercasing the whole string can turn one capital letter
/// (such as U+0130) into two code points and compare wrongly, and
/// comparing with the lowercase form also catches titlecase letters
/// (such as U+01C5), which are neither upper- nor lowercase.
// discord: developers/interactions/application-commands.mdx, "Application
// Command Naming".
fn is_name_char(c: char) -> bool {
    let allowed = c.is_alphanumeric()
        || matches!(c, '-' | '_' | '\u{02BC}')
        || is_devanagari(c)
        || is_thai(c);
    allowed && c.to_lowercase().eq([c])
}

/// Whether `c` is in the Devanagari script (Unicode Script property).
fn is_devanagari(c: char) -> bool {
    matches!(c,
        '\u{0900}'..='\u{0950}'
        | '\u{0955}'..='\u{0963}'
        | '\u{0966}'..='\u{097F}'
        | '\u{A8E0}'..='\u{A8FF}'
        | '\u{11B00}'..='\u{11B09}')
}

/// Whether `c` is in the Thai script (Unicode Script property).
fn is_thai(c: char) -> bool {
    matches!(c, '\u{0E01}'..='\u{0E3A}' | '\u{0E40}'..='\u{0E5B}')
}

fn check_name(name: &Text, path: &str) -> Result<(), CommandError> {
    for text in name.localized.values().chain([&name.default]) {
        let length = text.chars().count();
        let valid = text.chars().all(is_name_char);
        if !(1..=NAME_MAX).contains(&length) || !valid {
            return Err(CommandError::new(
                path,
                "names are 1-32 lowercase letters, digits, '-' or '_'",
            ));
        }
    }
    check_locales(name, path)
}

fn check_description(description: &Text, path: &str) -> Result<(), CommandError> {
    for text in description.localized.values().chain([&description.default]) {
        if !(1..=DESCRIPTION_MAX).contains(&text.chars().count()) {
            return Err(CommandError::new(path, "descriptions are 1-100 characters"));
        }
    }
    check_locales(description, path)
}

/// The start of the translation keys of a command of `kind` (see
/// [`CommandSpec::localized`]): `cmd-` for slash commands, `user-cmd-`
/// for user menus, `msg-cmd-` for message menus and `entry-cmd-` for
/// entry points. Slash command keys use every name a slash command can
/// have after `cmd-`, so the other kinds need a prefix of their own to
/// never share a key with one.
pub fn localization_prefix(kind: CommandKind) -> &'static str {
    match kind {
        CommandKind::Slash => "cmd-",
        CommandKind::User => "user-cmd-",
        CommandKind::Message => "msg-cmd-",
        CommandKind::EntryPoint => "entry-cmd-",
    }
}

/// `text` as a part of a translation key: lowercase, with spaces turned
/// into `-` and every character other than an ASCII letter, digit, `-` or
/// `_` into `_` (Fluent keys are ASCII). `"Report user"` becomes
/// `report-user`. Different names can share a key part when they differ
/// only in such characters; give one of them its translations in code, with
/// [`CommandSpec::name_localization`] or [`CommandOption::choice_localized`].
pub fn localization_key(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            ' ' => '-',
            c if c.is_ascii_alphanumeric() || c == '-' || c == '_' => c.to_ascii_lowercase(),
            _ => '_',
        })
        .collect()
}

/// Sets the translation of `text` in `locale` from `key`, unless code set
/// one already.
fn translate(
    text: &mut Text,
    locale: &Locale,
    key: &str,
    lookup: &impl Fn(&Locale, &str) -> Option<String>,
) {
    if text.localized.contains_key(locale) {
        return;
    }
    if let Some(value) = lookup(locale, key) {
        text.localized.insert(locale.clone(), value);
    }
}

/// Translates one level of options under the key `path`.
fn localize_options(
    options: &mut [CommandOption],
    path: &str,
    locales: &[Locale],
    lookup: &impl Fn(&Locale, &str) -> Option<String>,
) {
    for option in options {
        let part = localization_key(&option.name.default);
        let own = if option.kind.is_subcommand() {
            format!("{path}-{part}")
        } else {
            format!("{path}-opt-{part}")
        };
        for locale in locales {
            translate(&mut option.name, locale, &format!("{own}-name"), lookup);
            translate(
                &mut option.description,
                locale,
                &format!("{own}-desc"),
                lookup,
            );
            for (name, value) in &mut option.choices {
                let value = match value {
                    ChoiceValue::String(text) => localization_key(text),
                    ChoiceValue::Integer(number) => number.to_string(),
                    ChoiceValue::Number(number) => localization_key(&number.to_string()),
                };
                translate(name, locale, &format!("{own}-choice-{value}"), lookup);
            }
        }
        localize_options(&mut option.options, &own, locales, lookup);
    }
}

fn check_locales(text: &Text, path: &str) -> Result<(), CommandError> {
    match text.localized.keys().find(|locale| !locale.is_supported()) {
        Some(_) => Err(CommandError::new(
            path,
            "a localization key is not a Discord locale",
        )),
        None => Ok(()),
    }
}

// discord: developers/reference.mdx, "File Type Filtering": up to 10
// values, each a group name or a dot-prefixed extension.
const FILE_TYPES_MAX: usize = 10;

/// Whether `kind` is a file type Discord accepts in `file_types`.
#[doc(hidden)]
pub fn is_file_type(kind: &str) -> bool {
    matches!(kind, "image" | "video" | "audio")
        || kind.strip_prefix('.').is_some_and(|extension| {
            !extension.is_empty()
                && extension
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        })
}

/// Checks one level of options; `depth` is 0 at the command, 1 inside a
/// subcommand or group, 2 inside a subcommand of a group.
fn check_options(options: &[CommandOption], parent: &str, depth: u8) -> Result<(), CommandError> {
    if options.len() > OPTIONS_MAX {
        return Err(CommandError::new(parent, "at most 25 options"));
    }
    let subcommands = options
        .iter()
        .filter(|option| option.kind.is_subcommand())
        .count();
    if subcommands != 0 && subcommands != options.len() {
        return Err(CommandError::new(
            parent,
            "subcommands and parameters cannot be mixed",
        ));
    }
    let mut names = HashSet::new();
    let mut optional_seen = false;
    for option in options {
        let path = format!("{parent} {}", option.name.default);
        if !names.insert(&option.name.default) {
            return Err(CommandError::new(&path, "option names must be unique"));
        }
        check_name(&option.name, &path)?;
        check_translated_names(option, options, &path)?;
        check_description(&option.description, &path)?;
        let nested_ok = match option.kind {
            OptionKind::SubCommandGroup => depth == 0,
            OptionKind::SubCommand => depth <= 1,
            _ => option.options.is_empty(),
        };
        if !nested_ok {
            return Err(CommandError::new(
                &path,
                "subcommands nest at most two levels",
            ));
        }
        if option.top_level_settings {
            return Err(CommandError::new(
                &path,
                "default permissions, contexts, installation types and the age restriction \
                 apply to a whole command; set them on the top-level command, not on a subcommand",
            ));
        }
        if option.kind == OptionKind::SubCommandGroup
            && option
                .options
                .iter()
                .any(|sub| sub.kind != OptionKind::SubCommand)
        {
            return Err(CommandError::new(&path, "a group holds only subcommands"));
        }
        // discord: developers/interactions/application-commands.mdx,
        // "Subcommands and Subcommand Groups": subcommands in a group are
        // "the only kind of nesting supported".
        if option.kind == OptionKind::SubCommand
            && option.options.iter().any(|sub| sub.kind.is_subcommand())
        {
            return Err(CommandError::new(
                &path,
                "a subcommand holds only parameters; subcommands nest as command, subcommand \
                 group and subcommand",
            ));
        }
        if !option.kind.is_subcommand() {
            if option.required && optional_seen {
                return Err(CommandError::new(&path, "required options must come first"));
            }
            optional_seen |= !option.required;
        }
        if option.choices.len() > CHOICES_MAX {
            return Err(CommandError::new(&path, "at most 25 choices"));
        }
        if option.file_types.len() > FILE_TYPES_MAX
            || !option.file_types.iter().all(|kind| is_file_type(kind))
        {
            return Err(CommandError::new(
                &path,
                "file types are at most 10 of image, video, audio or a dot-prefixed extension",
            ));
        }
        if option.autocomplete && !option.choices.is_empty() {
            return Err(CommandError::new(
                &path,
                "autocomplete cannot be used with choices",
            ));
        }
        check_kind_fields(option, &path)?;
        for (index, (name, value)) in option.choices.iter().enumerate() {
            let earlier = &option.choices[..index];
            if earlier
                .iter()
                .any(|(other, same)| other.default == name.default || same == value)
            {
                return Err(CommandError::new(
                    &path,
                    "two choices have the same name or value",
                ));
            }
            check_locales(name, &path)?;
            let texts = name.localized.values().chain([&name.default]);
            let long_value = matches!(value, ChoiceValue::String(text)
                if !(1..=CHOICE_TEXT_MAX).contains(&text.chars().count()));
            if long_value
                || texts
                    .into_iter()
                    .any(|text| !(1..=CHOICE_TEXT_MAX).contains(&text.chars().count()))
            {
                return Err(CommandError::new(
                    &path,
                    "choice names and values are 1-100 characters",
                ));
            }
        }
        check_options(&option.options, &path, depth + 1)?;
    }
    Ok(())
}

/// Checks that no translated name of `option` is the default name of another
/// option in `options`, or its name in the same language.
// discord: developers/interactions/application-commands.mdx, "Localization":
// localized option names "must be distinct from all other default option
// names of that command, as well as all other option names within that
// locale".
fn check_translated_names(
    option: &CommandOption,
    options: &[CommandOption],
    path: &str,
) -> Result<(), CommandError> {
    let others = || {
        options
            .iter()
            .filter(|other| other.name.default != option.name.default)
    };
    for (locale, text) in &option.name.localized {
        if others().any(|other| {
            other.name.default == *text || other.name.localized.get(locale) == Some(text)
        }) {
            return Err(CommandError::new(
                path,
                "a translated option name is also the name of another option, by default or in \
                 the same language",
            ));
        }
    }
    Ok(())
}

/// Checks that `option` sets only the fields its kind takes, with values
/// in range.
// discord: developers/interactions/application-commands.mdx, "Application
// Command Option Structure": the "Valid Option Types" column, the
// `min_length`/`max_length` ranges, and "Application Command Option
// Type" for the INTEGER and NUMBER ranges.
fn check_kind_fields(option: &CommandOption, path: &str) -> Result<(), CommandError> {
    let fail = |what| Err(CommandError::new(path, what));
    let kind = option.kind;
    let numeric = matches!(kind, OptionKind::Integer | OptionKind::Number);
    let takes_choices = numeric || kind == OptionKind::String;
    if !option.choices.is_empty() && !takes_choices {
        return fail("choices are only for string, integer and number options");
    }
    if option.autocomplete && !takes_choices {
        return fail("autocomplete is only for string, integer and number options");
    }
    for (_, value) in &option.choices {
        let fits = match (kind, value) {
            (OptionKind::String, ChoiceValue::String(_)) => true,
            (OptionKind::Integer, ChoiceValue::Integer(number)) => {
                number.unsigned_abs() <= INTEGER_MAX.unsigned_abs()
            }
            (OptionKind::Number, ChoiceValue::Number(number)) => number.abs() <= NUMBER_MAX,
            #[expect(
                clippy::cast_precision_loss,
                reason = "compared with 2^53, which converts exactly"
            )]
            (OptionKind::Number, ChoiceValue::Integer(number)) => {
                (*number as f64).abs() <= NUMBER_MAX
            }
            _ => false,
        };
        if !fits {
            return fail(
                "a choice's value must have the option's type: text for a string option, a \
                 whole number within ±(2^53 - 1) for an integer option, a number within \
                 ±2^53 for a number option",
            );
        }
    }
    let bounds = [option.min_value, option.max_value];
    if bounds.iter().any(Option::is_some) && !numeric {
        return fail("min_value and max_value are only for integer and number options");
    }
    for bound in bounds.into_iter().flatten() {
        let fits = if kind == OptionKind::Integer {
            #[expect(clippy::cast_precision_loss, reason = "2^53 - 1 converts exactly")]
            let limit = INTEGER_MAX as f64;
            bound.fract() == 0.0 && bound.abs() <= limit
        } else {
            bound.abs() <= NUMBER_MAX
        };
        if !fits {
            return fail(if kind == OptionKind::Integer {
                "an integer option's min_value and max_value are whole numbers within \
                 ±(2^53 - 1)"
            } else {
                "a number option's min_value and max_value are within ±2^53"
            });
        }
    }
    if let (Some(min), Some(max)) = (option.min_value, option.max_value)
        && min > max
    {
        return fail("min_value is larger than max_value");
    }
    let lengths = [option.min_length, option.max_length];
    if lengths.iter().any(Option::is_some) && kind != OptionKind::String {
        return fail("min_length and max_length are only for string options");
    }
    if option.min_length.is_some_and(|min| min > LENGTH_MAX) {
        return fail("min_length is 0-6000");
    }
    if option
        .max_length
        .is_some_and(|max| !(1..=LENGTH_MAX).contains(&max))
    {
        return fail("max_length is 1-6000");
    }
    if let (Some(min), Some(max)) = (option.min_length, option.max_length)
        && min > max
    {
        return fail("min_length is larger than max_length");
    }
    if !option.channel_types.is_empty() && kind != OptionKind::Channel {
        return fail("channel types are only for channel options");
    }
    if !option.file_types.is_empty() && kind != OptionKind::Attachment {
        return fail("file types are only for attachment options");
    }
    Ok(())
}

/// A command definition that breaks one of Discord's limits.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CommandError {
    /// The command and option names leading to the problem, space
    /// separated (`"ban reason"`).
    pub path: String,
    /// What is wrong.
    pub what: &'static str,
}

impl CommandError {
    fn new(path: &str, what: &'static str) -> Self {
        Self {
            path: path.to_owned(),
            what,
        }
    }
}

impl fmt::Display for CommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid command `{}`: {}", self.path, self.what)
    }
}

impl std::error::Error for CommandError {}

/// A command in normalized JSON form, as command sync compares it.
///
/// Built from a local [`CommandSpec`] or from a command Discord returned;
/// both normalize the same way, so equal values mean registering again
/// changes nothing. Server-assigned fields (IDs, version), defaults
/// (`nsfw: false`, `required: false`, empty lists and maps), translations
/// equal to the default text (Discord ignores
/// them) and `null` values are removed, and numbers with no
/// fraction are written as integers. Option and choice order is kept: it is
/// the order users see; the sets `contexts`, `integration_types` and
/// `channel_types` are sorted and deduplicated.
///
/// Two differences depend on where the command is registered, and command
/// sync applies them on top: [`guild_scoped`](Self::guild_scoped) for
/// guild commands, and
/// [`with_registered_defaults`](Self::with_registered_defaults) for a
/// command already registered.
#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedCommand {
    value: Value,
}

/// Top-level fields that matter for sync; everything else Discord returns
/// (IDs, version, `*_localized`, the deprecated `dm_permission`) does not.
const COMMAND_FIELDS: [&str; 11] = [
    "type",
    "name",
    "name_localizations",
    "description",
    "description_localizations",
    "options",
    "default_member_permissions",
    "contexts",
    "integration_types",
    "nsfw",
    "handler",
];

impl NormalizedCommand {
    /// Normalizes a command object: a [`CommandSpec`]'s JSON or one Discord
    /// returned.
    pub fn from_value(value: Value) -> Self {
        let Value::Object(mut object) = value else {
            return Self { value };
        };
        object.retain(|key, _| COMMAND_FIELDS.contains(&key.as_str()));
        object.entry("type").or_insert(Value::from(1));
        let mut value = Value::Object(object);
        clean(&mut value);
        Self { value }
    }

    /// The command's type.
    pub fn kind(&self) -> ApplicationCommandType {
        let kind = self.value.get("type").and_then(Value::as_i64);
        ApplicationCommandType::from_value(kind.unwrap_or(1))
    }

    /// The command name.
    pub fn name(&self) -> &str {
        self.value.get("name").and_then(Value::as_str).unwrap_or("")
    }

    /// The normalized JSON.
    pub fn as_value(&self) -> &Value {
        &self.value
    }

    /// The normalized JSON as text with sorted keys: stable across runs,
    /// for lock files and diffs.
    pub fn to_json(&self) -> String {
        self.value.to_string()
    }

    /// The command as a guild command: without `contexts` and
    /// `integration_types`.
    ///
    /// Discord uses both only for global commands (a guild command is
    /// used in its guild, through the server installation), so whatever
    /// a guild command holds for them has no effect and may differ from
    /// the local definition. Command sync compares and sends guild
    /// commands in this form.
    // discord: developers/interactions/application-commands.mdx,
    // "Application Command Object": `integration_types` and `contexts` are
    // "only for globally-scoped commands"; "Guild commands don't support
    // the `BOT_DM` interaction context."
    #[must_use]
    pub fn guild_scoped(&self) -> Self {
        let mut value = self.value.clone();
        if let Value::Object(object) = &mut value {
            object.remove("contexts");
            object.remove("integration_types");
        }
        Self { value }
    }

    /// The command with the fields it leaves to Discord's default taken
    /// from `registered`, the same command as Discord has it registered.
    ///
    /// This covers `integration_types`: a command created without it gets
    /// the installation types the application is configured for (`[0]`,
    /// server installation, for most bots). Leaving the field out of the local definition therefore means
    /// "whatever is registered": command sync compares and sends the
    /// registered value, so the command does not count as changed.
    /// To change the installation types of a registered command, set
    /// them explicitly with [`CommandSpec::integration_types`].
    // discord: developers/interactions/application-commands.mdx,
    // "Application Command Object": `integration_types` "Defaults to your
    // app's configured contexts".
    #[must_use]
    pub fn with_registered_defaults(&self, registered: &Self) -> Self {
        let mut value = self.value.clone();
        if let (Value::Object(object), Some(types)) =
            (&mut value, registered.value.get("integration_types"))
        {
            object
                .entry("integration_types")
                .or_insert_with(|| types.clone());
        }
        Self { value }
    }
}

/// Fields holding a set of numbers, whose order means nothing: sorted and
/// deduplicated, so a reordered list is not a change.
// discord: developers/interactions/application-commands.mdx: `contexts`,
// `integration_types` and an option's `channel_types` restrict where a
// command is shown; Discord may return them in another order.
const SET_FIELDS: [&str; 3] = ["contexts", "integration_types", "channel_types"];

/// Sorts and deduplicates the [`SET_FIELDS`] of `object`.
fn sort_sets(object: &mut Map<String, Value>) {
    for key in SET_FIELDS {
        if let Some(Value::Array(items)) = object.get_mut(key)
            && items.iter().all(Value::is_u64)
        {
            items.sort_by_key(|item| item.as_u64());
            items.dedup();
        }
    }
}

/// Removes defaults, `null`s and empty containers, and writes whole
/// numbers as integers, recursively.
fn clean(value: &mut Value) {
    match value {
        Value::Object(object) => {
            for child in object.values_mut() {
                clean(child);
            }
            drop_default_translations(object);
            sort_sets(object);
            object.retain(|key, child| kept(key, child));
        }
        Value::Array(items) => items.iter_mut().for_each(clean),
        Value::Number(_) => whole_as_integer(value),
        _ => {}
    }
}

/// Whether normalization keeps `value` under `key`: not `null`, not a
/// `false` flag, not an empty list or object, not an empty description.
fn kept(key: &str, value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(false) => !matches!(key, "nsfw" | "required" | "autocomplete"),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        Value::String(text) => !(key == "description" && text.is_empty()),
        _ => true,
    }
}

/// Writes a whole floating-point number up to 2^53 as an integer.
fn whole_as_integer(value: &mut Value) {
    // Up to 2^53, the range of a NUMBER option, every whole float
    // converts to an `i64` exactly.
    if let Value::Number(number) = value
        && let Some(float) = number.as_f64().filter(|_| number.is_f64())
        && float.fract() == 0.0
        && float.abs() <= 9_007_199_254_740_992.0
    {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "checked to be a whole number of at most 2^53"
        )]
        let whole = float as i64;
        *value = Value::from(whole);
    }
}

/// Removes the translations of `name` and `description` that equal the
/// default text.
// discord: developers/interactions/application-commands.mdx,
// "Localization": "Any localized values that are identical to the default
// will be ignored." It stores them, though, so both sides are compared without
// them. Tried on 2026-12-28: with only an `en-GB` translation, `en-US` gets the
// default text, as it does with an `en-US` entry equal to the default. The
// fallback between the two that "Locale fallbacks" describes does not happen.
fn drop_default_translations(object: &mut Map<String, Value>) {
    for (key, translations) in [
        ("name", "name_localizations"),
        ("description", "description_localizations"),
    ] {
        // Taken out while the default text is borrowed, then put back
        // with its key, so neither the text nor the key is copied.
        let Some((translations, mut localized)) = object.remove_entry(translations) else {
            continue;
        };
        if let (Some(Value::String(default)), Value::Object(localized)) =
            (object.get(key), &mut localized)
        {
            localized.retain(|_, text| text.as_str() != Some(default.as_str()));
        }
        object.insert(translations, localized);
    }
}

#[cfg(test)]
mod localize_tests {
    use super::*;

    #[test]
    fn translations_follow_the_command_structure_and_keep_code_ones() {
        let spec = CommandSpec::slash("tag", "Manage tags")
            .option(
                CommandOption::new(OptionKind::SubCommand, "add", "Add a tag").option(
                    CommandOption::new(OptionKind::String, "color", "Its color")
                        .choice("Red", ChoiceValue::String("red".into()))
                        .choice("Dark Blue", ChoiceValue::String("dark blue".into())),
                ),
            )
            .name_localization(Locale::Fr, "etiquette");
        let keys = std::cell::RefCell::new(Vec::new());
        let spec = spec.localized(&[Locale::Fr], |locale, key| {
            keys.borrow_mut().push(key.to_owned());
            Some(format!("{locale}:{key}"))
        });
        let json = spec.normalized();
        let json = json.as_value();
        assert_eq!(json["name_localizations"]["fr"], "etiquette", "code wins");
        assert_eq!(json["description_localizations"]["fr"], "fr:cmd-tag-desc");
        let add = &json["options"][0];
        assert_eq!(add["name_localizations"]["fr"], "fr:cmd-tag-add-name");
        let color = &add["options"][0];
        assert_eq!(
            color["description_localizations"]["fr"],
            "fr:cmd-tag-add-opt-color-desc"
        );
        assert_eq!(
            color["choices"][1]["name_localizations"]["fr"],
            "fr:cmd-tag-add-opt-color-choice-dark-blue"
        );
        assert!(
            !keys.borrow().contains(&"cmd-tag-name".to_owned()),
            "not looked up"
        );
    }

    #[test]
    fn menus_have_only_a_name_and_keys_are_ascii() {
        let menu = CommandSpec::user("Report user").localized(&[Locale::De], |_, key| {
            (key == "user-cmd-report-user-name").then(|| "Melden".to_owned())
        });
        assert_eq!(
            menu.normalized().as_value()["name_localizations"]["de"],
            "Melden"
        );
        assert_eq!(localization_key("Über Ä"), "_ber-_");
    }

    #[test]
    fn commands_of_different_kinds_never_share_keys() {
        let lookup = |_: &Locale, key: &str| Some(key.to_owned());
        let name = |spec: CommandSpec| {
            spec.localized(&[Locale::De], lookup)
                .normalized()
                .as_value()["name_localizations"]["de"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let keys = [
            name(CommandSpec::slash("report", "Report something")),
            name(CommandSpec::user("Report")),
            name(CommandSpec::message("Report")),
            name(CommandSpec::entry_point("Report", "Open the app")),
        ];
        assert_eq!(
            keys,
            [
                "cmd-report-name",
                "user-cmd-report-name",
                "msg-cmd-report-name",
                "entry-cmd-report-name"
            ]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ban() -> CommandSpec {
        CommandSpec::slash("ban", "Ban a member")
            .option(CommandOption::new(OptionKind::User, "member", "Who").required())
            .option(
                CommandOption::new(OptionKind::Integer, "days", "Delete messages")
                    .value_range(Some(0.0), Some(7.0)),
            )
            .name_localization(Locale::EnGb, "ban-member")
    }

    #[test]
    fn kinds_match_discords_types_both_ways() {
        for value in 1..=4 {
            let sent = ApplicationCommandType::from_value(value);
            let kind = CommandKind::from_type(sent).unwrap();
            assert_eq!(i64::from(kind.value()), value);
            assert_eq!(ApplicationCommandType::from(kind), sent);
        }
        for value in 1..=11 {
            let sent = ApplicationCommandOptionType::from_value(value);
            let kind = OptionKind::from_type(sent).unwrap();
            assert_eq!(i64::from(kind.value()), value);
            assert_eq!(ApplicationCommandOptionType::from(kind), sent);
        }
        assert!(CommandKind::from_type(ApplicationCommandType::from_value(99)).is_none());
        assert!(OptionKind::from_type(ApplicationCommandOptionType::from_value(99)).is_none());
    }

    #[test]
    fn flag_setters_with_a_condition_match_the_plain_ones() {
        let option = || CommandOption::new(OptionKind::String, "reason", "Why");
        assert_eq!(option().required_if(true), option().required());
        assert_eq!(option().required().required_if(false), option());
        assert_eq!(option().required().optional_if(true), option().optional());
        assert_eq!(option().optional_if(false), option().required());
        assert_eq!(option().autocomplete_if(true), option().autocomplete());
        assert_eq!(option().autocomplete().autocomplete_if(false), option());
        let spec = || CommandSpec::slash("info", "Show info");
        assert_eq!(spec().nsfw_if(true), spec().nsfw());
        assert_eq!(spec().nsfw().nsfw_if(false), spec());
    }

    #[test]
    fn entry_points_carry_their_handler_and_take_no_options() {
        let launch = CommandSpec::entry_point("Launch", "Open the game");
        assert_eq!(launch.validate(), Ok(()));
        let value = launch.normalized();
        assert_eq!(value.kind(), ApplicationCommandType::PrimaryEntryPoint);
        assert_eq!(value.as_value()["handler"], 1);
        let by_discord = CommandSpec::entry_point("Launch", "Open the game")
            .handler(ApplicationCommandHandler::DiscordLaunchActivity);
        assert_eq!(by_discord.normalized().as_value()["handler"], 2);
        assert!(
            CommandSpec::entry_point("Launch", "").validate().is_err(),
            "the description is required"
        );
        let with_option = CommandSpec::entry_point("Launch", "Open the game")
            .option(CommandOption::new(OptionKind::String, "mode", "Game mode"));
        assert!(with_option.validate().is_err());
        assert!(
            CommandSpec::slash("ban", "Ban a member")
                .handler(ApplicationCommandHandler::AppHandler)
                .normalized()
                .as_value()
                .get("handler")
                .is_none(),
            "only entry points have a handler"
        );
    }

    #[test]
    fn a_valid_command_passes_and_broken_ones_name_the_problem() {
        assert_eq!(ban().validate(), Ok(()));
        let error = |spec: CommandSpec| spec.validate().unwrap_err();
        assert_eq!(error(CommandSpec::slash("Ban", "x")).path, "Ban");
        assert_eq!(error(CommandSpec::slash("Über", "x")).path, "Über");
        assert_eq!(CommandSpec::slash("info", "x").validate(), Ok(()));
        assert_eq!(CommandSpec::slash("don\u{02BC}t", "x").validate(), Ok(()));
        // A titlecase letter has a lowercase form, so it is not allowed.
        assert!(CommandSpec::slash("\u{01C5}a", "x").validate().is_err());
        assert_eq!(CommandSpec::slash("\u{01C6}a", "x").validate(), Ok(()));
        // Devanagari and Thai marks are allowed; the Thai currency sign,
        // of the Common script, is not.
        assert_eq!(
            CommandSpec::slash("\u{0928}\u{092E}\u{0938}\u{094D}\u{0924}\u{0947}", "x").validate(),
            Ok(())
        );
        assert_eq!(
            CommandSpec::slash("\u{0E2A}\u{0E27}\u{0E31}\u{0E2A}\u{0E14}\u{0E35}", "x").validate(),
            Ok(())
        );
        assert!(CommandSpec::slash("\u{0E3F}", "x").validate().is_err());
        assert_eq!(CommandSpec::user("Report user").validate(), Ok(()));
        assert!(
            error(CommandSpec::slash("x", ""))
                .what
                .contains("descriptions")
        );
        let late_required = CommandSpec::slash("x", "x")
            .option(CommandOption::new(OptionKind::String, "a", "a"))
            .option(CommandOption::new(OptionKind::String, "b", "b").required());
        assert_eq!(error(late_required).path, "x b");
        let mixed = CommandSpec::slash("x", "x")
            .option(CommandOption::new(OptionKind::SubCommand, "a", "a"))
            .option(CommandOption::new(OptionKind::String, "b", "b"));
        assert!(error(mixed).what.contains("mixed"));
        assert!(
            error(ban().name_localization(Locale::from_value("xx-YY"), "y"))
                .what
                .contains("locale")
        );
        let both = CommandOption::new(OptionKind::String, "a", "a")
            .autocomplete()
            .choice("x", ChoiceValue::String("x".into()));
        assert!(
            error(CommandSpec::slash("x", "x").option(both))
                .what
                .contains("autocomplete")
        );
    }

    #[test]
    fn local_and_remote_forms_normalize_alike() {
        let remote = serde_json::json!({
            "id": "1", "application_id": "2", "version": "3", "type": 1,
            "name": "ban", "name_localizations": {"en-GB": "ban-member"},
            "description": "Ban a member", "description_localizations": null,
            "default_member_permissions": null, "dm_permission": true, "nsfw": false,
            "integration_types": [0], "contexts": null,
            "options": [
                {"type": 6, "name": "member", "description": "Who", "required": true},
                {"type": 4, "name": "days", "description": "Delete messages",
                 "min_value": 0, "max_value": 7}
            ]
        });
        let remote = NormalizedCommand::from_value(remote);
        assert_ne!(
            remote,
            ban().normalized(),
            "Discord filled in the installation"
        );
        assert_eq!(ban().normalized().with_registered_defaults(&remote), remote);
        let renamed = ban().option(CommandOption::new(OptionKind::Boolean, "silent", "Quietly"));
        let nested = CommandSpec::slash("mod", "Moderation").option(ban().into_option());
        assert_eq!(nested.validate(), Ok(()));
        assert!(nested.normalized().to_json().contains(r#""type":1"#));
        let grouped = CommandSpec::slash("admin", "Admin").option(nested.into_option());
        assert_eq!(grouped.validate(), Ok(()));
        assert!(grouped.normalized().to_json().contains(r#""type":2"#));
        assert_ne!(renamed.normalized(), ban().normalized());
        assert_eq!(ban().normalized().name(), "ban");
    }

    #[test]
    fn a_subcommand_holds_no_subcommands() {
        let option = |kind, name: &str| CommandOption::new(kind, name, "Text");
        for inner in [OptionKind::SubCommand, OptionKind::SubCommandGroup] {
            let outer = option(OptionKind::SubCommand, "outer").option(option(inner, "inner"));
            let error = CommandSpec::slash("mod", "Moderation")
                .option(outer)
                .validate()
                .unwrap_err();
            assert_eq!(error.path, "mod outer");
            assert!(error.what.contains("group"), "{error}");
        }
    }

    #[test]
    fn subcommands_cannot_carry_top_level_settings() {
        let settings: [fn(CommandSpec) -> CommandSpec; 5] = [
            |spec| spec.default_member_permissions(Permissions::BAN_MEMBERS),
            |spec| spec.contexts([InteractionContextType::Guild]),
            |spec| spec.integration_types([ApplicationIntegrationType::UserInstall]),
            CommandSpec::nsfw,
            |spec| spec.default_member_permissions(Permissions::empty()),
        ];
        for setting in settings {
            let sub = setting(CommandSpec::slash("ban", "Ban a member"));
            assert!(sub.has_top_level_settings());
            let parent = CommandSpec::slash("mod", "Moderation").option(sub.clone().into_option());
            let error = parent.validate().unwrap_err();
            assert_eq!(error.path, "mod ban");
            assert!(error.what.contains("top-level"), "{error}");
            // Two levels down, inside a group, too.
            let group = CommandSpec::slash("admin", "Admin").option(
                CommandSpec::slash("mod", "Moderation")
                    .option(sub.into_option())
                    .into_option(),
            );
            assert_eq!(group.validate().unwrap_err().path, "admin mod ban");
        }
        let plain = CommandSpec::slash("mod", "Moderation")
            .option(CommandSpec::slash("ban", "Ban a member").into_option())
            .default_member_permissions(Permissions::BAN_MEMBERS);
        assert_eq!(plain.validate(), Ok(()));
    }

    #[test]
    fn translations_equal_to_the_default_are_left_out() {
        // discord: developers/interactions/application-commands.mdx,
        // "Localization": localized values identical to the default are
        // ignored, so Discord never returns them.
        let local = CommandSpec::slash("ping", "Check the bot")
            .name_localization(Locale::EnGb, "ping")
            .name_localization(Locale::De, "pingen")
            .description_localization(Locale::EnGb, "Check the bot")
            .option(
                CommandOption::string("color", "Color")
                    .name_localization(Locale::EnUs, "color")
                    .description_localization(Locale::De, "Farbe")
                    .choice("Red", ChoiceValue::String("red".into()))
                    .required(),
            );
        let local = local.normalized();
        let remote = NormalizedCommand::from_value(serde_json::json!({
            "id": "1", "type": 1, "name": "ping", "description": "Check the bot",
            "name_localizations": {"de": "pingen"}, "description_localizations": null,
            "options": [{"type": 3, "name": "color", "description": "Color", "required": true,
                "description_localizations": {"de": "Farbe"},
                "choices": [{"name": "Red", "value": "red"}]}]
        }));
        assert_eq!(local, remote);
        assert!(!local.to_json().contains("en-GB"), "{}", local.to_json());
    }

    #[test]
    fn normalized_specs_are_already_clean() {
        // The builder leaves out what normalization would remove; running
        // the normalization over its output again must change nothing.
        let spec = CommandSpec::slash("admin", "")
            .description_localization(Locale::De, "Verwaltung")
            .description_localization(Locale::Fr, "")
            .name_localization(Locale::De, "admin")
            .nsfw()
            .contexts([InteractionContextType::Guild])
            .option(
                CommandSpec::slash("roll", "Roll")
                    .option(
                        CommandOption::number("n", "A number")
                            .value_range(Some(0.0), Some(2.5))
                            .required(),
                    )
                    .option(
                        CommandOption::new(OptionKind::Integer, "times", "How often")
                            .choice("One", ChoiceValue::Integer(1))
                            .choice("Half", ChoiceValue::Number(0.5))
                            .choice("Two", ChoiceValue::Number(2.0)),
                    )
                    .option(CommandOption::channel("where", "Where").channel_types([
                        ChannelType::GuildAnnouncement,
                        ChannelType::GuildText,
                        ChannelType::GuildAnnouncement,
                    ]))
                    .option(CommandOption::string("query", "Query").autocomplete())
                    .into_option(),
            );
        let normalized = spec.normalized();
        assert_eq!(
            NormalizedCommand::from_value(normalized.as_value().clone()),
            normalized
        );
        let json = normalized.to_json();
        assert!(!json.contains(r#""description":"""#), "{json}");
        assert!(
            json.contains(r#""description_localizations":{"de":"Verwaltung"}"#),
            "{json}"
        );
        assert!(!json.contains("name_localizations"), "{json}");
        assert!(
            json.contains(r#""min_value":0"#) && json.contains(r#""max_value":2.5"#),
            "{json}"
        );
        assert!(
            json.contains(r#""value":2}"#) && json.contains(r#""value":0.5}"#),
            "{json}"
        );
        assert!(json.contains(r#""channel_types":[0,5]"#), "{json}");
        assert!(
            json.contains(r#""autocomplete":true"#) && json.contains(r#""nsfw":true"#),
            "{json}"
        );
        assert!(
            !json.contains("false") && !json.contains("[]") && !json.contains("{}"),
            "{json}"
        );
    }

    #[test]
    fn sets_compare_in_any_order_and_guild_commands_without_global_fields() {
        let local = CommandSpec::slash("ping", "Check the bot")
            .contexts([
                InteractionContextType::PrivateChannel,
                InteractionContextType::Guild,
                InteractionContextType::Guild,
            ])
            .integration_types([
                ApplicationIntegrationType::UserInstall,
                ApplicationIntegrationType::GuildInstall,
            ])
            .option(
                CommandOption::channel("where", "Where")
                    .channel_types([ChannelType::GuildAnnouncement, ChannelType::GuildText]),
            );
        let remote = NormalizedCommand::from_value(serde_json::json!({
            "id": "1", "type": 1, "name": "ping", "description": "Check the bot",
            "contexts": [0, 2], "integration_types": [0, 1],
            "options": [{"type": 7, "name": "where", "description": "Where",
                "channel_types": [0, 5]}]
        }));
        assert_eq!(local.normalized(), remote);

        let guild = NormalizedCommand::from_value(serde_json::json!({
            "id": "1", "type": 1, "name": "ping", "description": "Check the bot",
            "contexts": [0, 1, 2], "integration_types": [0],
            "options": [{"type": 7, "name": "where", "description": "Where",
                "channel_types": [0, 5]}]
        }));
        assert_ne!(local.normalized(), guild);
        assert_eq!(local.normalized().guild_scoped(), guild.guild_scoped());
        assert!(!guild.guild_scoped().to_json().contains("contexts"));
    }

    #[test]
    fn missing_installation_types_take_the_registered_ones() {
        let local = CommandSpec::slash("ping", "Check the bot").normalized();
        let registered = NormalizedCommand::from_value(serde_json::json!({
            "id": "1", "type": 1, "name": "ping", "description": "Check the bot",
            "integration_types": [0, 1]
        }));
        assert_ne!(local, registered);
        assert_eq!(local.with_registered_defaults(&registered), registered);
        let server_only = CommandSpec::slash("ping", "Check the bot")
            .integration_types([ApplicationIntegrationType::GuildInstall])
            .normalized();
        assert_ne!(
            server_only.with_registered_defaults(&registered),
            registered,
            "a value set in code is kept"
        );
        assert!(server_only.to_json().contains(r#""integration_types":[0]"#));
    }

    #[test]
    fn whole_numbers_up_to_two_to_the_53_are_written_as_integers() {
        let spec = CommandSpec::slash("roll", "Roll").option(
            CommandOption::number("n", "A number").value_range(
                Some(-9_007_199_254_740_992.0),
                Some(9_007_199_254_740_992.0),
            ),
        );
        let json = spec.normalized().to_json();
        assert!(
            json.contains(r#""max_value":9007199254740992"#)
                && json.contains(r#""min_value":-9007199254740992"#),
            "{json}"
        );
    }

    #[test]
    fn option_fields_must_fit_the_option_kind() {
        let with = |option: CommandOption| {
            CommandSpec::slash("x", "x")
                .option(option)
                .validate()
                .map_err(|error| error.what)
        };
        let fails = |option: CommandOption, part: &str| {
            let what = with(option).unwrap_err();
            assert!(what.contains(part), "`{what}` should mention `{part}`");
        };
        let string = || CommandOption::string("a", "a");
        let integer = || CommandOption::integer("a", "a");
        let number = || CommandOption::number("a", "a");

        // Choices: only on string, integer and number options, and with a
        // value of the option's type.
        fails(
            CommandOption::user("a", "a").choice("x", ChoiceValue::String("x".into())),
            "choices are only",
        );
        fails(string().choice("x", ChoiceValue::Integer(1)), "type");
        fails(integer().choice("x", ChoiceValue::Number(1.5)), "type");
        fails(integer().choice("x", ChoiceValue::Integer(1 << 53)), "type");
        assert_eq!(
            with(integer().choice("x", ChoiceValue::Integer(INTEGER_MAX))),
            Ok(())
        );
        assert_eq!(with(number().choice("x", ChoiceValue::Integer(2))), Ok(()));
        fails(
            CommandOption::boolean("a", "a").autocomplete(),
            "autocomplete",
        );
        let mut bad_locale = string().choice("Red", ChoiceValue::String("red".into()));
        bad_locale.choices[0]
            .0
            .localized
            .insert(Locale::from_value("xx"), "Rot".into());
        fails(bad_locale, "locale");

        // Bounds: numbers only, whole on integers, in order and in range.
        fails(string().min_value(1.0), "min_value");
        fails(integer().min_value(1.5), "whole");
        fails(integer().max_value(9_007_199_254_740_992.0), "whole");
        fails(number().max_value(1e300), "2^53");
        fails(integer().value_range(Some(5.0), Some(1.0)), "larger");
        assert_eq!(with(number().value_range(Some(-0.5), Some(0.5))), Ok(()));

        // Lengths: strings only, 0-6000 and 1-6000, in order.
        fails(integer().max_length(5), "min_length and max_length");
        fails(string().min_length(6001), "min_length is 0-6000");
        fails(string().max_length(0), "max_length is 1-6000");
        fails(string().length_range(Some(10), Some(5)), "larger");
        assert_eq!(with(string().length_range(Some(0), Some(6000))), Ok(()));

        fails(
            string().channel_types([ChannelType::GuildText]),
            "channel types",
        );
        fails(string().file_types(["image"]), "file types");
    }

    #[test]
    fn menu_and_entry_point_translations_are_at_most_32_characters() {
        let long = "x".repeat(33);
        assert!(
            CommandSpec::message("Report")
                .name_localization(Locale::De, long.as_str())
                .validate()
                .is_err()
        );
        assert!(
            CommandSpec::entry_point("Launch", "Open the game")
                .name_localization(Locale::De, long.as_str())
                .validate()
                .is_err()
        );
        assert_eq!(
            CommandSpec::user("Report")
                .name_localization(Locale::De, "Melden")
                .validate(),
            Ok(())
        );
    }

    #[test]
    fn file_types_are_sent_and_checked() {
        let option = |types: &[&str]| {
            CommandSpec::slash("upload", "Uploads a file").option(
                CommandOption::new(OptionKind::Attachment, "file", "The file")
                    .file_types(types.iter().copied()),
            )
        };
        let spec = option(&["image", ".pdf"]);
        assert_eq!(spec.validate(), Ok(()));
        assert!(
            spec.normalized()
                .to_json()
                .contains(r#""file_types":["image",".pdf"]"#)
        );
        assert!(!option(&[]).normalized().to_json().contains("file_types"));
        // Discord keeps them in lower case, so both are the same command.
        assert_eq!(option(&["image", ".PDF"]), spec);
        assert!(option(&["image/png"]).validate().is_err());
        assert!(option(&["pdf"]).validate().is_err());
        assert!(option(&[".a"; 11]).validate().is_err());
    }

    #[test]
    fn translated_option_names_differ_from_the_other_options() {
        let command = |first: CommandOption, second: CommandOption| {
            CommandSpec::slash("move", "Moves")
                .option(first)
                .option(second)
                .validate()
        };
        let from = || CommandOption::string("from", "From where");
        let to = || CommandOption::string("to", "To where");
        assert!(
            command(
                from().name_localization(Locale::De, "von"),
                to().name_localization(Locale::De, "nach"),
            )
            .is_ok()
        );
        // The same text in two languages is fine.
        assert!(
            command(
                from().name_localization(Locale::De, "ort"),
                to().name_localization(Locale::Fr, "ort"),
            )
            .is_ok()
        );
        for (first, second) in [
            (from().name_localization(Locale::De, "to"), to()),
            (from(), to().name_localization(Locale::De, "from")),
            (
                from().name_localization(Locale::De, "ort"),
                to().name_localization(Locale::De, "ort"),
            ),
        ] {
            let error = command(first, second).unwrap_err().to_string();
            assert!(error.contains("translated option name"), "{error}");
        }
    }

    #[test]
    fn choices_take_translations_in_code() {
        let spec = CommandSpec::slash("paint", "Paints").option(
            CommandOption::string("color", "Which").choice_localized(
                "Red",
                ChoiceValue::String("red".into()),
                [(Locale::De, "Rot")],
            ),
        );
        let json = spec.normalized();
        let choice = &json.as_value()["options"][0]["choices"][0];
        assert_eq!(choice["name_localizations"]["de"], "Rot");
        assert_eq!(choice["value"], "red");
    }
}
