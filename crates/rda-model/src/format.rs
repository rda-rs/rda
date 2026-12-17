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

use crate::id::{ChannelId, CommandId, EmojiId, GuildId, MessageId, RoleId, UserId};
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

impl crate::user::User {
    /// The user's mention, `<@id>`: the same as
    /// [`UserId::mention`] on [`id`](Self::id).
    ///
    /// A mention in a message's text pings no one by default: messages sent
    /// by RDA allow no mentions unless their `mentions` setting says
    /// otherwise.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::user::User;
    ///
    /// fn greeting(user: &User) -> String {
    ///     format!("Welcome, {}!", user.mention())
    /// }
    /// # let _ = greeting;
    /// ```
    pub fn mention(&self) -> Mention {
        self.id.mention()
    }
}

impl crate::guild::GuildMember {
    /// The member's mention, `<@id>`, by the member's
    /// [user](Self::user) ID. Discord shows it with the member's server
    /// nickname.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::guild::GuildMember;
    ///
    /// fn joined(member: &GuildMember) -> String {
    ///     format!("{} joined the server.", member.mention())
    /// }
    /// # let _ = joined;
    /// ```
    pub fn mention(&self) -> Mention {
        self.user.id.mention()
    }
}

impl crate::guild::GuildRole {
    /// The role's mention, `<@&id>`: the same as [`RoleId::mention`] on
    /// [`id`](Self::id).
    ///
    /// Mentioning the @everyone role this way (its ID is the guild's ID)
    /// shows `@@everyone` rather than pinging; write the literal text
    /// `@everyone` for that.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::guild::GuildRole;
    ///
    /// fn granted(role: &GuildRole) -> String {
    ///     format!("You now have {}.", role.mention())
    /// }
    /// # let _ = granted;
    /// ```
    // discord: developers/reference.mdx, "Message Formatting" (`<@&ROLE_ID>`;
    // `@everyone` and `@here` are plain text, not role mentions).
    pub fn mention(&self) -> Mention {
        self.id.mention()
    }
}

impl crate::guild::GuildChannel {
    /// The channel's mention, `<#id>`: a link to the channel. The same as
    /// [`ChannelId::mention`] on [`id`](Self::id).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::guild::GuildChannel;
    ///
    /// fn moved(channel: &GuildChannel) -> String {
    ///     format!("Let's continue in {}.", channel.mention())
    /// }
    /// # let _ = moved;
    /// ```
    pub fn mention(&self) -> Mention {
        self.id.mention()
    }
}

impl crate::channel::Thread {
    /// The thread's mention, `<#id>`: a link to the thread. The same as
    /// [`ChannelId::mention`] on [`id`](Self::id).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::channel::Thread;
    ///
    /// fn opened(thread: &Thread) -> String {
    ///     format!("Your ticket is {}.", thread.mention())
    /// }
    /// # let _ = opened;
    /// ```
    pub fn mention(&self) -> Mention {
        self.id.mention()
    }
}

impl crate::interaction::ResolvedChannel {
    /// The channel's mention, `<#id>`: a link to the channel. The same as
    /// [`ChannelId::mention`] on [`id`](Self::id).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::interaction::ResolvedChannel;
    ///
    /// fn chosen(channel: &ResolvedChannel) -> String {
    ///     format!("Logs go to {} now.", channel.mention())
    /// }
    /// # let _ = chosen;
    /// ```
    pub fn mention(&self) -> Mention {
        self.id.mention()
    }
}

impl crate::channel::Channel {
    /// The channel's ID, whatever its kind; `None` only for a channel of a
    /// kind this version of RDA does not know whose raw object carries no
    /// readable `id`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::channel::Channel;
    ///
    /// let channel: Channel =
    ///     serde_json::from_str(r#"{"id": "41771983423143937", "type": 99}"#).unwrap();
    /// assert_eq!(channel.id().map(|id| id.get()), Some(41771983423143937));
    /// ```
    pub fn id(&self) -> Option<ChannelId> {
        match self {
            Self::Guild(channel) => Some(channel.id),
            Self::Dm(channel) => Some(channel.id),
            Self::GroupDm(channel) => Some(channel.id),
            Self::Thread(channel) => Some(channel.id),
            Self::Unknown { raw, .. } => raw.get("id")?.as_str()?.parse().ok(),
        }
    }

    /// The channel's mention, `<#id>`: a link to the channel; `None` when
    /// the [ID](Self::id) is unknown.
    ///
    /// A DM or group DM mention opens the conversation only for its
    /// participants.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::channel::Channel;
    ///
    /// fn link(channel: &Channel) -> String {
    ///     channel
    ///         .mention()
    ///         .map_or_else(|| "an unknown channel".to_owned(), |mention| mention.to_string())
    /// }
    /// # let _ = link;
    /// ```
    pub fn mention(&self) -> Option<Mention> {
        self.id().map(ChannelId::mention)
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

/// A link that opens the message in Discord; `guild` is `None` for a
/// message in a DM.
pub fn message_link(guild: Option<GuildId>, channel: ChannelId, message: MessageId) -> String {
    match guild {
        Some(guild) => format!("https://discord.com/channels/{guild}/{channel}/{message}"),
        None => format!("https://discord.com/channels/@me/{channel}/{message}"),
    }
}

/// A link that opens the channel in Discord; `guild` is `None` for a DM.
pub fn channel_link(guild: Option<GuildId>, channel: ChannelId) -> String {
    match guild {
        Some(guild) => format!("https://discord.com/channels/{guild}/{channel}"),
        None => format!("https://discord.com/channels/@me/{channel}"),
    }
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

/// `text` between the Unicode marks FIRST STRONG ISOLATE (U+2068) and POP
/// DIRECTIONAL ISOLATE (U+2069), so a user name written right to left
/// (Arabic, Hebrew) cannot reorder the text around it.
///
/// Use it for user-chosen names (user names, nicknames, server and
/// channel names) put into a sentence. Mentions, IDs and command names
/// need no isolation, and the placeholders of a Fluent translation are
/// isolated already. Marks that are already present are not doubled when
/// the whole text is isolated.
///
/// ```
/// use rda_model::format::isolate;
///
/// assert_eq!(isolate("Ana"), "\u{2068}Ana\u{2069}");
/// assert_eq!(format!("{} joined", isolate("שרה")), "\u{2068}שרה\u{2069} joined");
/// ```
pub fn isolate(text: &str) -> String {
    if text.starts_with('\u{2068}') && text.ends_with('\u{2069}') && text.chars().count() >= 2 {
        return text.to_owned();
    }
    format!("\u{2068}{text}\u{2069}")
}

/// The smallest limit [`split_message`] accepts: room for a reopened code
/// block fence, its closing fence and some text.
pub const MIN_SPLIT_LIMIT: usize = 32;

/// Splits `text` into messages of at most `limit` characters (Discord's is
/// 2000 for message content).
///
/// It cuts after the last line break that fits, else after the last
/// space, else in the middle of a word. A code block open at a cut is
/// closed at the end of that chunk and reopened, with its language, at the
/// start of the next, so every chunk renders on its own. Line breaks at a
/// cut are dropped; text that fits is returned whole.
///
/// # Panics
///
/// When `limit` is below [`MIN_SPLIT_LIMIT`].
///
/// # Examples
///
/// ```
/// use rda_model::format::split_message;
///
/// let text = format!("```rs\n{}```", "let x = 1;\n".repeat(10));
/// let chunks = split_message(&text, 64);
/// assert!(chunks.iter().all(|chunk| chunk.chars().count() <= 64));
/// assert!(chunks.iter().all(|chunk| chunk.starts_with("```rs\n") && chunk.ends_with("```")));
/// ```
pub fn split_message(text: &str, limit: usize) -> Vec<String> {
    assert!(
        limit >= MIN_SPLIT_LIMIT,
        "split_message limit {limit} is below the minimum of {MIN_SPLIT_LIMIT}"
    );
    const CLOSE: &str = "\n```";
    let mut chunks = Vec::new();
    let mut rest = text;
    // The language of the code block open at the start of `rest`.
    let mut open: Option<String> = None;
    loop {
        let prefix = open.as_ref().map(|language| format!("```{language}\n"));
        let prefix_len = prefix.as_ref().map_or(0, |prefix| prefix.chars().count());
        if prefix_len + rest.chars().count() <= limit {
            if !rest.is_empty() || prefix.is_none() {
                chunks.push(format!("{}{rest}", prefix.unwrap_or_default()));
            }
            break;
        }
        // Leave room to close a block that is open at the cut.
        let budget = limit - prefix_len - CLOSE.len();
        let window_end = rest
            .char_indices()
            .nth(budget)
            .map_or(rest.len(), |(index, _)| index);
        let window = &rest[..window_end];
        let cut = window
            .rfind('\n')
            .or_else(|| window.rfind(' '))
            .filter(|&index| index > 0)
            .map_or(window_end, |index| index + 1);
        let piece = &rest[..cut];
        open = fence_state(piece, open);
        let mut chunk = prefix.unwrap_or_default();
        chunk.push_str(piece.trim_end_matches(['\n', ' ']));
        if open.is_some() {
            chunk.push_str(CLOSE);
        }
        chunks.push(chunk);
        rest = rest[cut..].trim_start_matches('\n');
    }
    chunks
}

/// Which code block is open after `piece`, given the one open before it:
/// each ``` toggles, and an opening fence's language is the word after it.
fn fence_state(piece: &str, mut open: Option<String>) -> Option<String> {
    let mut rest = piece;
    while let Some(index) = rest.find("```") {
        rest = &rest[index + 3..];
        open = match open {
            Some(_) => None,
            None => Some(
                rest.chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '_'))
                    .collect(),
            ),
        };
    }
    open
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
    fn isolation_wraps_once() {
        assert_eq!(isolate(""), "\u{2068}\u{2069}");
        assert_eq!(isolate(&isolate("Ana")), isolate("Ana"));
        assert_eq!(isolate("\u{2068}"), "\u{2068}\u{2068}\u{2069}");
    }

    #[test]
    fn split_prefers_line_breaks_then_spaces() {
        let text = format!("{}\n{}", "a".repeat(20), "b ".repeat(30));
        let chunks = split_message(&text, 32);
        assert_eq!(chunks[0], "a".repeat(20));
        assert!(
            chunks.iter().all(|chunk| chunk.chars().count() <= 32),
            "{chunks:?}"
        );
        assert_eq!(chunks.concat().replace([' ', 'a'], "").len(), 30);
        assert_eq!(split_message("short", 2000), ["short"]);
        assert_eq!(split_message("", 2000), [""]);
        let word = "x".repeat(70);
        let parts = split_message(&word, 32);
        assert_eq!(parts.concat(), word);
    }

    #[test]
    fn split_closes_and_reopens_code_blocks() {
        let text = format!("Intro\n```py\n{}```\nAfter", "print(1)\n".repeat(12));
        let chunks = split_message(&text, 48);
        assert!(
            chunks.iter().all(|chunk| chunk.chars().count() <= 48),
            "{chunks:?}"
        );
        for chunk in &chunks {
            assert_eq!(chunk.matches("```").count() % 2, 0, "unbalanced: {chunk:?}");
        }
        assert!(
            chunks[1..chunks.len() - 1]
                .iter()
                .all(|chunk| chunk.starts_with("```py\n"))
        );
        assert!(chunks.last().unwrap().ends_with("After"));
        let lines: usize = chunks
            .iter()
            .map(|chunk| chunk.matches("print(1)").count())
            .sum();
        assert_eq!(lines, 12);
    }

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
