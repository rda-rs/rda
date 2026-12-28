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

mod builder;
mod clean;
mod escape;
mod find;
mod text;

pub use self::builder::{Mentionable, MessageBuilder};
pub use self::clean::{ContentSafe, MentionNames, content_safe, strip_markdown};
pub use self::escape::{escape_markdown, escape_mentions};
pub use self::find::{FindCustomEmojis, FindMentions};
pub use self::text::{duration, fill, join_fitting, placeholders, safe, truncate};

use crate::id::marker::GenericMarker;
use crate::id::{
    ChannelId, CommandId, EmojiId, GuildId, Id, MessageId, RoleId, ScheduledEventId, UserId,
};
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
    /// Parses a user, role or channel mention: `<@id>`, the deprecated
    /// `<@!id>` (read like `<@id>`), `<@&id>` or `<#id>`. The whole text
    /// must be the mention; anything else, a raw ID included, is `None`.
    ///
    /// The ID inside must be a non-zero decimal number that fits a `u64`.
    /// Other markup (slash commands, custom emojis, timestamps, game
    /// profiles `<@$id>`) is not a mention and gives `None`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::format::Mention;
    /// use rda_model::id::{ChannelId, RoleId, UserId};
    ///
    /// let mention = Mention::parse("<@!80351110224678912>").unwrap();
    /// assert_eq!(mention.user(), UserId::new(80351110224678912));
    /// assert_eq!(mention.to_string(), "<@80351110224678912>");
    /// assert_eq!(Mention::parse("<@&165511591545143296>").unwrap().role(), RoleId::new(165511591545143296));
    /// assert_eq!(Mention::parse("<#103735883630395392>").unwrap().channel(), ChannelId::new(103735883630395392));
    /// assert!(Mention::parse("80351110224678912").is_none());
    /// ```
    pub fn parse(text: &str) -> Option<Self> {
        let inner = text.strip_prefix('<')?.strip_suffix('>')?;
        if let Some(id) = inner.strip_prefix("@&") {
            Some(Self(MentionKind::Role(id.parse().ok()?)))
        } else if let Some(id) = inner.strip_prefix('@') {
            let id = id.strip_prefix('!').unwrap_or(id);
            Some(Self(MentionKind::User(id.parse().ok()?)))
        } else {
            let id = inner.strip_prefix('#')?;
            Some(Self(MentionKind::Channel(id.parse().ok()?)))
        }
    }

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

    /// The user of a user mention, `<@id>` or the deprecated `<@!id>`;
    /// `None` for anything else, a raw ID or a role mention included. See
    /// [`Mention::parse`].
    ///
    /// ```
    /// use rda_model::id::UserId;
    ///
    /// assert_eq!(UserId::from_mention("<@80351110224678912>"), UserId::new(80351110224678912));
    /// assert_eq!(UserId::from_mention("<@&80351110224678912>"), None);
    /// ```
    pub fn from_mention(text: &str) -> Option<Self> {
        Mention::parse(text)?.user()
    }
}

impl RoleId {
    /// The role's mention, `<@&id>`.
    pub const fn mention(self) -> Mention {
        Mention(MentionKind::Role(self))
    }

    /// The role of a role mention, `<@&id>`; `None` for anything else. See
    /// [`Mention::parse`].
    pub fn from_mention(text: &str) -> Option<Self> {
        Mention::parse(text)?.role()
    }
}

impl ChannelId {
    /// The channel's mention, `<#id>`: a link to the channel.
    pub const fn mention(self) -> Mention {
        Mention(MentionKind::Channel(self))
    }

    /// The channel of a channel mention, `<#id>`; `None` for anything
    /// else. See [`Mention::parse`].
    pub fn from_mention(text: &str) -> Option<Self> {
        Mention::parse(text)?.channel()
    }
}

/// A clickable mention of the slash command `name` (with its subcommand
/// path, such as `"tag add"`) whose ID is `id`: `</name:id>`.
pub fn command_mention(name: &str, id: CommandId) -> String {
    format!("</{name}:{id}>")
}

/// A mention of a game's profile: `<@$game>`. `game` is the ID of the game;
/// one of another type, such as an `ApplicationId`, becomes it with
/// [`cast`](Id::cast).
// discord: developers/reference.mdx, "Message Formatting": "Game profile".
pub fn game_mention(game: Id<GenericMarker>) -> String {
    format!("<@${game}>")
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

/// The link of the invite `code`: `https://discord.gg/code`. An invite
/// itself has `Invite::url`.
pub fn invite_link(code: &str) -> String {
    format!("https://discord.gg/{code}")
}

/// A link that opens the channel in Discord; `guild` is `None` for a DM.
pub fn channel_link(guild: Option<GuildId>, channel: ChannelId) -> String {
    match guild {
        Some(guild) => format!("https://discord.com/channels/{guild}/{channel}"),
        None => format!("https://discord.com/channels/@me/{channel}"),
    }
}

/// A link to the scheduled event `event` of `guild`. In a message it shows
/// a card with the event and an "Interested" button.
///
/// ```
/// use rda_model::format::scheduled_event_link;
/// use rda_model::id::{GuildId, ScheduledEventId};
///
/// let link = scheduled_event_link(GuildId::new(1).unwrap(), ScheduledEventId::new(2).unwrap());
/// assert_eq!(link, "https://discord.com/events/1/2");
/// ```
// The docs do not show this address; it is what the client copies with
// "Copy Event Link", and what discord.js and discord.py build.
pub fn scheduled_event_link(guild: GuildId, event: ScheduledEventId) -> String {
    format!("https://discord.com/events/{guild}/{event}")
}

/// A page of the server the reader is in, such as "Channels & Roles", as a
/// clickable mention: put it in a message's text.
///
/// It leads to the page of the server where the message is, so it has no use
/// in a direct message, and the page must be on in that server.
///
/// ```
/// use rda_model::format::GuildNavigation;
///
/// let text = format!("Pick your roles in {}.", GuildNavigation::Customize);
/// assert_eq!(text, "Pick your roles in <id:customize>.");
/// ```
// discord: developers/reference.mdx, "Guild Navigation Types".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GuildNavigation {
    /// "Channels & Roles", with the questions of the server's onboarding:
    /// `<id:customize>`.
    Customize,
    /// "Browse Channels": `<id:browse>`.
    Browse,
    /// The Server Guide: `<id:guide>`.
    Guide,
    /// The list of Linked Roles: `<id:linked-roles>`.
    LinkedRoles,
    /// One Linked Role, which opens the window to connect an account for it:
    /// `<id:linked-roles:id>`.
    LinkedRole(RoleId),
}

impl fmt::Display for GuildNavigation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Customize => f.write_str("<id:customize>"),
            Self::Browse => f.write_str("<id:browse>"),
            Self::Guide => f.write_str("<id:guide>"),
            Self::LinkedRoles => f.write_str("<id:linked-roles>"),
            Self::LinkedRole(role) => write!(f, "<id:linked-roles:{role}>"),
        }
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

    /// The style of a letter in `<t:secs:letter>`; `None` for a letter that
    /// stands for none.
    pub const fn from_letter(letter: char) -> Option<Self> {
        Some(match letter {
            't' => Self::ShortTime,
            'T' => Self::MediumTime,
            'd' => Self::ShortDate,
            'D' => Self::LongDate,
            'f' => Self::LongDateShortTime,
            'F' => Self::FullDateShortTime,
            's' => Self::ShortDateShortTime,
            'S' => Self::ShortDateMediumTime,
            'R' => Self::Relative,
            _ => return None,
        })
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
    /// The time of a timestamp in message markup, `<t:secs>` or
    /// `<t:secs:style>`. The whole text must be the markup; `None` for
    /// anything else, an unknown style or a time out of range included.
    ///
    /// ```
    /// use rda_model::timestamp::Timestamp;
    ///
    /// let start = Timestamp::from_markup("<t:1618953630:R>").unwrap();
    /// assert_eq!(start.as_unix_secs(), 1_618_953_630);
    /// assert_eq!(Timestamp::from_markup("<t:1618953630>"), Some(start));
    /// assert_eq!(Timestamp::from_markup("1618953630"), None);
    /// ```
    // discord: developers/reference.mdx, "Message Formatting" (seconds, an
    // optional style).
    pub fn from_markup(text: &str) -> Option<Self> {
        let inner = text.strip_prefix("<t:")?.strip_suffix('>')?;
        let (seconds, style) = match inner.split_once(':') {
            Some((seconds, style)) => (seconds, Some(style)),
            None => (inner, None),
        };
        if let Some(style) = style {
            let mut letters = style.chars();
            TimestampStyle::from_letter(letters.next()?)?;
            if letters.next().is_some() {
                return None;
            }
        }
        // `parse` takes a leading `+`, which the markup has not.
        if seconds.starts_with('+') {
            return None;
        }
        Self::from_unix_millis(seconds.parse::<i64>().ok()?.checked_mul(1000)?)
    }

    /// The timestamp as message markup that every reader sees in their own
    /// time zone and language: the recommended way to show a date. Make one
    /// for "now" from the bot's clock (`ctx.now()` in a handler, or
    /// `Timestamp::from_wall(clock.wall())`), and move it with `+` and `-`
    /// and a `Duration`; the model never reads the system clock itself.
    pub const fn format(self, style: TimestampStyle) -> FormattedTimestamp {
        FormattedTimestamp {
            timestamp: self,
            style,
        }
    }

    /// `<t:secs:R>`: relative to the reader's time, such as "in 2 hours"
    /// or "4 years ago", kept up to date by the client. Short for
    /// [`format`](Self::format)`(`[`TimestampStyle::Relative`]`)`.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use rda_model::timestamp::Timestamp;
    ///
    /// let start = Timestamp::from_unix_millis(1_618_935_600_000).unwrap();
    /// let due = start + Duration::from_secs(2 * 60 * 60);
    /// assert_eq!(due.relative().to_string(), "<t:1618942800:R>");
    /// assert_eq!(due.long_date().to_string(), "<t:1618942800:D>");
    /// ```
    pub const fn relative(self) -> FormattedTimestamp {
        self.format(TimestampStyle::Relative)
    }

    /// `<t:secs:t>`, such as "16:20". Short for
    /// [`format`](Self::format)`(`[`TimestampStyle::ShortTime`]`)`.
    pub const fn short_time(self) -> FormattedTimestamp {
        self.format(TimestampStyle::ShortTime)
    }

    /// `<t:secs:T>`, such as "16:20:30". Short for
    /// [`format`](Self::format)`(`[`TimestampStyle::MediumTime`]`)`.
    pub const fn medium_time(self) -> FormattedTimestamp {
        self.format(TimestampStyle::MediumTime)
    }

    /// `<t:secs:d>`, such as "20/04/2021". Short for
    /// [`format`](Self::format)`(`[`TimestampStyle::ShortDate`]`)`.
    pub const fn short_date(self) -> FormattedTimestamp {
        self.format(TimestampStyle::ShortDate)
    }

    /// `<t:secs:D>`, such as "April 20, 2021". Short for
    /// [`format`](Self::format)`(`[`TimestampStyle::LongDate`]`)`.
    pub const fn long_date(self) -> FormattedTimestamp {
        self.format(TimestampStyle::LongDate)
    }

    /// `<t:secs:f>`, such as "April 20, 2021 at 16:20", which is also how
    /// Discord shows `<t:secs>` without a style. Short for
    /// [`format`](Self::format)`(`[`TimestampStyle::LongDateShortTime`]`)`.
    pub const fn long_date_short_time(self) -> FormattedTimestamp {
        self.format(TimestampStyle::LongDateShortTime)
    }

    /// `<t:secs:F>`, such as "Tuesday, April 20, 2021 at 16:20". Short for
    /// [`format`](Self::format)`(`[`TimestampStyle::FullDateShortTime`]`)`.
    pub const fn full_date_short_time(self) -> FormattedTimestamp {
        self.format(TimestampStyle::FullDateShortTime)
    }

    /// `<t:secs:s>`, such as "20/04/2021, 16:20". Short for
    /// [`format`](Self::format)`(`[`TimestampStyle::ShortDateShortTime`]`)`.
    pub const fn short_date_short_time(self) -> FormattedTimestamp {
        self.format(TimestampStyle::ShortDateShortTime)
    }

    /// `<t:secs:S>`, such as "20/04/2021, 16:20:30". Short for
    /// [`format`](Self::format)`(`[`TimestampStyle::ShortDateMediumTime`]`)`.
    pub const fn short_date_medium_time(self) -> FormattedTimestamp {
        self.format(TimestampStyle::ShortDateMediumTime)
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

/// A code block, highlighted as `language` (empty for none). Three or more
/// backticks in a row in `text` are broken with zero-width spaces, so they
/// cannot end the block.
pub fn code_block(language: &str, text: &str) -> String {
    let mut broken = String::with_capacity(text.len());
    for (at, c) in text.char_indices() {
        broken.push(c);
        // Looked at from every backtick: what is left of a longer run has
        // to be broken again.
        if text[at..].starts_with("```") {
            broken.push('\u{200b}');
        }
    }
    let newline = if text.ends_with('\n') { "" } else { "\n" };
    format!("```{language}\n{broken}{newline}```")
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

/// The longest language repeated when [`split_message`] reopens a code
/// block: with both fences it leaves room for text within
/// [`MIN_SPLIT_LIMIT`]. No language Discord highlights has a longer name.
const MAX_REOPENED_LANGUAGE: usize = 16;

/// Splits `text` into messages of at most `limit` characters (Discord's is
/// 2000 for message content).
///
/// It cuts after the last line break that fits, else after the last
/// space, else in the middle of a word. A code block open at a cut is
/// closed at the end of that chunk and reopened, with its language, at the
/// start of the next, so every chunk renders on its own (a language of more
/// than 16 characters is left out there). Line breaks at a cut are dropped;
/// text that fits is returned whole. No chunk is blank, since Discord
/// refuses such messages; only a text that is blank itself comes back as
/// one blank chunk.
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
            if chunks.is_empty() || carries_text(rest, open.as_deref()) {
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
        // A cut that leaves only whitespace or a fence before it would send
        // a blank message.
        let cut = ['\n', ' ']
            .into_iter()
            .filter_map(|separator| window.rfind(separator))
            .map(|index| index + 1)
            .find(|&cut| carries_text(&rest[..cut], open.as_deref()))
            .unwrap_or_else(|| before_fence(rest, window_end, open.is_some()));
        let piece = &rest[..cut];
        if !carries_text(piece, open.as_deref()) {
            open = fence_state(piece, open);
            rest = rest[cut..].trim_start_matches('\n');
            continue;
        }
        open = fence_state(piece, open);
        let mut chunk = prefix.unwrap_or_default();
        chunk.push_str(piece.trim_end_matches(['\n', ' ']));
        if open.is_some() {
            chunk.push_str(CLOSE);
        }
        chunks.push(chunk);
        rest = rest[cut..].trim_start_matches('\n');
        // The block ends right at the cut: it is closed already, so its own
        // closing fence would only open a new one.
        if open.is_some()
            && let Some(after) = rest.strip_prefix("```")
        {
            open = None;
            rest = after.trim_start_matches('\n');
        }
    }
    if chunks.is_empty() {
        chunks.push(String::new());
    }
    chunks
}

/// `cut`, or the start of the code fence it would cut in two. The fence that
/// opens a block (`open` says whether the first one closes one instead)
/// goes up to the end of its language line.
fn before_fence(text: &str, cut: usize, mut open: bool) -> usize {
    let mut at = 0;
    while let Some(index) = text[at..].find("```") {
        let start = at + index;
        if start >= cut {
            break;
        }
        at = start + 3;
        let line = text[at..].split('\n').next().unwrap_or_default();
        let language = !open && line.len() <= MAX_REOPENED_LANGUAGE && !line.contains([' ', '`']);
        let end = if language { at + line.len() } else { at };
        if cut < end && start > 0 {
            return start;
        }
        open = !open;
    }
    cut
}

/// Whether `piece` shows something: more than whitespace, code fences and
/// the language line of a block it opens. `open` is the block open before
/// it.
fn carries_text(piece: &str, open: Option<&str>) -> bool {
    let mut in_block = open.is_some();
    for (index, part) in piece.split("```").enumerate() {
        if index > 0 {
            in_block = !in_block;
        }
        // The first line of a block just opened is its language.
        let shown = match part.split_once('\n') {
            Some((first, code))
                if index > 0 && in_block && !first.contains(char::is_whitespace) =>
            {
                code
            }
            _ => part,
        };
        if !shown.trim().is_empty() {
            return true;
        }
    }
    false
}

/// Which code block is open after `piece`, given the one open before it:
/// each ``` toggles, and an opening fence's language is the word after it,
/// or nothing when that is too long to repeat.
fn fence_state(piece: &str, mut open: Option<String>) -> Option<String> {
    let mut rest = piece;
    while let Some(index) = rest.find("```") {
        rest = &rest[index + 3..];
        open = match open {
            Some(_) => None,
            None => {
                let language = rest
                    .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '+' | '-' | '_'))
                    .next()
                    .filter(|language| language.len() <= MAX_REOPENED_LANGUAGE);
                Some(language.unwrap_or_default().to_owned())
            }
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
    fn mentions_parse_from_their_markup() {
        let user = UserId::new(80351110224678912).unwrap();
        let role = RoleId::new(165511591545143296).unwrap();
        let channel = ChannelId::new(103735883630395392).unwrap();
        assert_eq!(Mention::parse("<@80351110224678912>"), Some(user.mention()));
        assert_eq!(
            Mention::parse("<@!80351110224678912>"),
            Some(user.mention())
        );
        assert_eq!(
            Mention::parse("<@&165511591545143296>"),
            Some(role.mention())
        );
        assert_eq!(
            Mention::parse("<#103735883630395392>"),
            Some(channel.mention())
        );
        for text in [&user.mention().to_string(), &role.mention().to_string()] {
            assert_eq!(Mention::parse(text).unwrap().to_string(), *text);
        }
        assert_eq!(UserId::from_mention("<@!80351110224678912>"), Some(user));
        assert_eq!(RoleId::from_mention("<@&165511591545143296>"), Some(role));
        assert_eq!(
            ChannelId::from_mention("<#103735883630395392>"),
            Some(channel)
        );
        assert_eq!(UserId::from_mention("<#103735883630395392>"), None);
        assert_eq!(ChannelId::from_mention("<@80351110224678912>"), None);
        for text in [
            "",
            "<>",
            "<@>",
            "<@0>",
            "<@+1>",
            "<@ 1>",
            "<@1",
            "@1>",
            "<@$1402418491272986635>",
            "<@!&1>",
            "<#x>",
            "<@18446744073709551616>",
            " <@1>",
            "<:name:216154654256398347>",
            "</airhorn:816437322781949972>",
            "80351110224678912",
        ] {
            assert_eq!(Mention::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn isolation_wraps_once() {
        assert_eq!(isolate(""), "\u{2068}\u{2069}");
        assert_eq!(isolate(&isolate("Ana")), isolate("Ana"));
        assert_eq!(isolate("\u{2068}"), "\u{2068}\u{2068}\u{2069}");
    }

    #[test]
    fn split_never_makes_blank_chunks() {
        let word = "x".repeat(60);
        for text in [
            format!("\n{word}"),
            format!(" {word}"),
            format!("{word}\n\n   \n{word}"),
            format!("```rs\n{word}\n```"),
            format!("{}\n```\n{}\n```\nend", "a".repeat(25), "b".repeat(24)),
            format!("{word}{}", " ".repeat(80)),
        ] {
            for limit in 32..70 {
                let chunks = split_message(&text, limit);
                for chunk in &chunks {
                    assert!(chunk.chars().count() <= limit, "{limit} {chunks:?}");
                    assert!(carries_text(chunk, None), "{limit} {chunks:?}");
                    assert_eq!(chunk.matches("```").count() % 2, 0, "{limit} {chunks:?}");
                }
                let letters = |text: &str| text.matches(['x', 'a', 'b']).count();
                let kept: usize = chunks.iter().map(|chunk| letters(chunk)).sum();
                assert_eq!(kept, letters(&text), "{limit} {chunks:?}");
            }
        }
        assert_eq!(split_message(&" ".repeat(50), 32).len(), 1);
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
    fn split_leaves_out_a_language_that_takes_all_the_room() {
        for length in [16, 17, 23, 24, 25, 60] {
            let text = format!("```{}\n{}", "x".repeat(length), "let x = 1;\n".repeat(20));
            let chunks = split_message(&text, MIN_SPLIT_LIMIT);
            for chunk in &chunks {
                assert!(chunk.chars().count() <= MIN_SPLIT_LIMIT, "{chunk:?}");
            }
            let repeated = chunks.last().unwrap().starts_with("```x");
            assert_eq!(repeated, length == 16, "{length}: {chunks:?}");
        }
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
        assert_eq!(game_mention(Id::new(6).unwrap()), "<@$6>");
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
    fn style_shortcuts_cover_every_style() {
        let timestamp = Timestamp::from_unix_millis(1_618_953_630_000).unwrap();
        let written: Vec<String> = [
            timestamp.short_time(),
            timestamp.medium_time(),
            timestamp.short_date(),
            timestamp.long_date(),
            timestamp.long_date_short_time(),
            timestamp.full_date_short_time(),
            timestamp.short_date_short_time(),
            timestamp.short_date_medium_time(),
            timestamp.relative(),
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        let letters: String = written
            .iter()
            .map(|text| text.trim_end_matches('>').chars().last().unwrap())
            .collect();
        assert_eq!(letters, "tTdDfFsSR");
        assert!(
            written
                .iter()
                .all(|text| text.starts_with("<t:1618953630:"))
        );
    }

    #[test]
    fn code_keeps_backticks() {
        assert_eq!(code("a"), "`a`");
        assert_eq!(code("a`b"), "``a`b``");
        assert_eq!(code("`a"), "`` `a ``");
        assert_eq!(code_block("rs", "x```y"), "```rs\nx`\u{200b}``y\n```");
        for count in 3..10 {
            let block = code_block("", &"`".repeat(count));
            let inside = block
                .strip_prefix("```\n")
                .and_then(|rest| rest.strip_suffix("\n```"))
                .unwrap();
            assert!(!inside.contains("```"), "{count}");
            assert_eq!(inside.matches('`').count(), count);
        }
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
