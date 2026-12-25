//! Showing text as it was typed: [`escape_markdown`] and
//! [`escape_mentions`].

use super::{GuildNavigation, Mention};
use crate::id::{CommandId, Id, marker::GenericMarker};
use crate::timestamp::Timestamp;
use crate::utils::args::CustomEmoji;

/// The longest markup in `<..>` that is looked for: a command mention with a
/// name, a group and a subcommand of 32 characters each, of at most 4 bytes.
const MARKUP_MAX: usize = 3 * 32 * 4 + 32;

/// `text` with markdown characters escaped, so it shows as typed: for
/// user-provided text placed inside a formatted message.
///
/// The number of a list (`1. ` at the start of a line) is escaped too. Left
/// as they are, because a backslash in them would break them:
///
/// - Links (`https://..`, `http://..`), up to the next whitespace, also in
///   `<..>`.
/// - Discord's own markup: mentions, custom emojis, timestamps. To take the
///   pings out as well, use [`escape_mentions`] or
///   [`MessageBuilder::push_safe`](super::MessageBuilder::push_safe).
///
/// # Examples
///
/// ```
/// use rda_model::format::escape_markdown;
///
/// assert_eq!(escape_markdown("*hi* [a](b)"), r"\*hi\* \[a\]\(b\)");
/// assert_eq!(
///     escape_markdown("*see* https://example.com/my_file-1 <:my_emoji:392938283556143104>"),
///     r"\*see\* https://example.com/my_file-1 <:my_emoji:392938283556143104>",
/// );
/// ```
pub fn escape_markdown(text: &str) -> String {
    escape(text, false)
}

/// `text` with mentions broken by a zero-width space (`@everyone`,
/// `@here`, `<@id>`, `<@&id>`), so they show as text and can never ping,
/// whatever the message allows.
///
/// Every `@` gets one, also in a link; for text with links use
/// [`MessageBuilder::push_safe`](super::MessageBuilder::push_safe).
pub fn escape_mentions(text: &str) -> String {
    text.replace('@', "@\u{200b}")
}

/// [`escape_markdown`] and [`escape_mentions`] in one, which keeps links
/// such as `https://example.com/@name` working: in a link only `@everyone`
/// and `@here` are broken, which could ping there too.
pub(super) fn escape_all(text: &str) -> String {
    escape(text, true)
}

/// Escapes markdown in `text`, and breaks what could ping when `pings` says
/// so.
fn escape(text: &str, pings: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut line_start = true;
    while let Some(c) = rest.chars().next() {
        if line_start && let Some(number) = list_number(rest) {
            out.push_str(&rest[..number]);
            out.push_str("\\.");
            rest = &rest[number + 1..];
            line_start = false;
            continue;
        }
        let kept = match c {
            'h' => link_length(rest),
            '<' if !(pings && rest.starts_with("<@")) => markup_length(rest),
            _ => 0,
        };
        if kept > 0 {
            let (whole, after) = rest.split_at(kept);
            if pings && whole.contains('@') {
                let whole = whole.replace("@everyone", "@\u{200b}everyone");
                out.push_str(&whole.replace("@here", "@\u{200b}here"));
            } else {
                out.push_str(whole);
            }
            rest = after;
            line_start = false;
            continue;
        }
        if matches!(
            c,
            '\\' | '*' | '_' | '~' | '`' | '|' | '>' | '#' | '-' | '[' | ']' | '(' | ')'
        ) {
            out.push('\\');
        }
        out.push(c);
        if pings && c == '@' {
            out.push('\u{200b}');
        }
        line_start = c == '\n';
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// Where the dot is when `line` starts with the number of a list item
/// (`12. `), after any spaces.
fn list_number(line: &str) -> Option<usize> {
    let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
    let digits = line[indent..]
        .bytes()
        .take_while(u8::is_ascii_digit)
        .count();
    let dot = indent + digits;
    let after = line[dot..].strip_prefix('.')?;
    (digits > 0 && after.starts_with([' ', '\t'])).then_some(dot)
}

/// How long the link at the start of `text` is, 0 when there is none.
///
/// The client reads a link up to the next whitespace or `<`. A backslash put
/// into it would become part of the address, so all of it is kept. What
/// follows directly after the host and is no path (`https://a**b**`) is no
/// part of a real address and is escaped, except for closing brackets and
/// markers (`(https://example.com)`), which do nothing without the opening
/// one that is escaped.
fn link_length(text: &str) -> usize {
    let Some(body) = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
    else {
        return 0;
    };
    let run = body
        .find(|c: char| c.is_whitespace() || c == '<')
        .unwrap_or(body.len());
    let run = &body[..run];
    let host = run
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '.' | '_' | ':' | '@' | '%')))
        .unwrap_or(run.len());
    if !run.starts_with(char::is_alphanumeric) {
        return 0;
    }
    let after = &run[host..];
    let scheme = text.len() - body.len();
    let closes = |c: char| c.is_ascii_punctuation() && !matches!(c, '[' | '(');
    if after.starts_with(['/', '?', '#']) || after.chars().all(closes) {
        scheme + run.len()
    } else {
        scheme + host
    }
}

/// How long the markup of Discord at the start of `text` is, or the link in
/// `<..>`, which shows no preview; 0 when there is none.
// discord: developers/reference.mdx, "Message Formatting".
fn markup_length(text: &str) -> usize {
    if text.starts_with("<http") {
        let end = text.find('>').unwrap_or(0);
        let whole = end > 0 && link_length(&text[1..end]) == end - 1;
        return if whole { end + 1 } else { 0 };
    }
    let mut bytes = text.as_bytes().iter().take(MARKUP_MAX);
    let Some(end) = bytes.position(|byte| *byte == b'>') else {
        return 0;
    };
    let markup = &text[..=end];
    let known = Mention::parse(markup).is_some()
        || CustomEmoji::parse(markup).is_some()
        || Timestamp::from_markup(markup).is_some()
        || is_navigation(markup)
        || is_command_or_game(&markup[1..end]);
    if known { end + 1 } else { 0 }
}

/// Whether `markup` leads to a page of the server.
fn is_navigation(markup: &str) -> bool {
    let role = markup
        .strip_prefix("<id:linked-roles:")
        .and_then(|rest| rest.strip_suffix('>'));
    [
        GuildNavigation::Customize,
        GuildNavigation::Browse,
        GuildNavigation::Guide,
        GuildNavigation::LinkedRoles,
    ]
    .iter()
    .any(|page| page.to_string() == markup)
        || role.is_some_and(|role| role.parse::<Id<GenericMarker>>().is_ok())
}

/// Whether `inner` is a command mention (`/name sub:id`) or a game profile
/// (`@$id`).
fn is_command_or_game(inner: &str) -> bool {
    if let Some(game) = inner.strip_prefix("@$") {
        return game.parse::<Id<GenericMarker>>().is_ok();
    }
    let command = inner
        .strip_prefix('/')
        .and_then(|command| command.split_once(':'));
    command.is_some_and(|(name, id)| {
        // discord: developers/interactions/application-commands.mdx,
        // "Application Command Naming": letters and digits of any script,
        // `-` and `_`.
        let named = name.split(' ').all(|part| {
            let fits = |c: char| matches!(c, '-' | '_') || !c.is_ascii_punctuation();
            !part.is_empty() && part.chars().all(fits)
        });
        named && id.parse::<CommandId>().is_ok()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::strip_markdown;

    #[test]
    fn links_and_markup_are_left_alone() {
        for text in [
            "see https://example.com/my_file-1",
            "https://example.com/a_(b)?c=*d*#e~f",
            "<https://example.com/my_file>",
            "<:my_emoji:392938283556143104><a:x_y:392938283556143104>",
            "<t:1618953630:R> <t:1618953630>",
            "<#103735883630395392> <@&165511591545143296> <@$1402418491272986635>",
            "</my-tag add_one:816437322781949972>",
            "<id:customize> <id:linked-roles> <id:linked-roles:165511591545143296>",
        ] {
            assert_eq!(escape_markdown(text), text);
        }
    }

    #[test]
    fn text_around_links_is_escaped() {
        for (text, escaped) in [
            ("*a* https://x.y/a_b", r"\*a\* https://x.y/a_b"),
            ("(https://x.y)", r"\(https://x.y)"),
            ("**https://x.y**", r"\*\*https://x.y**"),
            ("[a](https://x.y/b)", r"\[a\]\(https://x.y/b)"),
            ("https://x.y**b**", r"https://x.y\*\*b\*\*"),
            ("https://[a](https://x.y)", r"https://\[a\]\(https://x.y)"),
            ("https:// *b*", r"https:// \*b\*"),
            ("<https://x.y>*b*", r"<https://x.y>\*b\*"),
            ("<:a b:1> <x_y>", r"<:a b:1\> <x\_y\>"),
            ("<https://x.y/a", "<https://x.y/a"),
        ] {
            assert_eq!(escape_markdown(text), escaped);
        }
    }

    #[test]
    fn list_numbers_are_escaped_at_the_start_of_a_line() {
        for (text, escaped) in [
            ("1. one\n  22. two", "1\\. one\n  22\\. two"),
            ("1.5 and 2. x", "1.5 and 2. x"),
            ("1.", "1."),
            ("- 1. x", "\\- 1. x"),
        ] {
            assert_eq!(escape_markdown(text), escaped);
        }
    }

    #[test]
    fn escaped_text_reads_as_typed() {
        for text in [
            "*a* _b_ ~~c~~ ||d|| `e`",
            "# f\n> g\n- h",
            r"\*",
            "https://x.y/a_b *c*",
        ] {
            assert_eq!(strip_markdown(&escape_markdown(text)), text);
        }
    }

    #[test]
    fn pings_are_broken_and_links_still_work() {
        assert_eq!(
            escape_all("@here <@1> <@&2> <#3> https://x.y/@name_a https://x.y/@everyone"),
            "@\u{200b}here <@\u{200b}1\\> <@\u{200b}&2\\> <#3> https://x.y/@name_a https://x.y/@\u{200b}everyone"
        );
    }
}
