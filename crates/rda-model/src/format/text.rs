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
