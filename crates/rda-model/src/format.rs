//! Discord's message formatting: mentions, timestamps and markdown.
//!
//! Mentions come from the IDs themselves (`user_id.mention()`), timestamps
//! from [`Timestamp::format`], and the markdown helpers are plain functions
//! that return `String`s:
//!
//! ```
//! use rda_model::format::{bold, escape_markdown};
//! use rda_model::id::UserId;
//!
//! let user = UserId::new(80351110224678912).unwrap();
//! let text = format!("{} won {}", user.mention(), bold(&escape_markdown("*1st*")));
//! assert_eq!(text, r"<@80351110224678912> won **\*1st\***");
//! ```
//!
//! A mention in a message's text pings no one by default: messages sent by
//! RDA allow no mentions unless their `mentions` setting says otherwise.

// discord: developers/reference.mdx, "Message Formatting".

use std::fmt;

use crate::id::{ChannelId, CommandId, EmojiId, RoleId, UserId};
use crate::timestamp::Timestamp;

/// A mention, written as Discord's message markup when displayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mention(MentionKind);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum MentionKind {
    User(UserId),
    Role(RoleId),
    Channel(ChannelId),
}

impl fmt::Display for Mention {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            MentionKind::User(id) => write!(f, "<@{id}>"),
            MentionKind::Role(id) => write!(f, "<@&{id}>"),
            MentionKind::Channel(id) => write!(f, "<#{id}>"),
        }
    }
}

impl Mention {
    /// The mentioned user, for a user mention.
    pub const fn user(self) -> Option<UserId> {
        match self.0 {
            MentionKind::User(id) => Some(id),
            _ => None,
        }
    }

    /// The mentioned role, for a role mention.
    pub const fn role(self) -> Option<RoleId> {
        match self.0 {
            MentionKind::Role(id) => Some(id),
            _ => None,
        }
    }

    /// The linked channel, for a channel mention.
    pub const fn channel(self) -> Option<ChannelId> {
        match self.0 {
            MentionKind::Channel(id) => Some(id),
            _ => None,
        }
    }
}

impl UserId {
    /// The user's mention, `<@id>`.
    pub const fn mention(self) -> Mention {
        Mention(MentionKind::User(self))
    }
}

impl RoleId {
    /// The role's mention, `<@&id>`.
    pub const fn mention(self) -> Mention {
        Mention(MentionKind::Role(self))
    }
}

impl ChannelId {
    /// The channel's mention, `<#id>`: a link to the channel.
    pub const fn mention(self) -> Mention {
        Mention(MentionKind::Channel(self))
    }
}

/// A clickable mention of the slash command `name` (with its subcommand
/// path, such as `"tag add"`) whose ID is `id`: `</name:id>`.
pub fn command_mention(name: &str, id: CommandId) -> String {
    format!("</{name}:{id}>")
}

/// A custom emoji in message text: `<:name:id>`, or `<a:name:id>` when
/// `animated`.
pub fn custom_emoji(name: &str, id: EmojiId, animated: bool) -> String {
    let prefix = if animated { "a" } else { "" };
    format!("<{prefix}:{name}:{id}>")
}

/// How a [`Timestamp`] is shown. Every reader sees it in their own time
/// zone and language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TimestampStyle {
    /// `16:20`
    ShortTime,
    /// `16:20:30`
    MediumTime,
    /// `20/04/2021`
    ShortDate,
    /// `April 20, 2021`
    LongDate,
    /// `April 20, 2021 at 16:20`; Discord's default.
    #[default]
    LongDateShortTime,
    /// `Tuesday, April 20, 2021 at 16:20`
    FullDateShortTime,
    /// `20/04/2021, 16:20`
    ShortDateShortTime,
    /// `20/04/2021, 16:20:30`
    ShortDateMediumTime,
    /// `4 years ago`, kept up to date by the client.
    Relative,
}

impl TimestampStyle {
    /// The style's letter in `<t:secs:letter>`.
    pub const fn letter(self) -> char {
        match self {
            Self::ShortTime => 't',
            Self::MediumTime => 'T',
            Self::ShortDate => 'd',
            Self::LongDate => 'D',
            Self::LongDateShortTime => 'f',
            Self::FullDateShortTime => 'F',
            Self::ShortDateShortTime => 's',
            Self::ShortDateMediumTime => 'S',
            Self::Relative => 'R',
        }
    }
}

/// A [`Timestamp`] written as `<t:secs:style>`, from [`Timestamp::format`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FormattedTimestamp {
    timestamp: Timestamp,
    style: TimestampStyle,
}

impl fmt::Display for FormattedTimestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "<t:{}:{}>",
            self.timestamp.as_unix_secs(),
            self.style.letter()
        )
    }
}

impl Timestamp {
    /// The timestamp as message markup that every reader sees in their own
    /// time zone and language: the recommended way to show a date. Make one
    /// for "now" from the bot's clock (`Timestamp::from_wall(clock.wall())`);
    /// the model never reads the system clock itself.
    pub const fn format(self, style: TimestampStyle) -> FormattedTimestamp {
        FormattedTimestamp {
            timestamp: self,
            style,
        }
    }
}

/// `**text**`
pub fn bold(text: &str) -> String {
    format!("**{text}**")
}

/// `*text*`
pub fn italic(text: &str) -> String {
    format!("*{text}*")
}

/// `__text__`
pub fn underline(text: &str) -> String {
    format!("__{text}__")
}

/// `~~text~~`
pub fn strikethrough(text: &str) -> String {
    format!("~~{text}~~")
}

/// `||text||`: hidden until clicked.
pub fn spoiler(text: &str) -> String {
    format!("||{text}||")
}

/// Inline code. Backticks in `text` are kept by choosing a longer fence and
/// padding with spaces where needed.
pub fn code(text: &str) -> String {
    let fence = "`".repeat(longest_run(text, '`') + 1);
    if text.starts_with('`') || text.ends_with('`') {
        format!("{fence} {text} {fence}")
    } else {
        format!("{fence}{text}{fence}")
    }
}

/// A code block, highlighted as `language` (empty for none). A ``` in
/// `text` is broken with a zero-width space so it cannot end the block.
pub fn code_block(language: &str, text: &str) -> String {
    let text = text.replace("```", "`\u{200b}``");
    let newline = if text.ends_with('\n') { "" } else { "\n" };
    format!("```{language}\n{text}{newline}```")
}

/// Every line of `text` as a block quote (`> `).
pub fn quote(text: &str) -> String {
    text.lines()
        .map(|line| format!("> {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A heading of `level` 1 to 3 (`#`, `##`, `###`; other values are clamped).
pub fn heading(level: u8, text: &str) -> String {
    format!("{} {text}", "#".repeat(usize::from(level.clamp(1, 3))))
}

/// Small grey text under a line (`-# text`).
pub fn subtext(text: &str) -> String {
    format!("-# {text}")
}

/// A masked link: `[text](url)`. The URL is wrapped in `<>` so it shows
/// no embed preview.
pub fn hyperlink(text: &str, url: &str) -> String {
    format!("[{text}](<{url}>)")
}

/// `text` with markdown characters escaped, so it shows as typed: for
/// user-provided text placed inside a formatted message.
pub fn escape_markdown(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(
            c,
            '\\' | '*' | '_' | '~' | '`' | '|' | '>' | '#' | '-' | '[' | ']' | '(' | ')'
        ) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// `text` with mentions broken by a zero-width space (`@everyone`,
/// `@here`, `<@id>`, `<@&id>`), so they show as text and can never ping,
/// whatever the message allows.
pub fn escape_mentions(text: &str) -> String {
    text.replace('@', "@\u{200b}")
}

fn longest_run(text: &str, target: char) -> usize {
    let (mut longest, mut run) = (0, 0);
    for c in text.chars() {
        run = if c == target { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    longest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_follow_discords_markup() {
        assert_eq!(UserId::new(1).unwrap().mention().to_string(), "<@1>");
        assert_eq!(RoleId::new(2).unwrap().mention().to_string(), "<@&2>");
        assert_eq!(ChannelId::new(3).unwrap().mention().to_string(), "<#3>");
        assert_eq!(
            command_mention("tag add", CommandId::new(4).unwrap()),
            "</tag add:4>"
        );
        assert_eq!(
            custom_emoji("wave", EmojiId::new(5).unwrap(), true),
            "<a:wave:5>"
        );
    }

    #[test]
    fn timestamps_use_whole_seconds_and_the_style_letter() {
        let timestamp = Timestamp::from_unix_millis(1_618_953_630_999).unwrap();
        assert_eq!(
            timestamp.format(TimestampStyle::Relative).to_string(),
            "<t:1618953630:R>"
        );
        assert_eq!(
            timestamp.format(TimestampStyle::default()).to_string(),
            "<t:1618953630:f>"
        );
    }

    #[test]
    fn code_keeps_backticks() {
        assert_eq!(code("a"), "`a`");
        assert_eq!(code("a`b"), "``a`b``");
        assert_eq!(code("`a"), "`` `a ``");
        assert_eq!(code_block("rs", "x```y"), "```rs\nx`\u{200b}``y\n```");
    }

    #[test]
    fn markdown_helpers() {
        assert_eq!(quote("a\nb"), "> a\n> b");
        assert_eq!(heading(9, "Big"), "### Big");
        assert_eq!(
            hyperlink("docs", "https://example.com"),
            "[docs](<https://example.com>)"
        );
        assert_eq!(escape_markdown("**hi**_"), r"\*\*hi\*\*\_");
        assert_eq!(
            escape_mentions("@everyone <@1>"),
            "@\u{200b}everyone <@\u{200b}1>"
        );
    }
}
