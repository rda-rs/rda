//! Reading the options of a command.

use std::borrow::Cow;
use std::fmt;

use rda_base::rt::BoxFuture;
use rda_model::command::{CommandOption, OptionKind};
use rda_model::id::{AttachmentId, ChannelId, GenericId, GuildId, Id, RoleId, UserId};
use rda_model::interaction::{CommandData, CommandDataOption, Parsed};
use rda_model::raw::RawValue;

use super::super::IncomingInteraction;
use super::super::autocomplete::{AutocompleteCtx, Suggestion};
use super::super::ctx::GUILD_ONLY;
use super::super::resolved::Resolved;
use super::Focused;
use crate::error::{Error, Result};

/// A type a slash command option can be read as.
///
/// Implemented for `String`, the integer types, `f64`, `bool`, user,
/// channel, role, mentionable and attachment IDs, the objects those IDs
/// name (see [`resolved`](crate::interaction::resolved): users, members, roles,
/// channels and attachments), types read from the text of a STRING option
/// (`Duration`, `MessageLink`, `AnyEmoji` and others), and `Option<T>` of
/// these (an optional option).
///
/// A type made from the option's value alone implements
/// [`from_value`](Self::from_value). A type that needs the objects
/// Discord sent along (the interaction's resolved data) also implements
/// [`from_resolved`](Self::from_resolved), which is what
/// [`Options::get`] calls.
pub trait SlashOption: Sized {
    /// The option's type.
    const KIND: OptionKind;
    /// Whether the user must give it.
    const REQUIRED: bool = true;

    /// Reads the value Discord sent (`None` when the user left it out).
    ///
    /// # Errors
    ///
    /// A [`OptionError`] when the value is missing or has the wrong type.
    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError>;

    /// Reads the value Discord sent together with the interaction's
    /// `resolved` data, for types that turn an ID into the object it
    /// names. [`Options::get`] and [`Options::partial`] call this. The
    /// default calls [`from_value`](Self::from_value).
    ///
    /// # Errors
    ///
    /// A [`OptionError`] when the value is missing, has the wrong type or
    /// names an object the interaction holds no data for; see
    /// [`OptionErrorKind`] for which errors are shown to the user.
    fn from_resolved(
        value: Option<&RawValue>,
        resolved: &Resolved<'_>,
    ) -> Result<Self, OptionError> {
        let _ = resolved;
        Self::from_value(value)
    }

    /// The option's definition, for the command's [`CommandSpec`].
    ///
    /// [`CommandSpec`]: super::CommandSpec
    fn option(name: &str, description: &str) -> CommandOption {
        let option = CommandOption::new(Self::KIND, name, description);
        if Self::REQUIRED {
            option.required()
        } else {
            option
        }
    }
}

/// A group of options read together: a struct whose fields are options.
/// Derive it with `#[derive(rda::Args)]`; as a command parameter its
/// options are flattened into the command's.
pub trait Args: Sized {
    /// The fields' option definitions, in order.
    fn options() -> Vec<CommandOption>;

    /// Reads every field.
    ///
    /// # Errors
    ///
    /// Those of [`Options::get`]: an internal [`Error`] when an option is
    /// missing or mistyped, a user error when its value cannot be used.
    fn read(options: &Options<'_>) -> Result<Self>;

    /// Suggestions for `focused` if one of the fields completes it.
    fn complete<'a>(
        ctx: &'a AutocompleteCtx,
        focused: &'a Focused,
    ) -> Option<BoxFuture<'a, Result<Vec<Suggestion>>>> {
        let _ = (ctx, focused);
        None
    }

    /// Whether the field option `option` opted out of the built-in checks
    /// on autocomplete (`#[option(autocomplete = f, checks = false)]`;
    /// see [`Command::autocomplete_checks_at`]). Default: `false`.
    ///
    /// [`Command::autocomplete_checks_at`]: super::Command::autocomplete_checks_at
    fn autocomplete_unchecked(option: &str) -> bool {
        let _ = option;
        false
    }
}

/// An option that could not be read. Its [`kind`](Self::kind) says
/// whether the code is at fault or the user, see [`OptionErrorKind`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct OptionError {
    /// The option's name (empty until [`Options::get`] fills it in).
    pub name: String,
    /// What was wrong, as the end of a sentence about the option
    /// ("is missing", "is not a member of this server.").
    pub what: Cow<'static, str>,
    /// Who is at fault, and how the error reaches the user.
    pub kind: OptionErrorKind,
    /// The key of the framework text that translates `what`, for a value
    /// RDA itself refuses (such as a malformed duration).
    text: Option<&'static str>,
}

/// The kind of an [`OptionError`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OptionErrorKind {
    /// The option is missing or has an unexpected type: the registered
    /// command and the code disagree. An internal error; the user reads that
    /// the command was changed and to try again in a moment.
    Mismatch,
    /// The option needs a server and the command was used outside one,
    /// such as a [`Member`](crate::interaction::resolved::Member) in a DM. A user
    /// error ("This only works in a server."); `Option<T>` reads as
    /// `None`.
    OutsideGuild,
    /// The option names something the interaction has no data for, such
    /// as a user who is not a member of the server. A user error;
    /// `Option<T>` reads as `None`.
    Unavailable,
    /// The user gave a value the option does not accept, such as a file
    /// of the wrong type. A user error, also for `Option<T>`.
    Invalid,
}

impl OptionError {
    /// A [`Mismatch`](OptionErrorKind::Mismatch) error: the option `what`
    /// ("is not one of the choices").
    pub fn new(what: impl Into<Cow<'static, str>>) -> Self {
        Self::of(OptionErrorKind::Mismatch, what)
    }

    /// An [`OutsideGuild`](OptionErrorKind::OutsideGuild) error.
    pub fn outside_guild() -> Self {
        Self::of(OptionErrorKind::OutsideGuild, "only works in a server.")
    }

    /// An [`Unavailable`](OptionErrorKind::Unavailable) error; `what` is
    /// shown to the user after the option's name.
    pub fn unavailable(what: impl Into<Cow<'static, str>>) -> Self {
        Self::of(OptionErrorKind::Unavailable, what)
    }

    /// An [`Invalid`](OptionErrorKind::Invalid) error; `what` is shown to
    /// the user after the option's name.
    pub fn invalid(what: impl Into<Cow<'static, str>>) -> Self {
        Self::of(OptionErrorKind::Invalid, what)
    }

    fn of(kind: OptionErrorKind, what: impl Into<Cow<'static, str>>) -> Self {
        Self {
            name: String::new(),
            what: what.into(),
            kind,
            text: None,
        }
    }

    /// An [`Invalid`](OptionErrorKind::Invalid) error whose text is the
    /// framework text `key`, with the option's name as `$option`.
    pub(crate) fn invalid_text(key: &'static str, what: impl Into<Cow<'static, str>>) -> Self {
        Self::invalid(what).translated(key)
    }

    /// Gives the error the framework text `key`, with the option's name as
    /// `$option`.
    pub(crate) fn translated(mut self, key: &'static str) -> Self {
        self.text = Some(key);
        self
    }

    /// Whether an optional option reads as `None` instead of failing.
    fn means_absent(&self) -> bool {
        matches!(
            self.kind,
            OptionErrorKind::OutsideGuild | OptionErrorKind::Unavailable
        )
    }

    /// The error a handler sees for the option `name`.
    pub(crate) fn into_error_of(mut self, name: &str) -> Error {
        self.name = name.to_owned();
        self.into_error()
    }

    /// The error a handler sees: internal for a mismatch, a user error
    /// otherwise.
    pub(super) fn into_error(self) -> Error {
        match self.kind {
            OptionErrorKind::OutsideGuild => Error::user_text(crate::texts::GUILD_ONLY, GUILD_ONLY),
            OptionErrorKind::Invalid | OptionErrorKind::Unavailable if self.text.is_some() => {
                let english = self.to_string();
                let key = self.text.unwrap_or_default();
                Error::user_text_with(
                    key,
                    &english,
                    vec![("option", crate::texts::Value::Text(self.name))],
                )
            }
            OptionErrorKind::Unavailable | OptionErrorKind::Invalid => {
                Error::user(self.to_string())
            }
            OptionErrorKind::Mismatch => Error::from(self).outdated_command(),
        }
    }
}

impl fmt::Display for OptionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            OptionErrorKind::Mismatch => write!(
                f,
                "option `{}` {}; is the registered command out of date?",
                self.name, self.what
            ),
            _ => write!(f, "`{}` {}", self.name, self.what),
        }
    }
}

impl std::error::Error for OptionError {}

fn wrong(what: &'static str) -> OptionError {
    OptionError::new(what)
}

pub(super) fn required(value: Option<&RawValue>) -> Result<&RawValue, OptionError> {
    value.ok_or_else(|| wrong("is missing"))
}

impl SlashOption for String {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Ok(text.to_owned())
    }
}

impl SlashOption for i64 {
    const KIND: OptionKind = OptionKind::Integer;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        required(value)?
            .as_i64()
            .ok_or_else(|| wrong("is not a whole number"))
    }
}

impl SlashOption for f64 {
    const KIND: OptionKind = OptionKind::Number;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        match required(value)? {
            RawValue::Float(number) => Ok(*number),
            #[expect(clippy::cast_precision_loss, reason = "Discord numbers are doubles")]
            RawValue::Int(number) => Ok(*number as f64),
            _ => Err(wrong("is not a number")),
        }
    }
}

impl SlashOption for bool {
    const KIND: OptionKind = OptionKind::Boolean;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        match required(value)? {
            RawValue::Bool(value) => Ok(*value),
            _ => Err(wrong("is not true or false")),
        }
    }
}

macro_rules! narrow_integer {
    ($($type:ty),* $(,)?) => {$(
        /// Read as `i64` and checked to fit.
        impl SlashOption for $type {
            const KIND: OptionKind = OptionKind::Integer;

            fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
                let number = i64::from_value(value)?;
                <$type>::try_from(number).map_err(|_| wrong("is out of range"))
            }

            /// Limited to the type's range, so Discord rejects other
            /// values before the bot sees them.
            fn option(name: &str, description: &str) -> CommandOption {
                // discord: developers/interactions/application-commands.mdx,
                // "Application Command Option Type": INTEGER options take
                // values from -(2^53 - 1) to 2^53 - 1.
                #[allow(clippy::cast_precision_loss, reason = "2^53 - 1 converts exactly")]
                const LIMIT: f64 = rda_model::command::INTEGER_MAX as f64;
                #[allow(clippy::cast_precision_loss, reason = "only 64-bit limits lose precision, and they are clamped to Discord's range")]
                let range = ((<$type>::MIN as f64).max(-LIMIT), (<$type>::MAX as f64).min(LIMIT));
                CommandOption::new(OptionKind::Integer, name, description)
                    .required()
                    .value_range(Some(range.0), Some(range.1))
            }
        }
    )*};
}

narrow_integer!(i8, i16, i32, isize, u8, u16, u32, u64, usize);

/// IDs arrive as strings.
fn id<M>(value: Option<&RawValue>) -> Result<Id<M>, OptionError> {
    let text = required(value)?
        .as_str()
        .ok_or_else(|| wrong("is not an ID"))?;
    text.parse().map_err(|_| wrong("is not an ID"))
}

macro_rules! id_option {
    ($($type:ty => $kind:ident),* $(,)?) => {$(
        impl SlashOption for $type {
            const KIND: OptionKind = OptionKind::$kind;

            fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
                id(value)
            }
        }
    )*};
}

id_option! {
    UserId => User,
    ChannelId => Channel,
    RoleId => Role,
    GenericId => Mentionable,
    AttachmentId => Attachment,
}

// discord: developers/interactions/application-commands.mdx,
// "Application Command Option Type": Discord has no duration type, so a
// duration is a STRING option the bot parses.
/// A duration the user types, such as `30s`, `10m`, `2h`, `1d`, `1w` or
/// `1h30m`: a string option, parsed when the command runs.
///
/// The text is whole numbers each followed by a unit, in any ASCII case,
/// optionally separated by spaces (`1h 30m`, `3 days`): `s`/`sec`/
/// `second(s)`, `m`/`min`/`minute(s)`, `h`/`hr`/`hour(s)`, `d`/`day(s)`
/// and `w`/`week(s)`. A bare number is refused, since `10` could mean
/// seconds or minutes. It is the same syntax a prefix command reads for
/// a `Duration` parameter, so a hybrid command accepts the same text in
/// both forms.
///
/// Text that does not parse is a user error, shown in the user's
/// language: "`duration` is not a duration such as `10m`, `2h` or
/// `1h30m`." (framework text `rda-invalid-duration`, with the option's
/// name as `$option`; German built in). `0s` parses as
/// [`Duration::ZERO`](std::time::Duration::ZERO): give the range your
/// command allows (for example Discord's 28-day limit for timeouts) with
/// `min` and `max`; a user outside of it is told the limit.
///
/// # Examples
///
/// ```no_run
/// use rda::prelude::*;
///
/// /// Starts a timer
/// #[command]
/// async fn timer(
///     ctx: Ctx,
///     #[option(desc = "How long, such as 10m or 1h30m", min = secs(10), max = days(1))]
///     length: Duration,
/// ) -> Result {
///     ctx.reply(format!("Timer set for {} seconds.", length.as_secs()))
///         .await?;
///     Ok(())
/// }
/// # let _ = timer;
/// ```
impl SlashOption for std::time::Duration {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        use rda_model::utils::args::FromArg as _;

        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::from_arg(text).map_err(|_| {
            OptionError::invalid_text(
                crate::texts::INVALID_DURATION,
                "is not a duration such as `10m`, `2h` or `1h30m`.",
            )
        })
    }
}

/// A link to a message, from a STRING option: what the Discord client
/// copies with "Copy Message Link". See
/// [`MessageLink`](rda_model::utils::args::MessageLink) for the accepted
/// forms; it reads the same way from a prefix command's text.
///
/// Text that is not a message link is a user error naming the option and
/// showing what a link looks like. Fetch the message with the link's channel and message
/// IDs; the link alone does not say whether it exists.
impl SlashOption for rda_model::utils::args::MessageLink {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::parse(text.trim()).ok_or_else(|| {
            OptionError::invalid_text(
                crate::texts::OPTION_NOT_A_MESSAGE,
                "is not a message link such as \
                 `https://discord.com/channels/123/456/789`.",
            )
        })
    }
}

/// Any emoji, from a STRING option: a Unicode emoji or a custom one, which the
/// client writes as `<:name:id>`. Other text is a user error that names the
/// option. See [`AnyEmoji`](rda_model::utils::args::AnyEmoji).
impl SlashOption for rda_model::utils::args::AnyEmoji {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::parse(text).ok_or_else(|| {
            OptionError::invalid_text(crate::texts::INVALID_EMOJI, "is not an emoji.")
        })
    }
}

/// A point in time, from a STRING option: a timestamp of Discord's message
/// markup (`<t:1766700000>` or `<t:1766700000:R>`), or a time in RFC 3339
/// with its offset (`2027-01-31T18:00:00Z`). Say in the option's description
/// what it takes. For "in two hours", take a `Duration`.
///
/// Other text is a user error (framework text `rda-invalid-time`, with the
/// option's name as `$option`; German built in). A time in the past is read
/// like any other: compare it with the clock where that matters.
///
/// # Examples
///
/// ```no_run
/// use rda::model::format::TimestampStyle;
/// use rda::model::timestamp::Timestamp;
/// use rda::prelude::*;
///
/// /// Announces a raid
/// #[command]
/// async fn raid(ctx: Ctx, #[option(desc = "When it starts, such as <t:1766700000>")] start: Timestamp) -> Result {
///     ctx.reply(format!("The raid starts {}.", start.format(TimestampStyle::Relative))).await?;
///     Ok(())
/// }
/// # let _ = raid;
/// ```
impl SlashOption for rda_model::timestamp::Timestamp {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        use rda_model::utils::args::FromArg as _;

        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::from_arg(text).map_err(|_| {
            OptionError::invalid_text(
                crate::texts::INVALID_TIME,
                "is not a time such as `<t:1766700000>`.",
            )
        })
    }
}

/// A color, from a STRING option: `#5865F2`, `0x5865F2`, `#fff` or a name
/// such as `blue`; see [`Color::parse`](rda_model::color::Color::parse).
/// Other text is a user error (framework text `rda-invalid-color`, with the
/// option's name as `$option`; German built in).
impl SlashOption for rda_model::color::Color {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::parse(text).ok_or_else(|| {
            OptionError::invalid_text(
                crate::texts::INVALID_COLOR,
                "is not a color such as `#5865F2` or `blue`.",
            )
        })
    }
}

/// The code of an invite, from a STRING option with the code or the link; see
/// [`InviteCode`](rda_model::utils::args::InviteCode) for the accepted
/// forms. It says nothing about whether the invite works: look it up with
/// [`fetch_invite`](crate::ext::fetch_invite). Other text is a user error
/// (framework text `rda-invalid-invite`; German built in).
impl SlashOption for rda_model::utils::args::InviteCode {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::parse(text).ok_or_else(|| {
            OptionError::invalid_text(
                crate::texts::INVALID_INVITE,
                "is not an invite such as `https://discord.gg/abc`.",
            )
        })
    }
}

/// The ID of a custom emoji, from a STRING option with the emoji
/// (`<:name:id>`) or the ID alone. A Unicode emoji has none: to take both,
/// use [`AnyEmoji`](rda_model::utils::args::AnyEmoji). Other text is a user
/// error (framework text `rda-invalid-custom-emoji`; German built in).
impl SlashOption for rda_model::id::EmojiId {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        use rda_model::utils::args::FromArg as _;

        let text = required(value)?
            .as_str()
            .ok_or_else(|| wrong("is not text"))?;
        Self::from_arg(text).map_err(|_| {
            OptionError::invalid_text(
                crate::texts::INVALID_CUSTOM_EMOJI,
                "is not a server's own emoji.",
            )
        })
    }
}

impl<T: SlashOption> SlashOption for Option<T> {
    const KIND: OptionKind = T::KIND;
    const REQUIRED: bool = false;

    /// `T`'s definition (choices, ranges and all), made optional.
    fn option(name: &str, description: &str) -> CommandOption {
        T::option(name, description).optional()
    }

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        Self::from_resolved(value, &Resolved::default())
    }

    /// `None` when the user left the option out, and when `T` reports the
    /// value as [outside a server](OptionErrorKind::OutsideGuild) or
    /// [unavailable](OptionErrorKind::Unavailable).
    fn from_resolved(
        value: Option<&RawValue>,
        resolved: &Resolved<'_>,
    ) -> Result<Self, OptionError> {
        match value {
            None | Some(RawValue::Null) => Ok(None),
            Some(value) => match T::from_resolved(Some(value), resolved) {
                Ok(value) => Ok(Some(value)),
                Err(error) if error.means_absent() => Ok(None),
                Err(error) => Err(error),
            },
        }
    }
}

/// The options of a slash command use, with subcommands unwrapped.
#[derive(Clone, Debug)]
pub struct Options<'a> {
    data: Option<&'a CommandData>,
    subcommand: Vec<&'a str>,
    options: &'a [Parsed<CommandDataOption>],
    resolved: Resolved<'a>,
}

impl<'a> Options<'a> {
    /// The options of `interaction` (none for other interaction types).
    /// If a subcommand was used, these are the subcommand's options.
    pub fn of(interaction: &'a IncomingInteraction) -> Self {
        Self::from_data(interaction.data().as_command(), interaction.core.guild_id)
    }

    /// No options, for a use without interaction data (a prefix
    /// command).
    pub(crate) fn empty() -> Self {
        Self::from_data(None, None)
    }

    /// The options of the command data `data`, used in the server
    /// `guild`; `None` for a use in a direct message.
    pub fn from_data(data: Option<&'a CommandData>, guild: Option<GuildId>) -> Self {
        Self {
            data,
            subcommand: data.map(CommandData::subcommand_path).unwrap_or_default(),
            options: data.map_or(&[], CommandData::leaf_options),
            // discord: developers/interactions/receiving-and-responding.mdx,
            // "Application Command Data Structure": `resolved` sits next to
            // the top-level `options`, also when a subcommand was used.
            resolved: Resolved::new(data.map(|data| &data.resolved), guild),
        }
    }

    /// The typed command data the options come from; `None` for a prefix
    /// command and for interactions that are not commands.
    pub fn data(&self) -> Option<&'a CommandData> {
        self.data
    }

    /// The objects Discord sent for the IDs in the options.
    pub fn resolved(&self) -> Resolved<'a> {
        self.resolved
    }

    /// The subcommand path used (`["config", "set"]` for
    /// `/settings config set`), empty without subcommands.
    pub fn subcommand(&self) -> &[&'a str] {
        &self.subcommand
    }

    /// The option `name`, if given and readable.
    fn find(&self, name: &str) -> Option<&'a CommandDataOption> {
        self.options
            .iter()
            .filter_map(Parsed::value)
            .find(|option| option.name == name)
    }

    /// The raw value of option `name`, if given.
    pub fn raw(&self, name: &str) -> Option<&'a RawValue> {
        self.find(name)?.value.as_ref()
    }

    /// The option being typed, in an autocomplete request.
    pub fn focused(&self) -> Option<Focused> {
        let option = self
            .options
            .iter()
            .filter_map(Parsed::value)
            .find(|option| option.focused)?;
        let raw = match &option.value {
            Some(RawValue::String(text)) => text.to_string(),
            Some(RawValue::Int(number)) => number.to_string(),
            Some(RawValue::UInt(number)) => number.to_string(),
            Some(RawValue::Float(number)) => number.to_string(),
            _ => String::new(),
        };
        Some(Focused {
            name: option.name.to_string(),
            raw,
        })
    }

    /// Option `name` as a `T` if it is given and valid, `None` otherwise.
    /// Never fails: in an autocomplete request the other options may be
    /// half-typed.
    pub fn partial<T: SlashOption>(&self, name: &str) -> Option<T> {
        self.raw(name)
            .and_then(|value| T::from_resolved(Some(value), &self.resolved).ok())
    }

    /// Option `name` as a `T`; use `Option<T>` for an optional option.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] wrapping [`OptionError`] when the option is
    /// missing or has another type, which means the registered command
    /// does not match the code. A user [`Error`] when the value cannot be
    /// used: a [`Member`](crate::interaction::resolved::Member) outside a server ("This
    /// only works in a server."), a user who is not a member, or a value
    /// the option rejects (see [`OptionErrorKind`]).
    pub fn get<T: SlashOption>(&self, name: &str) -> Result<T> {
        T::from_resolved(self.raw(name), &self.resolved).map_err(|error| error.into_error_of(name))
    }
}
