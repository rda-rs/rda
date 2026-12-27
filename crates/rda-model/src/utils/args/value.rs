//! [`FromArg`], the typed values an argument can be read as.

use std::num::IntErrorKind;
use std::str::FromStr;
use std::time::Duration;

use serde_core::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

use super::{ArgError, ArgErrorKind};
use crate::color::Color;
use crate::format::Mention;
use crate::id::{ChannelId, EmojiId, GenericId, GuildId, Id, MessageId, RoleId, UserId};
use crate::str::Str;
use crate::timestamp::Timestamp;

/// A type an argument of a text command can be read as, with
/// [`Args::parse`](super::Args::parse) and the other typed reads.
///
/// Implemented for integers, floats, `bool`, `String`, [`Duration`], the
/// IDs of users, channels and roles (from a mention or a raw ID), other IDs
/// (raw), [`Mention`], [`CustomEmoji`], [`Timestamp`], [`Color`],
/// [`MessageLink`](super::MessageLink) and
/// [`InviteCode`](super::InviteCode). Implement it for your own types
/// to read them the same way.
///
/// # Examples
///
/// ```
/// use rda_model::utils::args::{ArgErrorKind, Args, FromArg};
///
/// /// A die such as `d20`.
/// struct Die(u32);
///
/// impl FromArg for Die {
///     const EXPECTED: &'static str = "a die such as `d20`";
///
///     fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
///         let invalid = ArgErrorKind::Invalid { expected: Self::EXPECTED };
///         let sides = text.strip_prefix('d').ok_or(invalid.clone())?;
///         sides.parse().map(Die).map_err(|_| invalid)
///     }
/// }
///
/// let mut args = Args::new("d20 d6")?;
/// assert_eq!(args.parse::<Die>()?.0, 20);
/// assert_eq!(args.parse::<Die>()?.0, 6);
/// # Ok::<(), rda_model::utils::args::ArgError>(())
/// ```
pub trait FromArg: Sized {
    /// What the argument should look like, as a short English noun phrase
    /// completing "expected ..." (such as `"an integer"`). Used in
    /// [`ArgErrorKind::Missing`] and usually in [`ArgErrorKind::Invalid`].
    const EXPECTED: &'static str;

    /// How the argument is typed, when the name of a parameter of this
    /// type does not say it: a short English hint such as `"code block"`
    /// or `"key=value ..."`, which usage lines show next to the name
    /// (`<fields (key=value ...)>`). `None` (the default) for plain values.
    const USAGE_HINT: Option<&'static str> = None;

    /// Parses the text of one argument (quotes and escapes already
    /// removed), or the whole rest of the input for
    /// [`Args::rest_as`](super::Args::rest_as).
    ///
    /// # Errors
    ///
    /// The reason the text is not a valid value, normally
    /// [`ArgErrorKind::Invalid`] or [`ArgErrorKind::OutOfRange`]. The caller
    /// adds the argument number and the text.
    fn from_arg(text: &str) -> Result<Self, ArgErrorKind>;
}

impl FromArg for String {
    const EXPECTED: &'static str = "a text argument";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        Ok(text.to_owned())
    }
}

impl FromArg for Str {
    const EXPECTED: &'static str = "a text argument";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        Ok(Str::new(text))
    }
}

macro_rules! integers {
    ($expected:literal: $($ty:ty),*) => {$(
        /// A decimal integer with an optional sign. A value that does not
        /// fit the type is [`ArgErrorKind::OutOfRange`].
        impl FromArg for $ty {
            const EXPECTED: &'static str = $expected;

            fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
                text.parse().map_err(|error: std::num::ParseIntError| {
                    integer_error(text, error.kind(), Self::EXPECTED)
                })
            }
        }
    )*};
}

integers!("an integer": i8, i16, i32, i64, i128, isize);
integers!("a non-negative integer": u8, u16, u32, u64, u128, usize);

/// Tells a well-formed integer that does not fit (`300` for a `u8`, `-1`
/// for a `u32`) from text that is no integer at all.
fn integer_error(text: &str, kind: &IntErrorKind, expected: &'static str) -> ArgErrorKind {
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    let well_formed = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit());
    if well_formed
        && matches!(
            kind,
            IntErrorKind::PosOverflow | IntErrorKind::NegOverflow | IntErrorKind::InvalidDigit
        )
    {
        ArgErrorKind::OutOfRange { expected }
    } else {
        ArgErrorKind::Invalid { expected }
    }
}

macro_rules! floats {
    ($($ty:ty),*) => {$(
        /// A decimal number such as `2.5`, `-1` or `1e3`. `NaN` and
        /// infinities are refused, and so is a number too large for the
        /// type.
        impl FromArg for $ty {
            const EXPECTED: &'static str = "a number";

            fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
                let invalid = ArgErrorKind::Invalid { expected: Self::EXPECTED };
                // `f64::from_str` also accepts "inf", "infinity" and "nan".
                if !text.bytes().any(|b| b.is_ascii_digit()) {
                    return Err(invalid);
                }
                let value: $ty = text.parse().map_err(|_| invalid)?;
                if value.is_finite() {
                    Ok(value)
                } else {
                    Err(ArgErrorKind::OutOfRange { expected: Self::EXPECTED })
                }
            }
        }
    )*};
}

floats!(f32, f64);

/// `yes`, `y`, `true`, `t`, `1`, `on`, `enable` and `enabled`, or `no`,
/// `n`, `false`, `f`, `0`, `off`, `disable` and `disabled`, in any ASCII
/// case.
impl FromArg for bool {
    const EXPECTED: &'static str = "yes or no";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        const TRUE: &[&str] = &["yes", "y", "true", "t", "1", "on", "enable", "enabled"];
        const FALSE: &[&str] = &["no", "n", "false", "f", "0", "off", "disable", "disabled"];
        if TRUE.iter().any(|word| text.eq_ignore_ascii_case(word)) {
            Ok(true)
        } else if FALSE.iter().any(|word| text.eq_ignore_ascii_case(word)) {
            Ok(false)
        } else {
            Err(ArgErrorKind::Invalid {
                expected: Self::EXPECTED,
            })
        }
    }
}

/// A raw snowflake ID: 15 to 20 decimal digits.
///
/// Shorter numbers are refused so that a small number (a count, an amount,
/// a name made of digits) is never mistaken for an ID. A snowflake holds
/// its creation time in milliseconds since 2015 shifted left by 22 bits, so
/// every ID created after January 2015 has at least 17 digits.
pub(super) fn raw_id<M>(text: &str) -> Option<Id<M>> {
    if (15..=20).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit()) {
        text.parse().ok()
    } else {
        None
    }
}

// discord: developers/reference.mdx, "Message Formatting" (custom emoji
// `<:name:id>` and `<a:name:id>`); mentions are parsed by
// `Mention::parse`.

/// A user mention (`<@id>`, `<@!id>`) or a raw user ID.
impl FromArg for UserId {
    const EXPECTED: &'static str = "a user mention or ID";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        UserId::from_mention(text)
            .or_else(|| raw_id(text))
            .ok_or(ArgErrorKind::Invalid {
                expected: Self::EXPECTED,
            })
    }
}

/// A channel mention (`<#id>`) or a raw channel ID.
impl FromArg for ChannelId {
    const EXPECTED: &'static str = "a channel mention or ID";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        ChannelId::from_mention(text)
            .or_else(|| raw_id(text))
            .ok_or(ArgErrorKind::Invalid {
                expected: Self::EXPECTED,
            })
    }
}

/// A role mention (`<@&id>`) or a raw role ID.
impl FromArg for RoleId {
    const EXPECTED: &'static str = "a role mention or ID";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        RoleId::from_mention(text)
            .or_else(|| raw_id(text))
            .ok_or(ArgErrorKind::Invalid {
                expected: Self::EXPECTED,
            })
    }
}

/// A custom emoji (`<:name:id>`, `<a:name:id>`) or a raw emoji ID.
impl FromArg for EmojiId {
    const EXPECTED: &'static str = "a custom emoji or emoji ID";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        CustomEmoji::parse(text)
            .map(|emoji| emoji.id)
            .or_else(|| raw_id(text))
            .ok_or(ArgErrorKind::Invalid {
                expected: Self::EXPECTED,
            })
    }
}

macro_rules! raw_ids {
    ($($ty:ty => $expected:literal),*) => {$(
        /// A raw ID (15 to 20 digits). Discord has no mention markup for it.
        impl FromArg for $ty {
            const EXPECTED: &'static str = $expected;

            fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
                raw_id(text).ok_or(ArgErrorKind::Invalid { expected: Self::EXPECTED })
            }
        }
    )*};
}

raw_ids!(GuildId => "a server ID", MessageId => "a message ID", GenericId => "an ID");

/// A user, role or channel mention. A raw ID is refused: it does not say
/// what it is the ID of.
impl FromArg for Mention {
    const EXPECTED: &'static str = "a mention";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        Mention::parse(text).ok_or(ArgErrorKind::Invalid {
            expected: Self::EXPECTED,
        })
    }
}

/// A custom emoji written in a message: `<:name:id>`, or `<a:name:id>` when
/// animated.
///
/// # Examples
///
/// ```
/// use rda_model::utils::args::CustomEmoji;
///
/// let emoji = CustomEmoji::parse("<a:wave:392938283556143104>").unwrap();
/// assert_eq!(emoji.name(), "wave");
/// assert_eq!(emoji.id().get(), 392938283556143104);
/// assert!(emoji.animated());
/// assert_eq!(emoji.to_string(), "<a:wave:392938283556143104>");
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CustomEmoji {
    id: EmojiId,
    name: Str,
    animated: bool,
}

impl CustomEmoji {
    /// Parses the markup `<:name:id>` or `<a:name:id>`.
    ///
    /// The name must be 1 to 32 ASCII letters, digits or underscores, and
    /// the ID 15 to 20 digits; anything else is `None`.
    pub fn parse(text: &str) -> Option<Self> {
        let (animated, name, id) = Self::parts(text)?;
        let valid_name = (1..=32).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        Some(Self {
            id: raw_id(id).filter(|_| valid_name)?,
            name: Str::new(name),
            animated,
        })
    }

    /// Whether the emoji in `text` is animated, its name and its ID.
    fn parts(text: &str) -> Option<(bool, &str, &str)> {
        let inner = text.strip_prefix('<')?.strip_suffix('>')?;
        let (animated, rest) = match inner.strip_prefix("a:") {
            Some(rest) => (true, rest),
            None => (false, inner.strip_prefix(':')?),
        };
        let (name, id) = rest.split_once(':')?;
        Some((animated, name, id))
    }

    /// Reads the text a saved emoji was written as: like
    /// [`parse`](Self::parse), but with every name and ID an emoji of
    /// Discord or a test can have.
    fn saved(text: &str) -> Option<Self> {
        let (animated, name, id) = Self::parts(text)?;
        Some(Self {
            id: id.parse().ok()?,
            name: Str::new(name),
            animated,
        })
    }

    /// The emoji's ID.
    pub fn id(&self) -> EmojiId {
        self.id
    }

    /// The emoji's name as written in the markup.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the emoji is animated (`<a:..>`).
    pub fn animated(&self) -> bool {
        self.animated
    }
}

impl std::fmt::Display for CustomEmoji {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let prefix = if self.animated { "a" } else { "" };
        write!(f, "<{prefix}:{}:{}>", self.name, self.id)
    }
}

/// Any emoji a user writes: a Unicode emoji such as `🎉`, or a custom one as
/// `<:name:id>` or `<a:name:id>`, which is what the client sends for an emoji
/// from its picker.
///
/// Use it for an option or a form field that asks for an emoji. Anything that
/// goes with an emoji takes it: a button's `emoji(..)`, a menu option's and a
/// reaction. [`Display`](std::fmt::Display) writes it as in a message.
///
/// Other text is refused, since Discord answers a whole message with an error
/// for one button whose emoji is none. The check for Unicode emojis is a rough
/// one (symbols, no letters): a sign that no client shows as an emoji can get
/// through.
///
/// # Examples
///
/// ```
/// use rda_model::utils::args::AnyEmoji;
///
/// assert!(AnyEmoji::parse("🎉").is_some());
/// assert!(AnyEmoji::parse("<a:wave:392938283556143104>").is_some());
/// assert!(AnyEmoji::parse("party").is_none());
/// assert!(AnyEmoji::parse("🎉🎉").is_some_and(|two| two.to_string() == "🎉🎉"));
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AnyEmoji {
    /// A Unicode emoji.
    Unicode(Str),
    /// A custom emoji of a server or an application.
    Custom(CustomEmoji),
}

impl AnyEmoji {
    /// Reads `text`, or `None` when it is clearly no emoji.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Some(custom) = CustomEmoji::parse(text) {
            return Some(Self::Custom(custom));
        }
        // The longest emojis, families and flags of regions, have ten.
        let short = (1..=16).contains(&text.chars().count());
        let keycap = text.ends_with('\u{20e3}');
        let symbol = |c: char| match c {
            // Keycaps: `1`, U+FE0F, U+20E3.
            '0'..='9' | '#' | '*' => keycap,
            // The letters among the emojis: ©, ®, ℹ, Ⓜ, ㊗ and ㊙.
            '\u{a9}' | '\u{ae}' | '\u{2139}' | '\u{24c2}' | '\u{3297}' | '\u{3299}' => true,
            c if c.is_ascii() => false,
            // The parts of flags such as Scotland's, and the emoji planes.
            c if c >= '\u{1f000}' => true,
            c => c >= '\u{200d}' && !c.is_alphanumeric() && !c.is_whitespace(),
        };
        (short && text.chars().all(symbol)).then(|| Self::Unicode(text.into()))
    }

    /// The custom emoji, or `None` for a Unicode one.
    pub fn as_custom(&self) -> Option<&CustomEmoji> {
        match self {
            Self::Custom(emoji) => Some(emoji),
            Self::Unicode(_) => None,
        }
    }
}

impl std::fmt::Display for AnyEmoji {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unicode(emoji) => f.write_str(emoji),
            Self::Custom(emoji) => emoji.fmt(f),
        }
    }
}

/// Reads an emoji as [`AnyEmoji::parse`] does.
impl FromStr for AnyEmoji {
    type Err = ArgError;

    fn from_str(text: &str) -> Result<Self, ArgError> {
        Self::from_arg(text).map_err(|kind| ArgError::new(None, kind, Some(text)))
    }
}

/// Written as in a message: `🎉` or `<:name:id>`.
impl Serialize for AnyEmoji {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Read from the text [`Serialize`] wrote. Text that is no custom emoji is
/// taken as a Unicode one without a check, so a setting saved by another
/// version always loads.
impl<'de> Deserialize<'de> for AnyEmoji {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Str::deserialize(deserializer)?;
        Ok(CustomEmoji::saved(&text).map_or(Self::Unicode(text), Self::Custom))
    }
}

/// Reads a custom emoji as [`CustomEmoji::parse`] does.
impl FromStr for CustomEmoji {
    type Err = ArgError;

    fn from_str(text: &str) -> Result<Self, ArgError> {
        Self::from_arg(text).map_err(|kind| ArgError::new(None, kind, Some(text)))
    }
}

/// Written as in a message: `<:name:id>` or `<a:name:id>`.
impl Serialize for CustomEmoji {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Read from the text [`Serialize`] wrote.
impl<'de> Deserialize<'de> for CustomEmoji {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Str::deserialize(deserializer)?;
        Self::saved(&text)
            .ok_or_else(|| D::Error::custom(format!("expected a custom emoji, got `{text}`")))
    }
}

/// Reads an emoji; see [`AnyEmoji`].
impl FromArg for AnyEmoji {
    const EXPECTED: &'static str = "an emoji";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        Self::parse(text).ok_or(ArgErrorKind::Invalid {
            expected: Self::EXPECTED,
        })
    }
}

/// The emoji as it is written in a message, for everything that takes an
/// emoji as text.
impl From<AnyEmoji> for Str {
    fn from(emoji: AnyEmoji) -> Self {
        match emoji {
            AnyEmoji::Unicode(emoji) => emoji,
            AnyEmoji::Custom(emoji) => emoji.to_string().into(),
        }
    }
}

/// The emoji as it is written in a message; see [`AnyEmoji`].
impl From<&AnyEmoji> for Str {
    fn from(emoji: &AnyEmoji) -> Self {
        emoji.clone().into()
    }
}

impl From<AnyEmoji> for crate::message::ReactionEmoji {
    fn from(emoji: AnyEmoji) -> Self {
        match emoji {
            AnyEmoji::Unicode(emoji) => Self::Unicode(emoji),
            AnyEmoji::Custom(emoji) => {
                let shown = Self::custom(emoji.id, emoji.name);
                if emoji.animated {
                    shown.animated()
                } else {
                    shown
                }
            }
        }
    }
}

impl From<&AnyEmoji> for crate::message::ReactionEmoji {
    fn from(emoji: &AnyEmoji) -> Self {
        emoji.clone().into()
    }
}

impl From<&crate::guild::Emoji> for AnyEmoji {
    /// The guild's custom emoji.
    fn from(emoji: &crate::guild::Emoji) -> Self {
        Self::Custom(CustomEmoji {
            id: emoji.id,
            name: emoji.name.clone(),
            animated: emoji.animated,
        })
    }
}

impl From<&crate::message::MessageReactionEmoji> for AnyEmoji {
    /// The emoji of a reaction. Discord may leave out the name of a custom
    /// emoji, which then reads as `_`; nothing depends on it.
    fn from(emoji: &crate::message::MessageReactionEmoji) -> Self {
        match emoji.id {
            Some(id) => Self::Custom(CustomEmoji {
                id,
                name: emoji.name.clone().unwrap_or_else(|| "_".into()),
                animated: emoji.animated.unwrap_or_default(),
            }),
            None => Self::Unicode(emoji.name.clone().unwrap_or_default()),
        }
    }
}

impl FromArg for CustomEmoji {
    const EXPECTED: &'static str = "a custom emoji";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        Self::parse(text).ok_or(ArgErrorKind::Invalid {
            expected: Self::EXPECTED,
        })
    }
}

/// A duration such as `90s`, `10m`, `1h30m` or `2d 12h`: whole numbers,
/// each followed by a unit. Whitespace between the parts (`3 days`,
/// `1h 30m`) is allowed, which is useful with
/// [`Args::rest_as`](super::Args::rest_as).
///
/// Units, in any ASCII case: `s`/`sec`/`secs`/`second`/`seconds`,
/// `m`/`min`/`mins`/`minute`/`minutes`, `h`/`hr`/`hrs`/`hour`/`hours`,
/// `d`/`day`/`days` and `w`/`week`/`weeks`. A number without a unit is
/// refused, since `10` could mean seconds or minutes. A total that does
/// not fit a [`Duration`] is [`ArgErrorKind::OutOfRange`].
impl FromArg for Duration {
    const EXPECTED: &'static str = "a duration such as `1h30m`";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        let invalid = ArgErrorKind::Invalid {
            expected: Self::EXPECTED,
        };
        let out_of_range = ArgErrorKind::OutOfRange {
            expected: Self::EXPECTED,
        };
        let mut rest = text.trim_start();
        if rest.is_empty() {
            return Err(invalid);
        }
        let mut total: u64 = 0;
        while !rest.is_empty() {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            let (number, after) = rest.split_at(digits);
            let after = after.trim_start();
            let units = after.bytes().take_while(u8::is_ascii_alphabetic).count();
            if digits == 0 || units == 0 {
                return Err(invalid);
            }
            let (unit, after) = after.split_at(units);
            let unit = unit_seconds(unit).ok_or(invalid.clone())?;
            let amount: u64 = number.parse().map_err(|_| out_of_range.clone())?;
            total = amount
                .checked_mul(unit)
                .and_then(|seconds| total.checked_add(seconds))
                .ok_or(out_of_range.clone())?;
            rest = after.trim_start();
        }
        Ok(Duration::from_secs(total))
    }
}

/// A point in time: a timestamp of message markup, `<t:secs>` or
/// `<t:secs:style>`, or an RFC 3339 time with its offset, such as
/// `2027-01-31T18:00:00Z`. A time without an offset is refused, since the bot
/// does not know the user's time zone.
impl FromArg for Timestamp {
    const EXPECTED: &'static str = "a time such as `<t:1766700000>`";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        let text = text.trim();
        Self::from_markup(text)
            .or_else(|| Self::parse(text).ok())
            .ok_or(ArgErrorKind::Invalid {
                expected: Self::EXPECTED,
            })
    }
}

/// A color as [`Color::parse`] reads it: `#5865F2`, `0x5865F2`, `#fff` or a
/// name such as `blue`.
impl FromArg for Color {
    const EXPECTED: &'static str = "a color such as `#5865F2` or `blue`";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        Self::parse(text).ok_or(ArgErrorKind::Invalid {
            expected: Self::EXPECTED,
        })
    }
}

/// The length of a duration unit, in seconds.
fn unit_seconds(unit: &str) -> Option<u64> {
    const UNITS: &[(&[&str], u64)] = &[
        (&["s", "sec", "secs", "second", "seconds"], 1),
        (&["m", "min", "mins", "minute", "minutes"], 60),
        (&["h", "hr", "hrs", "hour", "hours"], 3600),
        (&["d", "day", "days"], 86_400),
        (&["w", "week", "weeks"], 604_800),
    ];
    UNITS
        .iter()
        .find(|(names, _)| names.iter().any(|name| unit.eq_ignore_ascii_case(name)))
        .map(|(_, seconds)| *seconds)
}

#[cfg(test)]
mod tests;
