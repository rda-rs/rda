//! Turning message markup into plain text: [`strip_markdown`] and
//! [`content_safe`].

use super::{Mention, escape_mentions};
use crate::id::{ChannelId, RoleId, UserId};

/// `text` without Discord's markdown markers, keeping the text they format:
/// for showing message content where markdown does not render (a log, a
/// window title, a text-to-speech line) or measuring what a reader sees.
///
/// What it removes:
///
/// - **Emphasis**: `**bold**`, `*italic*`, `_italic_`, `__underline__`,
///   `~~strike~~` and `||spoiler||` keep their text. A `*` with whitespace
///   on both sides (`10 * 5`) and a `_` inside a word (`snake_case`) are
///   not markdown and stay, as do a single `~` and `|` and a marker that
///   is never closed (`2 ** 8`, `*shrugs`).
/// - **Code**: the backticks of `` `code` `` and of code blocks, and a
///   block's language line. The code inside is kept exactly, markers
///   included. A backtick run that is never closed stays as typed.
/// - **Line starts**: block quotes (`> `, `>>> `), headings (`# ` to
///   `### `), subtext (`-# `) and list bullets (`- `, `* `). Numbered list
///   items keep their numbers.
/// - **Masked links**: `[text](https://..)` becomes `text`; the URL is
///   dropped. A plain link stays, `_` and `*` in it included; the `<>`
///   that suppress its preview are removed.
/// - **Escapes**: `\*` and other backslash escapes of ASCII punctuation
///   become the character itself.
///
/// Mentions, custom emojis and timestamps are not markdown and stay as
/// they are; [`content_safe`] turns mentions into names. The function is
/// a careful approximation of the client's parser, not a copy: unusual
/// nesting may keep or drop a marker the client treats otherwise.
///
/// # Examples
///
/// ```
/// use rda_model::format::strip_markdown;
///
/// assert_eq!(strip_markdown("**Hello** __world__, ||secret||!"), "Hello world, secret!");
/// assert_eq!(strip_markdown("> # Title\n- item one"), "Title\nitem one");
/// assert_eq!(strip_markdown("see [the docs](https://example.com/a_b)"), "see the docs");
/// assert_eq!(strip_markdown("```rs\nlet a_b = 2 * 3;\n```"), "let a_b = 2 * 3;\n");
/// assert_eq!(strip_markdown("2 ** 8 and *shrugs"), "2 ** 8 and *shrugs");
/// assert_eq!(strip_markdown(r"10 * 5 and snake_case \*kept\*"), "10 * 5 and snake_case *kept*");
/// ```
pub fn strip_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut line_start = true;
    // The input character before `rest`, for the rules of `*` and `_`.
    let mut prev: Option<char> = None;
    // The markers opened and not closed yet.
    let mut open: Vec<&str> = Vec::new();
    while !rest.is_empty() {
        if line_start {
            line_start = false;
            rest = strip_line_starts(rest);
            continue;
        }
        if let Some((inner, after)) = code_span(rest) {
            out.push_str(inner);
            prev = Some('`');
            rest = after;
            continue;
        }
        if let Some((url, after)) = link(rest, &open) {
            out.push_str(url);
            prev = url.chars().last();
            rest = after;
            continue;
        }
        if let Some((label, after)) = masked_link(rest) {
            out.push_str(&strip_markdown(label));
            prev = Some(')');
            rest = after;
            continue;
        }
        if let Some(pair) = ["**", "__", "~~", "||"]
            .into_iter()
            .find(|pair| rest.starts_with(pair))
        {
            let after = &rest[2..];
            if !toggle(&mut open, pair, || after.contains(pair)) {
                out.push_str(pair);
            }
            prev = pair.chars().last();
            rest = after;
            continue;
        }
        let mut chars = rest.chars();
        let Some(c) = chars.next() else { break };
        let next = chars.clone().next();
        let after = chars.as_str();
        match c {
            '\\' if next.is_some_and(|n| n.is_ascii_punctuation()) => {
                let escaped = next.unwrap_or_default();
                out.push(escaped);
                prev = Some(escaped);
                rest = &after[escaped.len_utf8()..];
                continue;
            }
            '*' if !(is_space(prev) && is_space(next))
                && toggle(&mut open, "*", || closes(after, '*')) => {}
            '_' if !(is_word(prev) && is_word(next) || is_space(prev) && is_space(next))
                && toggle(&mut open, "_", || closes(after, '_')) => {}
            '\n' => {
                out.push(c);
                line_start = true;
            }
            _ => out.push(c),
        }
        prev = Some(c);
        rest = after;
    }
    out
}

/// Whether `marker` is part of the formatting here: it closes one in
/// `open`, or opens one that `closed_later` says has an end.
fn toggle(
    open: &mut Vec<&'static str>,
    marker: &'static str,
    closed_later: impl FnOnce() -> bool,
) -> bool {
    if let Some(index) = open.iter().rposition(|opened| *opened == marker) {
        open.remove(index);
        return true;
    }
    let opens = closed_later();
    if opens {
        open.push(marker);
    }
    opens
}

/// Whether `text` has a `marker` that can end emphasis: one after text,
/// and for `_` not one inside a word.
fn closes(text: &str, marker: char) -> bool {
    let mut prev = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let next = chars.peek().copied();
        if c == marker && !is_space(prev) && !(marker == '_' && is_word(prev) && is_word(next)) {
            return true;
        }
        prev = Some(c);
    }
    false
}

/// Whitespace, or the start or end of the text.
fn is_space(c: Option<char>) -> bool {
    c.is_none_or(char::is_whitespace)
}

/// A letter or digit.
fn is_word(c: Option<char>) -> bool {
    c.is_some_and(char::is_alphanumeric)
}

/// `line` without its block quote, heading, subtext and list markers.
// discord: developers/reference.mdx, "Message Formatting" and Discord's
// markdown help article: quotes `> ` and `>>> `, headings `#` to `###`
// followed by a space, subtext `-# `, bullets `- ` and `* `.
fn strip_line_starts(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start_matches([' ', '\t']);
        let stripped = [">>> ", "> ", "### ", "## ", "# ", "-# ", "- ", "* "]
            .into_iter()
            .find_map(|marker| trimmed.strip_prefix(marker));
        match stripped {
            Some(rest) => line = rest,
            None => return line,
        }
    }
}

/// A code span or block at the start of `text`: its code (without a
/// block's language line) and the text after it.
fn code_span(text: &str) -> Option<(&str, &str)> {
    let fence = text.len() - text.trim_start_matches('`').len();
    if fence == 0 {
        return None;
    }
    let fence_text = &text[..fence];
    let body = &text[fence..];
    // The closing run must be exactly as long as the opening one.
    let mut search = 0;
    let close = loop {
        let found = search + body[search..].find(fence_text)?;
        let run = body[found..].len() - body[found..].trim_start_matches('`').len();
        if run == fence {
            break found;
        }
        search = found + run;
    };
    let mut inner = &body[..close];
    let after = &body[close + fence..];
    if fence >= 3 {
        // A block: drop a language word on the first line, then the
        // line break after the fence.
        if let Some((first, code)) = inner.split_once('\n') {
            let language = first
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '_' | '.' | '#'));
            if language {
                inner = code;
            }
        }
    } else if inner.len() >= 2 && inner.starts_with(' ') && inner.ends_with(' ') {
        // `` ` text ` ``: the padding that lets the code start or end
        // with a backtick.
        inner = &inner[1..inner.len() - 1];
    }
    Some((inner, after))
}

/// A plain link at the start of `text`, optionally in `<>`: the URL and
/// the text after it. A link runs to the next whitespace (or `>`), without
/// the markers at its end that close one of `open`: in `||https://..||` the
/// last two characters end the spoiler.
fn link<'t>(text: &'t str, open: &[&str]) -> Option<(&'t str, &'t str)> {
    let (wrapped, body) = match text.strip_prefix('<') {
        Some(body) => (true, body),
        None => (false, text),
    };
    if !(body.starts_with("https://") || body.starts_with("http://")) {
        return None;
    }
    let end = body
        .find(|c: char| c.is_whitespace() || (wrapped && c == '>'))
        .unwrap_or(body.len());
    if wrapped {
        return Some((&body[..end], body[end..].strip_prefix('>')?));
    }
    let mut url = &body[..end];
    // `**||https://..||**`: the marker opened first is the last one here.
    for marker in open {
        url = url.strip_suffix(marker).unwrap_or(url);
    }
    Some((url, &body[url.len()..]))
}

/// A masked link `[label](url)` at the start of `text`: the label and the
/// text after the link.
fn masked_link(text: &str) -> Option<(&str, &str)> {
    let body = text.strip_prefix('[')?;
    let close = body.find("](")?;
    let label = &body[..close];
    if label.is_empty() || label.contains('\n') {
        return None;
    }
    let target = &body[close + 2..];
    let (url, after) = target.split_once(')')?;
    let url = url.trim_start_matches('<').trim_end_matches('>');
    let is_url = (url.starts_with("https://") || url.starts_with("http://"))
        && !url.contains(char::is_whitespace);
    is_url.then_some((label, after))
}

/// The names [`content_safe`] puts in place of mentions.
///
/// Every method has a default that knows no name; implement the ones you
/// can answer. With the `cache` feature, the `rda` crate implements it
/// over the cache (`rda::helpers::content_safe`). `()` knows no names at
/// all, which still neutralises every mention.
pub trait MentionNames {
    /// The name to show for user `user`: their nickname in the server
    /// where the text appears, else their display name.
    fn user_name(&self, user: UserId) -> Option<String> {
        let _ = user;
        None
    }

    /// The name of role `role`.
    fn role_name(&self, role: RoleId) -> Option<String> {
        let _ = role;
        None
    }

    /// The name of channel or thread `channel`.
    fn channel_name(&self, channel: ChannelId) -> Option<String> {
        let _ = channel;
        None
    }
}

/// Knows no names: mentions become `@unknown-user`, `@unknown-role` and
/// `#unknown-channel`.
impl MentionNames for () {}

/// What [`content_safe`] replaces. All on by default ([`ContentSafe::new`]);
/// switch parts off with the builder methods.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContentSafe {
    users: bool,
    roles: bool,
    channels: bool,
    everyone: bool,
}

impl Default for ContentSafe {
    fn default() -> Self {
        Self::new()
    }
}

impl ContentSafe {
    /// Everything on: user, role and channel mentions become names, and
    /// `@everyone` and `@here` are neutralised.
    pub const fn new() -> Self {
        Self {
            users: true,
            roles: true,
            channels: true,
            everyone: true,
        }
    }

    /// Whether user mentions (`<@id>`, `<@!id>`) become `@name`.
    #[must_use]
    pub const fn users(mut self, on: bool) -> Self {
        self.users = on;
        self
    }

    /// Whether role mentions (`<@&id>`) become `@name`.
    #[must_use]
    pub const fn roles(mut self, on: bool) -> Self {
        self.roles = on;
        self
    }

    /// Whether channel mentions (`<#id>`) become `#name`. Channel
    /// mentions never ping, so turning this off only keeps the link.
    #[must_use]
    pub const fn channels(mut self, on: bool) -> Self {
        self.channels = on;
        self
    }

    /// Whether `@everyone` and `@here` are broken with a zero-width space
    /// so they show as text and cannot ping.
    #[must_use]
    pub const fn everyone(mut self, on: bool) -> Self {
        self.everyone = on;
        self
    }
}

/// `text` with mentions written as the client shows them, so it can be
/// repeated (echoed, logged, quoted) without pinging anyone and reads
/// well where mentions do not render.
///
/// With every part of `options` on (the default):
///
/// - `<@id>` and `<@!id>` become `@name` and `<@&id>` becomes `@name`,
///   with the names from `names`. An ID it does not know becomes
///   `@unknown-user` or `@unknown-role`.
/// - `<#id>` becomes `#name`, or `#unknown-channel`.
/// - `@everyone` and `@here` get a zero-width space after the `@`.
///
/// A name put in is itself neutralised: a nickname such as `@everyone`
/// or `<@id>` gets a zero-width space after each `@` and cannot ping.
/// The `@everyone` role keeps its single `@`. Markdown is untouched;
/// combine with [`escape_markdown`](super::escape_markdown) or
/// [`strip_markdown`] as needed.
///
/// Allowed mentions are the primary protection: a message RDA sends
/// pings no one unless its `mentions` setting says so. This function is
/// for text that must read safely anywhere.
///
/// # Examples
///
/// ```
/// use rda_model::format::{ContentSafe, MentionNames, content_safe};
/// use rda_model::id::UserId;
///
/// struct Names;
///
/// impl MentionNames for Names {
///     fn user_name(&self, user: UserId) -> Option<String> {
///         (user.get() == 80351110224678912).then(|| "Ana".to_owned())
///     }
/// }
///
/// let text = "<@80351110224678912> says hi to <@!222222222222222222> and @everyone";
/// assert_eq!(
///     content_safe(text, &ContentSafe::new(), &Names),
///     "@Ana says hi to @unknown-user and @\u{200b}everyone",
/// );
/// let keep_everyone = ContentSafe::new().everyone(false);
/// assert!(content_safe("@here", &keep_everyone, &()).ends_with("@here"));
/// ```
pub fn content_safe(
    text: &str,
    options: &ContentSafe,
    names: &(impl MentionNames + ?Sized),
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut plain = String::new();
    let mut done = 0;
    for (range, mention) in Mention::find_all(text) {
        if let Some(name) = replace(mention, options, names) {
            plain.push_str(&text[done..range.start]);
            flush(&mut out, &mut plain, options);
            out.push_str(&name);
            done = range.end;
        }
    }
    plain.push_str(&text[done..]);
    flush(&mut out, &mut plain, options);
    out
}

/// What `mention` is written as; `None` to keep it.
fn replace(
    mention: Mention,
    options: &ContentSafe,
    names: &(impl MentionNames + ?Sized),
) -> Option<String> {
    let (sigil, name) = if let Some(user) = mention.user() {
        options.users.then_some(())?;
        (
            "@",
            names
                .user_name(user)
                .unwrap_or_else(|| "unknown-user".into()),
        )
    } else if let Some(role) = mention.role() {
        options.roles.then_some(())?;
        let name = names
            .role_name(role)
            .unwrap_or_else(|| "unknown-role".into());
        // The `@everyone` role is named `@everyone`; do not double the `@`.
        (if name.starts_with('@') { "" } else { "@" }, name)
    } else {
        let channel = mention.channel()?;
        options.channels.then_some(())?;
        (
            "#",
            names
                .channel_name(channel)
                .unwrap_or_else(|| "unknown-channel".into()),
        )
    };
    Some(format!("{sigil}{}", escape_mentions(&name)))
}

/// Moves `plain` (text outside replaced mentions) to `out`, breaking
/// `@everyone` and `@here` when asked to.
// discord: developers/resources/message.mdx, "Allowed Mentions Object"
// (`@everyone` and `@here` are the everyone mentions).
fn flush(out: &mut String, plain: &mut String, options: &ContentSafe) {
    if options.everyone {
        out.push_str(
            &plain
                .replace("@everyone", "@\u{200b}everyone")
                .replace("@here", "@\u{200b}here"),
        );
    } else {
        out.push_str(plain);
    }
    plain.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_markers_go_and_text_stays() {
        let cases = [
            ("***both*** ~~gone~~ ||hidden||", "both gone hidden"),
            ("__*nested*__", "nested"),
            ("a ~ b | c", "a ~ b | c"),
            ("2 * 3 * 4", "2 * 3 * 4"),
            ("*a*b", "ab"),
            ("_x_ snake_case __init__", "x snake_case init"),
            ("`a*b_c`", "a*b_c"),
            ("``code with ` inside``", "code with ` inside"),
            ("`` `tick` ``", "`tick`"),
            ("```\nplain block\n```", "plain block\n"),
            ("```py\n# not a heading\n```", "# not a heading\n"),
            ("```one line```", "one line"),
            ("`never closed", "`never closed"),
            ("> quoted\n>>> rest", "quoted\nrest"),
            ("## Heading\n-# small", "Heading\nsmall"),
            ("  - nested\n* star\n1. one", "nested\nstar\n1. one"),
            ("#hashtag", "#hashtag"),
            ("[label **bold**](<https://example.com>)", "label bold"),
            ("[not a link](text)", "[not a link](text)"),
            (
                "https://example.com/a_b*c_ text",
                "https://example.com/a_b*c_ text",
            ),
            ("<https://example.com/_x_> ok", "https://example.com/_x_ ok"),
            (r"\*\_\\ \a", r"*_\ \a"),
            (
                "<@80351110224678912> <:wave:216154654256398347>",
                "<@80351110224678912> <:wave:216154654256398347>",
            ),
            ("Über **Größe**", "Über Größe"),
            // Markers around a link are not part of it.
            ("||https://example.com/x||", "https://example.com/x"),
            ("**https://example.com** b", "https://example.com b"),
            ("**||https://example.com/a_b||**", "https://example.com/a_b"),
            ("https://example.com/a__", "https://example.com/a__"),
            ("", ""),
        ];
        for (input, expected) in cases {
            assert_eq!(strip_markdown(input), expected, "{input:?}");
        }
    }

    struct Names;

    impl MentionNames for Names {
        fn user_name(&self, user: UserId) -> Option<String> {
            match user.get() {
                1 => Some("Ana".into()),
                2 => Some("@everyone <@3>".into()),
                _ => None,
            }
        }

        fn role_name(&self, role: RoleId) -> Option<String> {
            match role.get() {
                10 => Some("Mods".into()),
                11 => Some("@everyone".into()),
                _ => None,
            }
        }

        fn channel_name(&self, channel: ChannelId) -> Option<String> {
            (channel.get() == 20).then(|| "general".into())
        }
    }

    #[test]
    fn mentions_become_names() {
        let all = ContentSafe::new();
        assert_eq!(
            content_safe("<@1> <@!1> <@&10> <#20>", &all, &Names),
            "@Ana @Ana @Mods #general"
        );
        assert_eq!(
            content_safe("<@4> <@&12> <#21>", &all, &Names),
            "@unknown-user @unknown-role #unknown-channel"
        );
        assert_eq!(
            content_safe("<@1> <@&10> <#20>", &all, &()),
            "@unknown-user @unknown-role #unknown-channel"
        );
        // Names cannot ping, and the everyone role keeps one `@`.
        assert_eq!(
            content_safe("<@2> <@&11>", &all, &Names),
            "@@\u{200b}everyone <@\u{200b}3> @\u{200b}everyone"
        );
    }

    #[test]
    fn options_switch_parts_off() {
        let text = "<@1> <@&10> <#20> @everyone @here";
        let none = ContentSafe::new()
            .users(false)
            .roles(false)
            .channels(false)
            .everyone(false);
        assert_eq!(content_safe(text, &none, &Names), text);
        assert_eq!(
            content_safe(text, &ContentSafe::default().users(false), &Names),
            "<@1> @Mods #general @\u{200b}everyone @\u{200b}here"
        );
    }

    #[test]
    fn other_markup_and_broken_mentions_stay() {
        let all = ContentSafe::new();
        for text in [
            "<:wave:216154654256398347>",
            "</airhorn:816437322781949972>",
            "<t:1618953630:R>",
            "<@>",
            "<@1",
            "a < b > c",
            "<<@x>>",
            "<@123456789012345678901234567890>",
        ] {
            assert_eq!(content_safe(text, &all, &Names), text, "{text:?}");
        }
        assert_eq!(content_safe("<<@1>>", &all, &Names), "<@Ana>");
    }

    #[test]
    fn mentions_before_other_scripts_become_names() {
        let all = ContentSafe::new();
        assert_eq!(
            content_safe("<@123456789012345678> привет", &all, &()),
            "@unknown-user привет"
        );
        assert_eq!(
            content_safe("<@&1234567890123456789>né", &all, &()),
            "@unknown-rolené"
        );
    }
}
