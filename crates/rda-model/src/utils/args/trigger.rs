//! Finding a command invocation in a message: prefixes and bot mentions.

use crate::id::UserId;

/// The start of a text command found by [`find_trigger`], [`strip_prefix`]
/// or [`strip_mention`]: what triggered it and the text after that.
///
/// # Examples
///
/// ```
/// use rda_model::utils::args::{Args, strip_prefix};
///
/// let trigger = strip_prefix("!ban <@80351110224678912> spam", &["!"]).unwrap();
/// assert_eq!(trigger.prefix(), "!");
/// let (name, arguments) = trigger.split_command().unwrap();
/// assert_eq!(name, "ban");
///
/// let mut args = Args::new(arguments)?;
/// assert_eq!(args.string()?, "<@80351110224678912>");
/// # Ok::<(), rda_model::utils::args::ArgError>(())
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Trigger<'a> {
    prefix: &'a str,
    rest: &'a str,
    mention: bool,
}

impl<'a> Trigger<'a> {
    /// The text that triggered the command, as it appears in the message:
    /// the prefix, or the bot mention (`<@id>` or `<@!id>`).
    pub fn prefix(&self) -> &'a str {
        self.prefix
    }

    /// Whether the command was triggered by mentioning the bot.
    pub fn is_mention(&self) -> bool {
        self.mention
    }

    /// The text after the prefix: the command name and its arguments.
    ///
    /// After a prefix it is exactly what follows (so `"! ping"` leaves
    /// `" ping"`); after a mention the whitespace that must follow the
    /// mention is removed.
    pub fn rest(&self) -> &'a str {
        self.rest
    }

    /// Splits [`rest`](Self::rest) into the command name (the text up to the
    /// first whitespace) and its arguments (the text after it, without
    /// leading whitespace), ready for [`Args::new`](super::Args::new).
    ///
    /// Returns `None` if there is no name: the rest is empty or starts with
    /// whitespace (`"! ping"` does not invoke `ping`). The name is returned
    /// as typed; command lookup decides whether case matters.
    pub fn split_command(&self) -> Option<(&'a str, &'a str)> {
        if self.rest.is_empty() || self.rest.starts_with(char::is_whitespace) {
            return None;
        }
        let end = self
            .rest
            .find(char::is_whitespace)
            .unwrap_or(self.rest.len());
        let (name, arguments) = self.rest.split_at(end);
        Some((name, arguments.trim_start()))
    }
}

/// Finds a text command invocation at the start of `content`: a mention of
/// the bot `bot` (when given) followed by whitespace, or else one of
/// `prefixes`.
///
/// This is [`strip_mention`] and then [`strip_prefix`]; see them for the
/// exact rules. Matching starts at the very first character of the
/// message, and nothing else (no leading whitespace, no mention elsewhere)
/// triggers a command.
///
/// Before calling this, a framework should skip messages written by the
/// bot itself and by other bots unless it wants them.
///
/// # Examples
///
/// ```
/// use rda_model::id::UserId;
/// use rda_model::utils::args::find_trigger;
///
/// let bot = UserId::new(80351110224678912);
/// let prefixes = ["!", "?"];
///
/// let by_prefix = find_trigger("?help", &prefixes, bot).unwrap();
/// assert_eq!((by_prefix.prefix(), by_prefix.rest()), ("?", "help"));
///
/// let by_mention = find_trigger("<@80351110224678912> help", &prefixes, bot).unwrap();
/// assert!(by_mention.is_mention());
/// assert_eq!(by_mention.rest(), "help");
///
/// assert!(find_trigger("hello !help", &prefixes, bot).is_none());
/// ```
pub fn find_trigger<'a, S: AsRef<str>>(
    content: &'a str,
    prefixes: &[S],
    bot: Option<UserId>,
) -> Option<Trigger<'a>> {
    bot.and_then(|bot| strip_mention(content, bot))
        .or_else(|| strip_prefix(content, prefixes))
}

/// Matches the longest of `prefixes` that `content` starts with.
///
/// Matching is exact and case-sensitive. When several prefixes match (`!`
/// and `!!`), the longest wins, so their order does not matter. Empty
/// prefixes are ignored: they would turn every message into a command.
///
/// # Examples
///
/// ```
/// use rda_model::utils::args::strip_prefix;
///
/// let prefixes = ["!", "!!", "bot "];
/// assert_eq!(strip_prefix("!!roll", &prefixes).unwrap().rest(), "roll");
/// assert_eq!(strip_prefix("bot roll", &prefixes).unwrap().rest(), "roll");
/// assert!(strip_prefix("Bot roll", &prefixes).is_none());
/// ```
pub fn strip_prefix<'a, S: AsRef<str>>(content: &'a str, prefixes: &[S]) -> Option<Trigger<'a>> {
    let len = prefixes
        .iter()
        .map(AsRef::as_ref)
        .filter(|prefix| !prefix.is_empty() && content.starts_with(prefix))
        .map(str::len)
        .max()?;
    let (prefix, rest) = content.split_at(len);
    Some(Trigger {
        prefix,
        rest,
        mention: false,
    })
}

/// Matches a mention of the bot `bot` at the start of `content`, followed
/// by whitespace.
///
/// Both `<@id>` and the deprecated `<@!id>` count. The mention must be the
/// first thing in the message and must be followed by whitespace; a
/// mention alone, or one glued to the next word (`<@id>ping`), is not a
/// command. Role mentions never count, even for the bot's managed role.
///
/// # Examples
///
/// ```
/// use rda_model::id::UserId;
/// use rda_model::utils::args::strip_mention;
///
/// let bot = UserId::new(80351110224678912).unwrap();
/// let trigger = strip_mention("<@!80351110224678912>   ping", bot).unwrap();
/// assert_eq!((trigger.prefix(), trigger.rest()), ("<@!80351110224678912>", "ping"));
///
/// assert!(strip_mention("<@80351110224678912>", bot).is_none());
/// assert!(strip_mention("hi <@80351110224678912> ping", bot).is_none());
/// ```
// discord: developers/reference.mdx, "Message Formatting" (user `<@id>`, deprecated `<@!id>`).
pub fn strip_mention(content: &str, bot: UserId) -> Option<Trigger<'_>> {
    let after_at = content.strip_prefix("<@")?;
    let after_bang = after_at.strip_prefix('!').unwrap_or(after_at);
    let digits = after_bang.bytes().take_while(u8::is_ascii_digit).count();
    let (id, after_id) = after_bang.split_at(digits);
    // A leading zero would parse to the same number but is not the mention.
    if id.starts_with('0') || id.parse::<u64>().ok() != Some(bot.get()) {
        return None;
    }
    let after = after_id.strip_prefix('>')?;
    if !after.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = after.trim_start();
    Some(Trigger {
        prefix: &content[..content.len() - after.len()],
        rest,
        mention: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOT: u64 = 80351110224678912;

    fn bot() -> UserId {
        UserId::new(BOT).unwrap()
    }

    #[test]
    fn prefixes() {
        let prefixes = ["!", "!!", "", "rda "];
        let cases = [
            ("!ping", Some(("!", "ping"))),
            ("!!ping", Some(("!!", "ping"))),
            ("! ping", Some(("!", " ping"))),
            ("rda ping", Some(("rda ", "ping"))),
            ("!", Some(("!", ""))),
            (" !ping", None),
            ("RDA ping", None),
            ("ping", None),
            ("", None),
        ];
        for (content, expected) in cases {
            let found = strip_prefix(content, &prefixes).map(|t| (t.prefix(), t.rest()));
            assert_eq!(found, expected, "{content:?}");
        }
        let owned = vec![String::from("?")];
        assert!(strip_prefix("?x", &owned).is_some());
        assert!(strip_prefix::<&str>("?x", &[]).is_none());
        assert!(strip_prefix("anything", &[""]).is_none());
    }

    #[test]
    fn mentions() {
        let cases = [
            (
                "<@80351110224678912> ping",
                Some(("<@80351110224678912>", "ping")),
            ),
            (
                "<@!80351110224678912> ping",
                Some(("<@!80351110224678912>", "ping")),
            ),
            (
                "<@80351110224678912>\nping x",
                Some(("<@80351110224678912>", "ping x")),
            ),
            (
                "<@80351110224678912>   ",
                Some(("<@80351110224678912>", "")),
            ),
            ("<@80351110224678912>", None),
            ("<@80351110224678912>ping", None),
            ("<@&80351110224678912> ping", None),
            ("<@!!80351110224678912> ping", None),
            ("<@41771983423143937> ping", None),
            ("<@080351110224678912> ping", None),
            ("<@8035111022467891200000> ping", None),
            ("<@80351110224678912 ping", None),
            (" <@80351110224678912> ping", None),
            ("hey <@80351110224678912> ping", None),
        ];
        for (content, expected) in cases {
            let found = strip_mention(content, bot()).map(|t| (t.prefix(), t.rest()));
            assert_eq!(found, expected, "{content:?}");
        }
    }

    #[test]
    fn find_prefers_the_mention() {
        let prefixes = ["<"];
        let trigger = find_trigger("<@80351110224678912> ping", &prefixes, Some(bot())).unwrap();
        assert!(trigger.is_mention());
        let trigger = find_trigger("<@80351110224678912> ping", &prefixes, None).unwrap();
        assert!(!trigger.is_mention());
        assert_eq!(trigger.prefix(), "<");
        assert!(find_trigger("ping", &prefixes, Some(bot())).is_none());
    }

    #[test]
    fn splits_the_command_name() {
        let split = |content: &'static str| {
            strip_prefix(content, &["!"]).and_then(|trigger| trigger.split_command())
        };
        assert_eq!(split("!ping"), Some(("ping", "")));
        assert_eq!(split("!tag  show   intro "), Some(("tag", "show   intro ")));
        assert_eq!(split("!echo\nline two"), Some(("echo", "line two")));
        assert_eq!(split("! ping"), None);
        assert_eq!(split("!"), None);
    }
}
