//! Finding mentions and custom emojis in a text.

use std::ops::Range;

use super::Mention;
use crate::utils::args::CustomEmoji;

/// The longest mention: `<@!` or `<@&`, 20 digits and `>`.
const MENTION_MAX: usize = 24;
/// The longest custom emoji: `<a:`, a name of 32, `:`, 20 digits and `>`.
const EMOJI_MAX: usize = 57;

/// The next piece of markup at or after `from` that `parse` reads: `<`, up
/// to `max` bytes in all, and `>`.
fn next<T>(
    text: &str,
    mut from: usize,
    max: usize,
    parse: impl Fn(&str) -> Option<T>,
) -> Option<(Range<usize>, T)> {
    while let Some(offset) = text[from..].find('<') {
        let start = from + offset;
        // Both ends are ASCII, so they are character boundaries even when
        // the text between or after them is not ASCII.
        let window = text.as_bytes()[start..].iter().take(max);
        if let Some(length) = window.clone().position(|byte| *byte == b'>') {
            let range = start..start + length + 1;
            if let Some(found) = parse(&text[range.clone()]) {
                return Some((range, found));
            }
        }
        // `<<@1>` still has a mention in it.
        from = start + 1;
    }
    None
}

/// The mentions in a text, from [`Mention::find_all`].
#[derive(Clone, Debug)]
#[must_use = "an iterator does nothing until it is used"]
pub struct FindMentions<'t> {
    text: &'t str,
    from: usize,
}

impl Iterator for FindMentions<'_> {
    type Item = (Range<usize>, Mention);

    fn next(&mut self) -> Option<Self::Item> {
        let found = next(self.text, self.from, MENTION_MAX, Mention::parse);
        self.from = found
            .as_ref()
            .map_or(self.text.len(), |(range, _)| range.end);
        found
    }
}

impl std::iter::FusedIterator for FindMentions<'_> {}

impl Mention {
    /// The user, role and channel mentions in `text`, in order, each with
    /// the bytes it takes (`&text[range]` is the mention as written).
    ///
    /// A message says itself which users and roles it mentions; this also
    /// finds the channels, and works on any text, such as a form's answer. A
    /// mention that comes twice is given twice, and what only looks like one
    /// is left out. Text in code blocks is searched too, although the client
    /// shows no mention there.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::format::Mention;
    ///
    /// let text = "See <#103735883630395392>, <@80351110224678912>!";
    /// let channels: Vec<_> = Mention::find_all(text).filter_map(|(_, found)| found.channel()).collect();
    /// assert_eq!(channels.len(), 1);
    ///
    /// let (range, _) = Mention::find_all(text).next().unwrap();
    /// assert_eq!(&text[range], "<#103735883630395392>");
    /// ```
    pub fn find_all(text: &str) -> FindMentions<'_> {
        FindMentions { text, from: 0 }
    }
}

/// The custom emojis in a text, from [`CustomEmoji::find_all`].
#[derive(Clone, Debug)]
#[must_use = "an iterator does nothing until it is used"]
pub struct FindCustomEmojis<'t> {
    text: &'t str,
    from: usize,
}

impl Iterator for FindCustomEmojis<'_> {
    type Item = (Range<usize>, CustomEmoji);

    fn next(&mut self) -> Option<Self::Item> {
        let found = next(self.text, self.from, EMOJI_MAX, CustomEmoji::parse);
        self.from = found
            .as_ref()
            .map_or(self.text.len(), |(range, _)| range.end);
        found
    }
}

impl std::iter::FusedIterator for FindCustomEmojis<'_> {}

impl CustomEmoji {
    /// The custom emojis in `text` (`<:name:id>`, `<a:name:id>`), in order,
    /// each with the bytes it takes. An emoji that comes twice is given
    /// twice; Unicode emojis are not custom and are left out.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::utils::args::CustomEmoji;
    ///
    /// let text = "nice <a:wave:392938283556143104> <:cat:392938283556143105>";
    /// let names: Vec<_> = CustomEmoji::find_all(text).map(|(_, emoji)| emoji.name().to_owned()).collect();
    /// assert_eq!(names, ["wave", "cat"]);
    /// ```
    pub fn find_all(text: &str) -> FindCustomEmojis<'_> {
        FindCustomEmojis { text, from: 0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_are_found_with_their_place() {
        let text = "\u{e4}<@80351110224678912> <<@&165511591545143296>\u{433}\u{434}<#1>\u{1f44b}";
        let found: Vec<_> = Mention::find_all(text)
            .map(|(range, mention)| (&text[range], mention.to_string()))
            .collect();
        for (written, mention) in &found {
            assert_eq!(written, mention);
        }
        assert_eq!(found.len(), 3, "{found:?}");
    }

    #[test]
    fn what_is_no_mention_is_left_out() {
        for text in [
            "",
            "<",
            "<@>",
            "<@1",
            "@1>",
            "<@\u{e4}>",
            "</ping:1>",
            "<:a:1>",
            "<@$1>",
        ] {
            assert_eq!(Mention::find_all(text).count(), 0, "{text}");
        }
        let longest = format!("<@&{}>", u64::MAX);
        assert_eq!(Mention::find_all(&longest).count(), 1);
    }

    #[test]
    fn emojis_are_found_up_to_the_longest_name() {
        let longest = format!("<a:{}:{}>", "x".repeat(32), u64::MAX);
        assert_eq!(longest.len(), EMOJI_MAX);
        let text = format!("<@1>{longest}\u{1f44b}<:b:392938283556143104>");
        let found: Vec<_> = CustomEmoji::find_all(&text).collect();
        assert_eq!(found.len(), 2);
        assert_eq!(&text[found[0].0.clone()], longest);
        assert!(found[0].1.animated() && !found[1].1.animated());
    }
}
