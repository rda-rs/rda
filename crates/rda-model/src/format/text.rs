//! Fitting text into Discord's limits and into a message: [`truncate`],
//! [`safe`] and [`duration`], and the text of mentions and timestamps.

use std::borrow::Cow;
use std::time::Duration;

use super::{FormattedTimestamp, Mention, escape::escape_all};
use crate::str::Str;

/// `text` with at most `max_chars` characters: as it is when it fits, else
/// cut, with `…` as the last character.
///
/// Discord refuses a whole message when one title, field, label or name in
/// it is a character too long, so cut what users wrote to the limit of its
/// place. For long text that must arrive complete, use
/// [`split_message`](super::split_message) instead.
///
/// Characters are counted as in `text.chars()`. White space before the `…`
/// is dropped, so the result can be a little shorter than `max_chars`.
///
/// Cut first and escape afterwards ([`safe`]): the other way round, the cut
/// can leave half an escape behind. Escaping makes the text longer, so leave
/// room for it.
///
/// # Examples
///
/// ```
/// use rda_model::format::truncate;
///
/// assert_eq!(truncate("Übermut", 4), "Übe…");
/// assert_eq!(truncate("Mut", 4), "Mut");
/// ```
///
/// The builders take the result as it is:
/// `Embed::new().title(truncate(&name, 256))`.
pub fn truncate(text: &str, max_chars: usize) -> Cow<'_, str> {
    if text.chars().nth(max_chars).is_none() {
        return Cow::Borrowed(text);
    }
    let Some(kept) = max_chars.checked_sub(1) else {
        return Cow::Borrowed("");
    };
    let end = text
        .char_indices()
        .nth(kept)
        .map_or(text.len(), |(end, _)| end);
    Cow::Owned(format!("{}…", text[..end].trim_end()))
}

/// `items` with `separator` between them, in at most `max_chars` characters:
/// as many as fit from the start, then what `more` makes of the number left
/// out, after a separator of its own.
///
/// For a list that can be longer than its place, such as the members with a
/// role in an embed field (1024 characters) or a message (2000). Characters
/// are counted as in `text.chars()`. When not even one item fits, only
/// `more` is given, [cut](truncate) if it must be.
///
/// # Examples
///
/// ```
/// use rda_model::format::join_fitting;
///
/// let names = ["Ada", "Grace", "Linus", "Margaret"];
/// let more = |left: usize| format!("and {left} more");
/// assert_eq!(join_fitting(names, ", ", 100, more), "Ada, Grace, Linus, Margaret");
/// assert_eq!(join_fitting(names, ", ", 25, more), "Ada, Grace, and 2 more");
/// ```
pub fn join_fitting<T: AsRef<str>>(
    items: impl IntoIterator<Item = T>,
    separator: &str,
    max_chars: usize,
    more: impl Fn(usize) -> String,
) -> String {
    let items: Vec<T> = items.into_iter().collect();
    let gap = separator.chars().count();
    // The length of the first `n` items with their separators.
    let mut lengths = Vec::with_capacity(items.len() + 1);
    lengths.push(0);
    let mut length = 0;
    for (index, item) in items.iter().enumerate() {
        length += item.as_ref().chars().count() + if index > 0 { gap } else { 0 };
        lengths.push(length);
    }
    let join = |count: usize| {
        let kept: Vec<&str> = items.iter().take(count).map(AsRef::as_ref).collect();
        kept.join(separator)
    };
    if length <= max_chars {
        return join(items.len());
    }
    for count in (1..items.len()).rev() {
        if lengths[count] + gap >= max_chars {
            continue;
        }
        let rest = more(items.len() - count);
        if lengths[count] + gap + rest.chars().count() <= max_chars {
            return format!("{}{separator}{rest}", join(count));
        }
    }
    truncate(&more(items.len()), max_chars).into_owned()
}

/// `text` with its placeholders filled in: each `{name}` becomes what
/// `value` returns for `name`. For texts the staff of a server write
/// themselves, such as a welcome message with `{member}`.
///
/// A placeholder `value` returns `None` for stays as it is written, and so
/// does a brace that belongs to none. `{{` and `}}` are one brace. The
/// values are put in as they are and not looked through again, so a member
/// whose name is `{server}` fills in nothing; [`safe`] keeps such a name
/// from pinging or formatting.
///
/// Check the text with [`placeholders`] when it is saved, to tell the staff
/// about a name that does not exist.
///
/// # Examples
///
/// ```
/// use rda_model::format::{fill, safe};
///
/// let text = fill("Welcome {member}! You are number {count}.", |name| match name {
///     "member" => Some(safe("Ada")),
///     "count" => Some("42".to_owned()),
///     _ => None,
/// });
/// assert_eq!(text, "Welcome Ada! You are number 42.");
/// ```
pub fn fill(text: &str, mut value: impl FnMut(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    for piece in pieces(text) {
        match piece {
            Piece::Text(text) => out.push_str(text),
            Piece::Placeholder(name) => match value(name) {
                Some(value) => out.push_str(&value),
                None => {
                    out.push('{');
                    out.push_str(name);
                    out.push('}');
                }
            },
        }
    }
    out
}

/// The names of the placeholders in `text` that [`fill`] asks for, in order,
/// repeats included.
///
/// # Examples
///
/// ```
/// use rda_model::format::placeholders;
///
/// let known = ["member", "server"];
/// let unknown = placeholders("Hi {member}, welcome to {sever}!").find(|name| !known.contains(name));
/// assert_eq!(unknown, Some("sever"));
/// ```
pub fn placeholders(text: &str) -> impl Iterator<Item = &str> {
    pieces(text).filter_map(|piece| match piece {
        Piece::Placeholder(name) => Some(name),
        Piece::Text(_) => None,
    })
}

/// A part of a text for [`fill`].
enum Piece<'a> {
    Text(&'a str),
    Placeholder(&'a str),
}

/// Cuts `text` at its placeholders: letters, digits, `_`, `-` and `.` in
/// braces.
fn pieces(text: &str) -> impl Iterator<Item = Piece<'_>> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let first = rest.chars().next()?;
        if first != '{' && first != '}' {
            let end = rest.find(['{', '}']).unwrap_or(rest.len());
            let (plain, after) = rest.split_at(end);
            rest = after;
            return Some(Piece::Text(plain));
        }
        if rest.starts_with("{{") || rest.starts_with("}}") {
            let brace = &rest[..1];
            rest = &rest[2..];
            return Some(Piece::Text(brace));
        }
        let name = rest
            .strip_prefix('{')
            .and_then(|inner| inner.split_once('}'));
        let named = |name: &str| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
        };
        if let Some((name, after)) = name
            && named(name)
        {
            rest = after;
            return Some(Piece::Placeholder(name));
        }
        let brace = &rest[..1];
        rest = &rest[1..];
        Some(Piece::Text(brace))
    })
}

/// Text from a user, such as a name or a reason, so that it shows as typed:
/// markdown is escaped ([`escape_markdown`](super::escape_markdown)) and mentions are broken
/// ([`escape_mentions`](super::escape_mentions)), so `@everyone` in it cannot ping. Links keep
/// working, also those with an `@` in them.
///
/// It is what [`MessageBuilder::push_safe`](super::MessageBuilder::push_safe)
/// appends, for use in `format!`. To show the text in a code span or block,
/// use [`code`](super::code) or [`code_block`](super::code_block) instead:
/// escapes are not read there.
///
/// # Examples
///
/// ```
/// use rda_model::format::safe;
///
/// let name = "*star* @everyone";
/// assert_eq!(
///     format!("{} joined.", safe(name)),
///     "\\*star\\* @\u{200b}everyone joined."
/// );
/// ```
pub fn safe(text: &str) -> String {
    escape_all(text)
}

/// `duration` in the short form people write: `1d12h`, `90s` as `1m30s`,
/// and `0s` for nothing. Parts of a second are dropped, and the largest unit
/// is the day.
///
/// Options, form fields and prefix commands that take a [`Duration`] read
/// this form back as the same value, so it suits the default of a field and
/// a setting shown to users. For a moment in time, such as when a timeout
/// ends, a [`Timestamp`](crate::timestamp::Timestamp) shows better: every
/// reader sees it in their own language.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use rda_model::format::duration;
/// use rda_model::utils::args::FromArg;
///
/// let muted = Duration::from_secs(36 * 60 * 60);
/// assert_eq!(duration(muted), "1d12h");
/// assert_eq!(Duration::from_arg("1d12h"), Ok(muted));
/// ```
pub fn duration(duration: Duration) -> String {
    use std::fmt::Write as _;

    let mut rest = duration.as_secs();
    let mut text = String::new();
    for (unit, seconds) in [("d", 86_400), ("h", 3600), ("m", 60), ("s", 1)] {
        if rest >= seconds {
            let _ = write!(text, "{}{unit}", rest / seconds);
            rest %= seconds;
        }
    }
    if text.is_empty() {
        text.push_str("0s");
    }
    text
}

/// The mention as message markup, for everything that takes text, such as an
/// embed field.
impl From<Mention> for String {
    fn from(mention: Mention) -> Self {
        mention.to_string()
    }
}

/// The mention as message markup, for everything that takes text, such as an
/// embed field.
impl From<Mention> for Str {
    fn from(mention: Mention) -> Self {
        mention.to_string().into()
    }
}

/// The timestamp as message markup, for everything that takes text, such as
/// an embed field.
impl From<FormattedTimestamp> for String {
    fn from(timestamp: FormattedTimestamp) -> Self {
        timestamp.to_string()
    }
}

/// The timestamp as message markup, for everything that takes text, such as
/// an embed field.
impl From<FormattedTimestamp> for Str {
    fn from(timestamp: FormattedTimestamp) -> Self {
        timestamp.to_string().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::MessageBuilder;
    use crate::id::UserId;
    use crate::utils::args::FromArg;

    #[test]
    fn a_cut_text_never_exceeds_its_limit() {
        assert_eq!(truncate("", 0), "");
        assert_eq!(truncate("a", 0), "");
        assert_eq!(truncate("ab", 1), "…");
        assert_eq!(truncate("ab cd", 4), "ab…");
        for text in ["Übermut tut selten gut", "🎉🎉🎉🎉", "plain"] {
            let length = text.chars().count();
            for limit in 0..length + 2 {
                let cut = truncate(text, limit);
                assert!(cut.chars().count() <= limit, "{cut:?} at {limit}");
                assert_eq!(cut == text, length <= limit, "{cut:?} at {limit}");
            }
        }
    }

    #[test]
    fn a_joined_list_never_goes_over_its_limit() {
        let more = |left: usize| format!("+{left}");
        let items = ["Übung", "b", "", "dddd", "🎉🎉"];
        let whole = items.join(" · ");
        for limit in 0..whole.chars().count() + 2 {
            let joined = join_fitting(items, " · ", limit, more);
            assert!(joined.chars().count() <= limit, "{joined:?} at {limit}");
            assert_eq!(
                joined == whole,
                limit >= whole.chars().count(),
                "at {limit}"
            );
        }
        assert_eq!(join_fitting(items, " · ", 11, more), "Übung · +4");
        assert_eq!(join_fitting(items, " · ", 4, more), "+5");
        let none: [&str; 0] = [];
        assert_eq!(join_fitting(none, ", ", 0, more), "");
    }

    #[test]
    fn placeholders_are_filled_once() {
        let fill_in = |text: &str| {
            fill(text, |name| match name {
                "a" => Some("{b}".to_owned()),
                "b" => Some("B".to_owned()),
                "über" => Some("Ü".to_owned()),
                _ => None,
            })
        };
        for (text, expected) in [
            ("", ""),
            ("{a}{b}", "{b}B"),
            ("{{a}} {{{b}}}", "{a} {B}"),
            ("{c} {} { b } {b", "{c} {} { b } {b"),
            ("} {über}{", "} Ü{"),
            ("{a {b}", "{a B"),
        ] {
            assert_eq!(fill_in(text), expected, "{text}");
        }
        let names: Vec<_> = placeholders("{a} {{b}} {c.d} {a}").collect();
        assert_eq!(names, ["a", "c.d", "a"]);
    }

    #[test]
    fn safe_text_is_what_the_builder_appends() {
        let text = "*@everyone* <@1> `x`";
        let built = MessageBuilder::new().push_safe(text).build();
        assert_eq!(safe(text), built);
    }

    #[test]
    fn a_written_duration_reads_back_the_same() {
        for seconds in [0, 1, 59, 60, 3601, 90_061, 86_400 * 400] {
            let length = Duration::from_secs(seconds);
            assert_eq!(Duration::from_arg(&duration(length)), Ok(length));
        }
        assert_eq!(duration(Duration::from_millis(1900)), "1s");
    }

    #[test]
    fn mentions_and_times_are_text() {
        let mention = UserId::new(1).unwrap().mention();
        assert_eq!(String::from(mention), "<@1>");
        assert_eq!(Str::from(mention), "<@1>");
        let time = crate::timestamp::Timestamp::from_unix_millis(0).unwrap();
        assert_eq!(String::from(time.relative()), "<t:0:R>");
        assert_eq!(Str::from(time.relative()), "<t:0:R>");
    }
}
