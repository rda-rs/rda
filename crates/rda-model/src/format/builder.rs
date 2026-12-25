//! [`MessageBuilder`]: message text assembled piece by piece.

use std::fmt;

use super::{
    Mention, bold, code, code_block, escape::escape_all, italic, quote, spoiler, strikethrough,
    underline,
};
use crate::id::{ChannelId, RoleId, UserId};

/// Anything that can be mentioned in message text: a user, role or
/// channel, by ID or as an object. [`MessageBuilder::mention`] takes it.
///
/// Implemented for [`Mention`], the user, role and channel IDs, the model
/// objects that have a `mention()` method (users, members, roles,
/// channels, threads), and references to any of them.
pub trait Mentionable {
    /// The mention, written `<@id>`, `<@&id>` or `<#id>`.
    fn to_mention(&self) -> Mention;
}

impl Mentionable for Mention {
    fn to_mention(&self) -> Mention {
        *self
    }
}

impl Mentionable for UserId {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}

impl Mentionable for RoleId {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}

impl Mentionable for ChannelId {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}

impl<T: Mentionable + ?Sized> Mentionable for &T {
    fn to_mention(&self) -> Mention {
        (**self).to_mention()
    }
}

/// Message text assembled piece by piece: plain and formatted text,
/// mentions, code and quotes, then [`build`](Self::build) for the
/// `String`.
///
/// Every method appends to the end and returns the builder, so calls
/// chain. The text is not checked against Discord's limits (2000
/// characters for message content): for long text, cut the result into
/// messages with [`split_message`](super::split_message), which also keeps
/// code blocks intact.
///
/// The formatting methods (`push_bold`, `push_code`, ...) put their text
/// in as given, so it can contain formatting of its own. Text from users
/// goes through [`push_safe`](Self::push_safe), or
/// [`escape_markdown`](super::escape_markdown) before a formatting method, so it shows as typed.
/// Each is named `push_` and the function of [`format`](super) that it uses:
/// `push_code_block` for [`code_block`], `push_quote` for [`quote`].
///
/// The methods change the builder in place, so that a loop or an `if` can
/// add to it. To go on with it in later lines, keep it in a variable first:
/// `let mut text = MessageBuilder::new();`, then `text.push("..");`.
///
/// # Examples
///
/// ```
/// use rda_model::format::{MessageBuilder, escape_markdown};
/// use rda_model::id::UserId;
///
/// let user = UserId::new(80351110224678912).unwrap();
/// let text = MessageBuilder::new()
///     .push("Welcome, ")
///     .mention(user)
///     .push("! Your tag is ")
///     .push_bold(escape_markdown("*star*"))
///     .push_safe(" (@everyone)")
///     .newline()
///     .quote("Read the rules first.")
///     .build();
/// assert_eq!(
///     text,
///     "Welcome, <@80351110224678912>! Your tag is **\\*star\\*** \\(@\u{200b}everyone\\)\n> Read the rules first."
/// );
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct MessageBuilder {
    content: String,
}

impl MessageBuilder {
    /// An empty builder.
    pub const fn new() -> Self {
        Self {
            content: String::new(),
        }
    }

    /// Appends `text` as it is, markdown and mentions included.
    pub fn push(&mut self, text: impl AsRef<str>) -> &mut Self {
        self.content.push_str(text.as_ref());
        self
    }

    /// Appends `text` so it shows as typed: markdown is escaped
    /// ([`escape_markdown`](super::escape_markdown)) and mentions are broken as with
    /// [`escape_mentions`](super::escape_mentions), so `@everyone` or `<@id>`
    /// in it cannot ping. Links keep working, also those with an `@` in them.
    /// For text from users.
    pub fn push_safe(&mut self, text: impl AsRef<str>) -> &mut Self {
        self.push(escape_all(text.as_ref()))
    }

    /// Appends `text` in bold: `**text**`.
    pub fn push_bold(&mut self, text: impl AsRef<str>) -> &mut Self {
        self.push(bold(text.as_ref()))
    }

    /// Appends `text` in italics: `*text*`.
    pub fn push_italic(&mut self, text: impl AsRef<str>) -> &mut Self {
        self.push(italic(text.as_ref()))
    }

    /// Appends `text` underlined: `__text__`.
    pub fn push_underline(&mut self, text: impl AsRef<str>) -> &mut Self {
        self.push(underline(text.as_ref()))
    }

    /// Appends `text` struck through: `~~text~~` (see [`strikethrough`]).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::format::MessageBuilder;
    ///
    /// let price = MessageBuilder::new()
    ///     .push_strikethrough("10 coins")
    ///     .push(" 7 coins")
    ///     .build();
    /// assert_eq!(price, "~~10 coins~~ 7 coins");
    /// ```
    pub fn push_strikethrough(&mut self, text: impl AsRef<str>) -> &mut Self {
        self.push(strikethrough(text.as_ref()))
    }

    /// The same as [`push_strikethrough`](Self::push_strikethrough), under a
    /// shorter name.
    pub fn push_strike(&mut self, text: impl AsRef<str>) -> &mut Self {
        self.push_strikethrough(text)
    }

    /// Appends `text` as a spoiler, hidden until clicked: `||text||`.
    pub fn push_spoiler(&mut self, text: impl AsRef<str>) -> &mut Self {
        self.push(spoiler(text.as_ref()))
    }

    /// Appends `text` as inline code; backticks in it are kept (see
    /// [`code`]).
    pub fn push_code(&mut self, text: impl AsRef<str>) -> &mut Self {
        self.push(code(text.as_ref()))
    }

    /// The same as [`push_code_block`](Self::push_code_block), written as one
    /// word.
    pub fn push_codeblock(&mut self, language: &str, text: impl AsRef<str>) -> &mut Self {
        self.push_code_block(language, text)
    }

    /// Appends a code block highlighted as `language` (empty for none),
    /// on lines of its own: a line break is added first unless the text
    /// is empty or already ends with one, and the block ends with its
    /// closing fence (add [`newline`](Self::newline) to continue below
    /// it). A ``` in `text` cannot end the block early (see
    /// [`code_block`]).
    pub fn push_code_block(&mut self, language: &str, text: impl AsRef<str>) -> &mut Self {
        self.line_start();
        self.push(code_block(language, text.as_ref()))
    }

    /// Appends the mention of `target`: a user, role or channel, by ID or
    /// as an object (see [`Mentionable`]). Whether it pings is up to the
    /// message's allowed mentions; RDA allows none by default.
    pub fn mention(&mut self, target: impl Mentionable) -> &mut Self {
        let mention = target.to_mention();
        self.push(mention.to_string())
    }

    /// The same as [`push_quote`](Self::push_quote), under a shorter name.
    pub fn quote(&mut self, text: impl AsRef<str>) -> &mut Self {
        self.push_quote(text)
    }

    /// Appends every line of `text` as a block quote (`> `), on lines of
    /// its own: a line break is added first unless the text is empty or
    /// already ends with one.
    pub fn push_quote(&mut self, text: impl AsRef<str>) -> &mut Self {
        self.line_start();
        self.push(quote(text.as_ref()))
    }

    /// Appends a line break.
    pub fn newline(&mut self) -> &mut Self {
        self.push("\n")
    }

    /// The text so far. The builder can go on afterwards.
    pub fn build(&self) -> String {
        self.content.clone()
    }

    /// The text so far, without copying it.
    pub fn as_str(&self) -> &str {
        &self.content
    }

    /// The length of the text so far, in characters, as Discord counts
    /// its limits.
    pub fn char_count(&self) -> usize {
        self.content.chars().count()
    }

    /// Whether nothing was appended yet.
    pub fn is_empty(&self) -> bool {
        self.content.is_empty()
    }

    /// Starts a new line unless the text is empty or already ends a line.
    fn line_start(&mut self) {
        if !self.content.is_empty() && !self.content.ends_with('\n') {
            self.content.push('\n');
        }
    }
}

impl fmt::Display for MessageBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.content)
    }
}

impl From<MessageBuilder> for String {
    fn from(builder: MessageBuilder) -> Self {
        builder.content
    }
}

impl From<&mut MessageBuilder> for String {
    fn from(builder: &mut MessageBuilder) -> Self {
        builder.build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_are_appended_in_order() {
        let role = RoleId::new(165511591545143296).unwrap();
        let channel = ChannelId::new(103735883630395392).unwrap();
        let by_reference: &ChannelId = &channel;
        let mut builder = MessageBuilder::new();
        assert!(builder.is_empty());
        builder
            .push_italic("a")
            .push_underline("b")
            .push_strike("c")
            .push_spoiler("d")
            .push_code("e`f")
            .mention(role)
            .mention(by_reference)
            .mention(channel.mention());
        assert_eq!(
            builder.as_str(),
            "*a*__b__~~c~~||d||``e`f``<@&165511591545143296><#103735883630395392><#103735883630395392>"
        );
        assert_eq!(builder.to_string(), builder.build());
    }

    #[test]
    fn blocks_start_on_their_own_line() {
        let text = MessageBuilder::new()
            .push("Result:")
            .push_codeblock("rs", "let x = 1;")
            .newline()
            .quote("one\ntwo")
            .build();
        assert_eq!(text, "Result:\n```rs\nlet x = 1;\n```\n> one\n> two");
        assert_eq!(MessageBuilder::new().quote("q").build(), "> q");
        let text: String = MessageBuilder::new().push("a\n").quote("q").into();
        assert_eq!(text, "a\n> q");
    }

    #[test]
    fn short_names_do_the_same_as_the_full_ones() {
        let full = MessageBuilder::new()
            .push_strikethrough("a")
            .push_code_block("rs", "b")
            .push_quote("c")
            .build();
        let short = MessageBuilder::new()
            .push_strike("a")
            .push_codeblock("rs", "b")
            .quote("c")
            .build();
        assert_eq!(full, short);
        assert_eq!(full, "~~a~~\n```rs\nb\n```\n> c");
    }

    #[test]
    fn safe_text_cannot_ping_or_format() {
        let mut builder = MessageBuilder::new();
        builder.push_safe("@here <@1> **x**");
        assert_eq!(
            builder.as_str(),
            "@\u{200b}here <@\u{200b}1\\> \\*\\*x\\*\\*"
        );
        assert_eq!(builder.char_count(), builder.as_str().chars().count());
        assert_eq!(String::from(builder.clone()), builder.build());
    }
}
