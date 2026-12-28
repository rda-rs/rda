//! The emoji to react with or to show ([`ReactionEmoji`]) and helpers
//! to read and match the emoji of a received reaction
//! ([`MessageReactionEmoji`]).

use std::fmt;
use std::hash::{Hash, Hasher};

use super::MessageReactionEmoji;
use crate::component::ComponentEmoji;
use crate::guild::Emoji;
use crate::id::EmojiId;
use crate::str::Str;
use crate::utils::args::{AnyEmoji, CustomEmoji};

/// The name sent for a custom emoji whose name is unknown. Discord finds a
/// custom emoji by its ID and does not check the name, but the format
/// needs one.
const UNKNOWN_NAME: &str = "_";

/// An emoji to react with, to name a reaction by, or to show on a button, a
/// menu, a poll answer and the like: a Unicode emoji such as `👍`, or a
/// custom emoji by its ID.
///
/// Most methods that take one accept `impl Into<ReactionEmoji>`, so pass
/// whatever you have:
///
/// - a `&str` or `String`: a Unicode emoji (`"👍"`), or a custom emoji as
///   `name:id`, or in Discord's message format `<:name:id>` (animated:
///   `<a:name:id>`), as a custom emoji appears in a message's text;
/// - a guild [`Emoji`] (or a reference to one);
/// - an [`EmojiId`], alone or with the emoji's name as `(id, "name")`;
/// - the [`MessageReactionEmoji`] of a received reaction;
/// - the [`ComponentEmoji`] of a received button, menu item or option;
/// - an [`AnyEmoji`], which reads what a user entered.
///
/// Two of them are equal when ID and name are:
/// [`is_animated`](Self::is_animated) makes no difference, as not everything
/// that names an emoji tells it.
///
/// Its [`Display`](fmt::Display) form is the one Discord's reaction
/// endpoints take: the Unicode emoji itself, or `name:id` for a custom
/// emoji (the HTTP client percent-encodes it).
///
/// # Examples
///
/// ```
/// use rda_model::id::EmojiId;
/// use rda_model::message::ReactionEmoji;
///
/// let thumbs = ReactionEmoji::from("👍");
/// assert_eq!(thumbs, ReactionEmoji::Unicode("👍".into()));
/// assert_eq!(thumbs.to_string(), "👍");
///
/// let custom = ReactionEmoji::from("<a:wave:41771983429993937>");
/// let id = EmojiId::new(41771983429993937).unwrap();
/// assert_eq!(custom.id(), Some(id));
/// assert_eq!(custom.name(), Some("wave"));
/// assert_eq!(custom.to_string(), "wave:41771983429993937");
/// assert_eq!(ReactionEmoji::from((id, "wave")), custom);
/// assert!(custom.is_animated());
/// ```
// discord: developers/resources/message.mdx, "Create Reaction" (custom
// emoji as `name:id`, URL encoded); developers/reference.mdx, "Message
// Formatting" (`<:NAME:ID>`, `<a:NAME:ID>`).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum ReactionEmoji {
    /// A Unicode emoji, such as `👍`.
    Unicode(Str),
    /// A custom emoji, found by its ID; made with
    /// [`custom`](Self::custom) or a conversion.
    #[non_exhaustive]
    Custom {
        /// The emoji's ID.
        id: EmojiId,
        /// The emoji's name, when known. Discord does not check it.
        name: Option<Str>,
        /// Whether it is known to be animated. It matters where the bot
        /// shows the emoji, such as on a button: Discord shows it still when
        /// this is wrong. For reactions it makes no difference.
        animated: bool,
    },
}

impl PartialEq for ReactionEmoji {
    fn eq(&self, other: &Self) -> bool {
        (self.id(), self.name()) == (other.id(), other.name())
    }
}

impl Eq for ReactionEmoji {}

impl Hash for ReactionEmoji {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.id(), self.name()).hash(state);
    }
}

impl ReactionEmoji {
    /// A Unicode emoji, taken as it is (not parsed).
    pub fn unicode(emoji: impl Into<Str>) -> Self {
        Self::Unicode(emoji.into())
    }

    /// The custom emoji `id`, named `name`. When it is animated, say so with
    /// [`animated`](Self::animated).
    pub fn custom(id: EmojiId, name: impl Into<Str>) -> Self {
        Self::Custom {
            id,
            name: Some(name.into()),
            animated: false,
        }
    }

    /// Marks a custom emoji as animated, for places that show it, such as a
    /// button. A Unicode emoji stays as it is. The conversions from an
    /// [`Emoji`] or from `<a:name:id>` do it by themselves.
    #[must_use]
    pub fn animated(self) -> Self {
        self.animated_if(true)
    }

    /// Whether it is a custom emoji that is known to be animated.
    pub fn is_animated(&self) -> bool {
        matches!(self, Self::Custom { animated: true, .. })
    }

    fn animated_if(mut self, condition: bool) -> Self {
        if let Self::Custom { animated, .. } = &mut self {
            *animated = condition;
        }
        self
    }

    /// Reads `text` as an emoji: a custom emoji written `name:id`,
    /// `a:name:id`, `<:name:id>` or `<a:name:id>`, else a Unicode emoji
    /// (the text as it is). Never fails: text that is not a custom emoji is
    /// taken as Unicode, and Discord rejects it if it is not an emoji.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::message::ReactionEmoji;
    ///
    /// assert!(ReactionEmoji::parse("<:party:41771983429993937>").id().is_some());
    /// assert!(ReactionEmoji::parse("party:41771983429993937").id().is_some());
    /// assert_eq!(ReactionEmoji::parse("🎉"), ReactionEmoji::unicode("🎉"));
    /// ```
    pub fn parse(text: &str) -> Self {
        parse_custom(text).map_or_else(
            || Self::Unicode(text.into()),
            |(name, id, animated)| Self::Custom {
                id,
                name: (!name.is_empty()).then(|| name.into()),
                animated,
            },
        )
    }

    /// The custom emoji's ID; `None` for a Unicode emoji.
    pub fn id(&self) -> Option<EmojiId> {
        match self {
            Self::Unicode(_) => None,
            Self::Custom { id, .. } => Some(*id),
        }
    }

    /// The Unicode emoji, or the custom emoji's name when known.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Unicode(emoji) => Some(emoji),
            Self::Custom { name, .. } => name.as_deref(),
        }
    }

    /// Whether `emoji` (a received reaction's) is this emoji: custom emojis
    /// are compared by ID, Unicode emojis by their text. The invisible
    /// character `U+FE0F`, which only some clients put behind an emoji such
    /// as `❤️`, makes no difference.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::message::{MessageReactionEmoji, ReactionEmoji};
    ///
    /// let received: MessageReactionEmoji = serde_json::from_str(r#"{"name": "👍"}"#).unwrap();
    /// assert!(ReactionEmoji::from("👍").matches(&received));
    /// assert!(!ReactionEmoji::from("👎").matches(&received));
    /// ```
    pub fn matches(&self, emoji: &MessageReactionEmoji) -> bool {
        match (self, emoji.id) {
            (Self::Custom { id, .. }, Some(other)) => *id == other,
            (Self::Unicode(text), None) => emoji
                .name
                .as_deref()
                .is_some_and(|name| same_emoji(name, text)),
            _ => false,
        }
    }
}

/// Whether two Unicode emojis are the same but for the variation selector
/// that asks for the colored form.
fn same_emoji(a: &str, b: &str) -> bool {
    let shown = |text: &str| -> Vec<char> { text.chars().filter(|c| *c != '\u{fe0f}').collect() };
    a == b || shown(a) == shown(b)
}

/// The name and ID of a custom emoji written `name:id`, `a:name:id`,
/// `<:name:id>` or `<a:name:id>`, and whether it is animated.
fn parse_custom(text: &str) -> Option<(&str, EmojiId, bool)> {
    let inner = match text.strip_prefix('<') {
        Some(rest) => rest.strip_suffix('>')?,
        None => text,
    };
    let (name, id) = inner.rsplit_once(':')?;
    // Only digits: `str::parse` would also take a leading `+`.
    if id.is_empty() || !id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let id = EmojiId::new(id.parse().ok()?)?;
    // `a:name` is the animated form; `name` itself has no colon.
    let still = name.strip_prefix(':').unwrap_or(name);
    let (name, animated) = match name.strip_prefix("a:") {
        Some(name) => (name, true),
        None => (still, false),
    };
    if name.contains(':') {
        return None;
    }
    Some((name, id, animated))
}

impl fmt::Display for ReactionEmoji {
    /// The emoji as Discord's reaction endpoints take it: the Unicode emoji,
    /// or `name:id` (with a placeholder name when it is unknown).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unicode(emoji) => f.write_str(emoji),
            Self::Custom { id, name, .. } => {
                let name = name.as_deref().filter(|name| !name.is_empty());
                write!(f, "{}:{id}", name.unwrap_or(UNKNOWN_NAME))
            }
        }
    }
}

/// Never fails; see [`ReactionEmoji::parse`].
impl std::str::FromStr for ReactionEmoji {
    type Err = std::convert::Infallible;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Ok(Self::parse(text))
    }
}

/// Written as text: the Unicode emoji, or `name:id` for a custom one (`:id`
/// when the name is not known), with `a:` in front when it is animated.
impl serde_core::Serialize for ReactionEmoji {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Unicode(emoji) => serializer.serialize_str(emoji),
            Self::Custom { id, name, animated } => {
                let name = name.as_deref().unwrap_or_default();
                let prefix = if *animated { "a:" } else { "" };
                serializer.collect_str(&format_args!("{prefix}{name}:{id}"))
            }
        }
    }
}

/// Read as [`ReactionEmoji::parse`] reads text, so every form it takes can
/// stand in a settings file.
impl<'de> serde_core::Deserialize<'de> for ReactionEmoji {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Str::deserialize(deserializer).map(|text| Self::parse(&text))
    }
}

impl From<&str> for ReactionEmoji {
    /// Parses the text; see [`ReactionEmoji::parse`].
    fn from(text: &str) -> Self {
        Self::parse(text)
    }
}

impl From<&String> for ReactionEmoji {
    /// Parses the text; see [`ReactionEmoji::parse`].
    fn from(text: &String) -> Self {
        Self::parse(text)
    }
}

impl From<String> for ReactionEmoji {
    /// Parses the text; see [`ReactionEmoji::parse`].
    fn from(text: String) -> Self {
        Self::parse(&text)
    }
}

impl From<Str> for ReactionEmoji {
    /// Parses the text; see [`ReactionEmoji::parse`].
    fn from(text: Str) -> Self {
        Self::parse(&text)
    }
}

/// A copy, so that a list of emojis can be used one by one by reference.
impl From<&ReactionEmoji> for ReactionEmoji {
    fn from(emoji: &ReactionEmoji) -> Self {
        emoji.clone()
    }
}

impl From<EmojiId> for ReactionEmoji {
    /// The custom emoji with this ID, its name unknown.
    fn from(id: EmojiId) -> Self {
        Self::Custom {
            id,
            name: None,
            animated: false,
        }
    }
}

impl<N: Into<Str>> From<(EmojiId, N)> for ReactionEmoji {
    /// The custom emoji with this ID and name.
    fn from((id, name): (EmojiId, N)) -> Self {
        Self::custom(id, name)
    }
}

impl From<&Emoji> for ReactionEmoji {
    /// The guild's custom emoji.
    fn from(emoji: &Emoji) -> Self {
        Self::custom(emoji.id, emoji.name.clone()).animated_if(emoji.animated)
    }
}

impl From<Emoji> for ReactionEmoji {
    /// The guild's custom emoji.
    fn from(emoji: Emoji) -> Self {
        Self::custom(emoji.id, emoji.name).animated_if(emoji.animated)
    }
}

impl From<&MessageReactionEmoji> for ReactionEmoji {
    /// The emoji of a received reaction, to react with the same one. A
    /// reaction without an ID or a name (which Discord should not send)
    /// becomes an empty Unicode emoji, which Discord rejects.
    fn from(emoji: &MessageReactionEmoji) -> Self {
        match emoji.id {
            Some(id) => Self::Custom {
                id,
                name: emoji.name.clone(),
                animated: emoji.animated.unwrap_or_default(),
            },
            None => Self::Unicode(emoji.name.clone().unwrap_or_default()),
        }
    }
}

impl From<MessageReactionEmoji> for ReactionEmoji {
    /// The emoji of a received reaction; see the `&MessageReactionEmoji`
    /// conversion.
    fn from(emoji: MessageReactionEmoji) -> Self {
        Self::from(&emoji)
    }
}

impl From<&ComponentEmoji> for ReactionEmoji {
    /// The emoji of a button, menu item or option of a received message.
    fn from(emoji: &ComponentEmoji) -> Self {
        match emoji.id {
            Some(id) => {
                Self::custom(id, emoji.name.clone()).animated_if(emoji.animated == Some(true))
            }
            None => Self::Unicode(emoji.name.clone()),
        }
    }
}

impl MessageReactionEmoji {
    /// Whether this is the emoji `emoji` names: a Unicode emoji (`"👍"`),
    /// a custom emoji by ID (`"name:id"`, `"<:name:id>"`,
    /// `"<a:name:id>"`), or a custom emoji by its name alone (`"wave"`).
    ///
    /// A name alone is compared with the custom emoji's name, which is not
    /// unique (two guilds can each have a `wave`): match by ID where it
    /// matters. Use [`ReactionEmoji::matches`] to compare with a
    /// [`ReactionEmoji`] you already have.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::message::MessageReactionEmoji;
    ///
    /// let thumbs: MessageReactionEmoji = serde_json::from_str(r#"{"name": "👍"}"#).unwrap();
    /// assert!(thumbs.is("👍"));
    /// assert!(thumbs == "👍");
    ///
    /// let wave: MessageReactionEmoji =
    ///     serde_json::from_str(r#"{"id": "41771983429993937", "name": "wave"}"#).unwrap();
    /// assert!(wave.is("wave"));
    /// assert!(wave.is("<:wave:41771983429993937>"));
    /// assert!(!wave.is("👍"));
    /// ```
    pub fn is(&self, emoji: &str) -> bool {
        match ReactionEmoji::parse(emoji) {
            // A bare name may be a custom emoji's.
            ReactionEmoji::Unicode(text) if self.id.is_some() => {
                self.name.as_deref() == Some(&*text)
            }
            parsed => parsed.matches(self),
        }
    }

    /// Whether this is a custom emoji (it has an ID), not a Unicode one.
    pub fn is_custom(&self) -> bool {
        self.id.is_some()
    }
}

impl PartialEq<str> for MessageReactionEmoji {
    /// See [`MessageReactionEmoji::is`].
    fn eq(&self, other: &str) -> bool {
        self.is(other)
    }
}

impl PartialEq<&str> for MessageReactionEmoji {
    /// See [`MessageReactionEmoji::is`].
    fn eq(&self, other: &&str) -> bool {
        self.is(other)
    }
}

impl fmt::Display for MessageReactionEmoji {
    /// The emoji as Discord's reaction endpoints take it: the Unicode
    /// emoji, or `name:id` for a custom emoji (see [`ReactionEmoji`]).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        ReactionEmoji::from(self).fmt(f)
    }
}

impl From<AnyEmoji> for ReactionEmoji {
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

impl From<&AnyEmoji> for ReactionEmoji {
    fn from(emoji: &AnyEmoji) -> Self {
        emoji.clone().into()
    }
}

impl From<&Emoji> for AnyEmoji {
    /// The guild's custom emoji.
    fn from(emoji: &Emoji) -> Self {
        Self::Custom(CustomEmoji {
            id: emoji.id,
            name: emoji.name.clone(),
            animated: emoji.animated,
        })
    }
}

impl From<&MessageReactionEmoji> for AnyEmoji {
    /// The emoji of a reaction. Discord may leave out the name of a custom
    /// emoji, which then reads as `_`; nothing depends on it.
    fn from(emoji: &MessageReactionEmoji) -> Self {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: u64) -> EmojiId {
        EmojiId::new(value).unwrap()
    }

    #[test]
    fn parses_every_custom_form() {
        for text in ["wave:42", "a:wave:42", "<:wave:42>", "<a:wave:42>"] {
            assert_eq!(
                ReactionEmoji::parse(text),
                ReactionEmoji::custom(id(42), "wave"),
                "{text}"
            );
        }
    }

    #[test]
    fn an_animated_emoji_stays_animated_when_saved() {
        let parsed = |text: &str| ReactionEmoji::parse(text).is_animated();
        assert!(parsed("a:wave:42") && parsed("<a:wave:42>"));
        assert!(!parsed("wave:42") && !parsed("<:wave:42>"));
        assert!(!ReactionEmoji::from("👍").animated().is_animated());

        let animated = ReactionEmoji::custom(id(42), "wave").animated();
        let json = serde_json::to_string(&animated).unwrap();
        let read: ReactionEmoji = serde_json::from_str(&json).unwrap();
        assert!(read.is_animated(), "{json}");
        // Reaction endpoints take it without the mark.
        assert_eq!(animated.to_string(), "wave:42");
    }

    #[test]
    fn a_saved_emoji_reads_back_the_same() {
        for emoji in [
            ReactionEmoji::from("👍"),
            ReactionEmoji::custom(id(42), "wave"),
            ReactionEmoji::from(id(42)),
        ] {
            let json = serde_json::to_string(&emoji).unwrap();
            assert_eq!(serde_json::from_str::<ReactionEmoji>(&json).unwrap(), emoji);
        }
        let known = "<:wave:42>".parse::<ReactionEmoji>().unwrap();
        assert_eq!(serde_json::to_string(&known).unwrap(), r#""wave:42""#);
    }

    #[test]
    fn other_text_is_unicode() {
        for text in [
            "👍",
            "wave",
            "wave:",
            "wave:+42",
            "<:wave:42",
            ":42x",
            "a:b:c:42",
        ] {
            assert_eq!(
                ReactionEmoji::parse(text),
                ReactionEmoji::unicode(text),
                "{text}"
            );
        }
    }

    #[test]
    fn displays_the_request_form() {
        assert_eq!(ReactionEmoji::from(id(7)).to_string(), "_:7");
        assert_eq!(ReactionEmoji::parse(":7").to_string(), "_:7");
        assert_eq!(ReactionEmoji::custom(id(7), "ok").to_string(), "ok:7");
        assert_eq!(ReactionEmoji::unicode("🎉").to_string(), "🎉");
    }

    #[test]
    fn the_variation_selector_makes_no_difference() {
        let plain: MessageReactionEmoji = serde_json::from_str("{\"name\": \"\u{2764}\"}").unwrap();
        assert!(ReactionEmoji::from("\u{2764}\u{fe0f}").matches(&plain));
        assert!(plain.is("\u{2764}\u{fe0f}"));
        assert!(!plain.is("\u{2b50}\u{fe0f}"));
    }

    #[test]
    fn received_emoji_round_trips() {
        let custom: MessageReactionEmoji =
            serde_json::from_str(r#"{"id": "7", "name": "ok", "animated": true}"#).unwrap();
        assert_eq!(custom.to_string(), "ok:7");
        assert!(custom.is("ok:7") && custom.is("ok") && custom == "<a:ok:7>");
        assert!(!custom.is("ok:8"));
        assert!(ReactionEmoji::from(&custom).matches(&custom));

        let unicode: MessageReactionEmoji = serde_json::from_str(r#"{"name": "👍"}"#).unwrap();
        assert!(!unicode.is_custom());
        assert!(!unicode.is("ok:7"));
        assert!(!ReactionEmoji::from(id(7)).matches(&unicode));
    }
}
