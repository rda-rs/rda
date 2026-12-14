//! The tokenizer behind [`Args`](super::Args): splits text into words,
//! quoted strings and code spans in one left-to-right pass.

use std::borrow::Cow;

use super::ArgErrorKind;

/// Quote pairs: an opening quote and the quotes that close it.
///
/// ASCII quotes, the typographic quotes phones and macOS substitute
/// automatically ("smart quotes"), the German and Polish low-high pairs and
/// guillemets in both directions, and the CJK corner and full-width quotes.
const QUOTES: &[(char, &[char])] = &[
    ('"', &['"']),
    ('\'', &['\'']),
    ('\u{201C}', &['\u{201D}']),             // “ ”
    ('\u{2018}', &['\u{2019}']),             // ‘ ’
    ('\u{201E}', &['\u{201C}', '\u{201D}']), // „ “ and „ ”
    ('\u{201A}', &['\u{2018}', '\u{2019}']), // ‚ ‘ and ‚ ’
    ('\u{00AB}', &['\u{00BB}']),             // « »
    ('\u{00BB}', &['\u{00AB}']),             // » «
    ('\u{2039}', &['\u{203A}']),             // ‹ ›
    ('\u{203A}', &['\u{2039}']),             // › ‹
    ('\u{300C}', &['\u{300D}']),             // 「 」
    ('\u{300E}', &['\u{300F}']),             // 『 』
    ('\u{FF02}', &['\u{FF02}']),             // ＂ ＂
];

/// The closing quotes of `open`, if it opens a quoted argument.
fn closing_quotes(open: char) -> Option<&'static [char]> {
    QUOTES
        .iter()
        .find(|(candidate, _)| *candidate == open)
        .map(|(_, close)| *close)
}

/// Whether a backslash before `c` escapes it.
///
/// Only quotes, whitespace and the backslash itself can be escaped, so text
/// such as `C:\Users` or `\n` in an argument stays as typed.
fn is_escapable(c: char) -> bool {
    c == '\\'
        || c.is_whitespace()
        || QUOTES
            .iter()
            .any(|(open, close)| *open == c || close.contains(&c))
}

/// One token: its text after quotes and escapes were removed, and where it
/// was in the input.
#[derive(Debug)]
pub(super) struct Lexed<'a> {
    pub(super) text: Cow<'a, str>,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) quoted: bool,
}

/// Reads the token that starts at byte `from` of `input` (after skipping
/// whitespace), or `None` at the end of the input.
///
/// Each character is looked at once, apart from the search for the end of
/// a code span, which also only moves forward: the cost is linear in the
/// length of the token.
pub(super) fn next(input: &str, from: usize) -> Result<Option<Lexed<'_>>, ArgErrorKind> {
    let rest = &input[from..];
    let trimmed = rest.trim_start();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let start = from + (rest.len() - trimmed.len());
    let first = trimmed.chars().next().unwrap_or_default();
    match closing_quotes(first) {
        Some(close) => quoted(input, start, first, close).map(Some),
        None => Ok(Some(word(input, start))),
    }
}

/// A quoted argument starting with the quote `open` at byte `start`.
///
/// A closing quote ends the argument only when whitespace or the end of the
/// input follows it, so an apostrophe inside the text (`'it's here'`) does
/// not end it early. An argument without a closing quote is an error.
fn quoted<'a>(
    input: &'a str,
    start: usize,
    open: char,
    close: &[char],
) -> Result<Lexed<'a>, ArgErrorKind> {
    let body = start + open.len_utf8();
    let mut text = Text::new(input, body);
    let mut chars = input[body..].char_indices().peekable();
    while let Some((offset, c)) = chars.next() {
        let at = body + offset;
        if c == '\\' {
            if let Some(&(_, next)) = chars.peek().filter(|(_, next)| is_escapable(*next)) {
                text.escape(at, next);
                chars.next();
                continue;
            }
        } else if close.contains(&c) {
            let after = at + c.len_utf8();
            if input[after..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
            {
                return Ok(Lexed {
                    text: text.finish(at),
                    start,
                    end: after,
                    quoted: true,
                });
            }
        }
        text.push(c);
    }
    Err(ArgErrorKind::UnclosedQuote { open })
}

/// An unquoted word starting at byte `start`, ending at whitespace.
///
/// A code span (`` `a b` `` or a fenced block) is kept whole, whitespace
/// included, and nothing inside it is unescaped. A backslash escapes a
/// following quote, whitespace or backslash.
fn word(input: &str, start: usize) -> Lexed<'_> {
    let mut text = Text::new(input, start);
    let mut at = start;
    while let Some(c) = input[at..].chars().next() {
        if c.is_whitespace() {
            break;
        }
        if c == '`'
            && let Some(end) = code_span_end(input, at)
        {
            text.push_str(at, end);
            at = end;
            continue;
        }
        if c == '\\'
            && let Some(next) = input[at + 1..].chars().next().filter(|c| is_escapable(*c))
        {
            text.escape(at, next);
            at += 1 + next.len_utf8();
            continue;
        }
        text.push(c);
        at += c.len_utf8();
    }
    Lexed {
        text: text.finish(at),
        start,
        end: at,
        quoted: false,
    }
}

/// The end (exclusive) of the code span whose opening backticks start at
/// byte `start`, or `None` if it is never closed.
///
/// One or two backticks open an inline span closed by the same number;
/// three or more open a fenced block closed by three.
pub(super) fn code_span_end(input: &str, start: usize) -> Option<usize> {
    let ticks = input[start..].bytes().take_while(|b| *b == b'`').count();
    let fence = match ticks {
        1 => "`",
        2 => "``",
        _ => "```",
    };
    let body = start + fence.len();
    input[body..]
        .find(fence)
        .map(|offset| body + offset + fence.len())
}

/// The text of a token, borrowed from the input until an escape forces a
/// copy.
struct Text<'a> {
    input: &'a str,
    /// Where the borrowed text starts.
    start: usize,
    /// The copy, once an escape was seen.
    owned: Option<String>,
}

impl<'a> Text<'a> {
    fn new(input: &'a str, start: usize) -> Self {
        Self {
            input,
            start,
            owned: None,
        }
    }

    /// Adds the character `c`.
    fn push(&mut self, c: char) {
        if let Some(owned) = &mut self.owned {
            owned.push(c);
        }
    }

    /// Adds the input between bytes `from` and `to`.
    fn push_str(&mut self, from: usize, to: usize) {
        if let Some(owned) = &mut self.owned {
            owned.push_str(&self.input[from..to]);
        }
    }

    /// Replaces the backslash at byte `at` and the character after it with
    /// that character.
    fn escape(&mut self, at: usize, c: char) {
        let owned = self
            .owned
            .get_or_insert_with(|| self.input[self.start..at].to_owned());
        owned.push(c);
    }

    /// The text, which ends at byte `end` if nothing was escaped.
    fn finish(self, end: usize) -> Cow<'a, str> {
        match self.owned {
            Some(owned) => Cow::Owned(owned),
            None => Cow::Borrowed(&self.input[self.start..end]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All tokens of `input`, as text.
    fn tokens(input: &str) -> Result<Vec<String>, ArgErrorKind> {
        let mut out = Vec::new();
        let mut at = 0;
        while let Some(token) = next(input, at)? {
            at = token.end;
            out.push(token.text.into_owned());
        }
        Ok(out)
    }

    #[test]
    fn splits_words_and_quotes() {
        let cases: &[(&str, &[&str])] = &[
            ("", &[]),
            ("   \n\t ", &[]),
            ("ban member", &["ban", "member"]),
            ("  spaced   out  ", &["spaced", "out"]),
            ("line\nbreak", &["line", "break"]),
            (r#""Ada Lovelace" 42"#, &["Ada Lovelace", "42"]),
            (r#""""#, &[""]),
            (r#"'it's here' next"#, &["it's here", "next"]),
            (r#""a"b c""#, &["a\"b c"]),
            ("“smart quotes” work", &["smart quotes", "work"]),
            ("„Guten Tag“ und „Hallo”", &["Guten Tag", "und", "Hallo"]),
            ("«mot» »Wort«", &["mot", "Wort"]),
            ("「こんにちは 世界」", &["こんにちは 世界"]),
            ("don't stop", &["don't", "stop"]),
            ("mid\"word quote", &["mid\"word", "quote"]),
        ];
        for (input, expected) in cases {
            assert_eq!(tokens(input).unwrap(), *expected, "input: {input:?}");
        }
    }

    #[test]
    fn handles_escapes() {
        let cases: &[(&str, &[&str])] = &[
            (r#"\"quoted\""#, &["\"quoted\""]),
            (r"one\ word", &["one word"]),
            (r#""say \"hi\"""#, &["say \"hi\""]),
            (r"back\\slash", &[r"back\slash"]),
            (r"C:\Users\docs \n", &[r"C:\Users\docs", r"\n"]),
            (r"trailing\", &[r"trailing\"]),
            (r#""keep \n as is""#, &[r"keep \n as is"]),
        ];
        for (input, expected) in cases {
            assert_eq!(tokens(input).unwrap(), *expected, "input: {input:?}");
        }
    }

    #[test]
    fn borrows_unless_escaped() {
        let token = next(r#"  "plain text" "#, 0).unwrap().unwrap();
        assert!(matches!(token.text, Cow::Borrowed("plain text")));
        assert_eq!((token.start, token.end, token.quoted), (2, 14, true));

        let token = next(r"a\ b", 0).unwrap().unwrap();
        assert!(matches!(token.text, Cow::Owned(_)));
    }

    #[test]
    fn keeps_code_spans_whole() {
        let cases: &[(&str, &[&str])] = &[
            ("eval `1 + 2` now", &["eval", "`1 + 2`", "now"]),
            ("``a ` b`` x", &["``a ` b``", "x"]),
            (
                "```rs\nlet x = \"a b\";\n``` done",
                &["```rs\nlet x = \"a b\";\n```", "done"],
            ),
            (r"`a\ b`", &[r"`a\ b`"]),
            ("`unclosed span", &["`unclosed", "span"]),
            ("x`a b`y z", &["x`a b`y", "z"]),
        ];
        for (input, expected) in cases {
            assert_eq!(tokens(input).unwrap(), *expected, "input: {input:?}");
        }
    }

    #[test]
    fn unclosed_quotes_are_errors() {
        assert_eq!(
            tokens(r#"say "hello"#),
            Err(ArgErrorKind::UnclosedQuote { open: '"' })
        );
        assert_eq!(
            tokens(r#""escaped close\""#),
            Err(ArgErrorKind::UnclosedQuote { open: '"' })
        );
        assert_eq!(
            tokens("„nur auf"),
            Err(ArgErrorKind::UnclosedQuote { open: '\u{201E}' })
        );
        assert_eq!(
            tokens("'tis"),
            Err(ArgErrorKind::UnclosedQuote { open: '\'' })
        );
    }
}
