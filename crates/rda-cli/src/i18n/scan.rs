//! A line scanner that finds the entries of a Fluent file and the
//! `$variables` each message uses.
//!
//! The Fluent parser in `fluent-bundle` reports syntax errors, but its
//! syntax tree types are not reachable through `fluent-bundle`'s public
//! API, so the entries themselves are found here. The scanner follows the
//! same rules as the `i18n!` macro, so both agree on which keys and
//! variables a file has:
//!
//! - A line that starts with an ASCII letter and reads `key =` starts a
//!   message; `-key =` starts a term.
//! - Indented lines, and lines starting with `}`, `[`, `*` or `.`, continue
//!   the current entry (multiline text, select variants, attributes).
//!   Blank lines may sit inside an entry.
//! - Anything else (comments, junk) ends the current entry.
//! - A variable is `$name` inside a `{ ... }` placeable, outside string
//!   literals; placeables may span lines. Variables in attributes count
//!   for their message.

/// One message or term definition in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    /// The identifier; terms keep their leading `-` (`-brand`).
    pub(crate) key: String,
    /// The 1-based line the definition starts on.
    pub(crate) line: usize,
    /// The byte offset of that line in the source.
    pub(crate) offset: usize,
    /// The variables the message uses, in order of first use. Always
    /// empty for terms: a term gets its values from the message that
    /// calls it, not from the call site.
    pub(crate) variables: Vec<String>,
}

impl Entry {
    /// Whether this is a term (`-brand = ...`) rather than a message.
    pub(crate) fn is_term(&self) -> bool {
        self.key.starts_with('-')
    }
}

/// Every entry of `source`, in file order. A key defined twice appears
/// twice, so the caller can report the duplicate.
pub(crate) fn scan(source: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    // The message whose continuation lines are being read; `None` inside
    // a term, a comment or junk.
    let mut current: Option<usize> = None;
    let mut placeables = Placeables::default();
    let mut offset = 0;
    for (index, raw) in source.split_inclusive('\n').enumerate() {
        let line_offset = offset;
        offset += raw.len();
        let line = raw.trim_end_matches(['\n', '\r']);
        match line.chars().next() {
            None => {}
            Some(first) if first.is_ascii_alphabetic() || first == '-' => {
                current = None;
                placeables = Placeables::default();
                let Some((key, rest)) = definition(line) else {
                    continue;
                };
                entries.push(Entry {
                    key: key.to_owned(),
                    line: index + 1,
                    offset: line_offset,
                    variables: Vec::new(),
                });
                if first != '-' {
                    let last = entries.len() - 1;
                    placeables.read(rest, &mut entries[last].variables);
                    current = Some(last);
                }
            }
            Some(' ' | '\t' | '}' | '[' | '*' | '.') => {
                if let Some(index) = current {
                    placeables.read(line, &mut entries[index].variables);
                }
            }
            Some(_) => {
                current = None;
                placeables = Placeables::default();
            }
        }
    }
    entries
}

/// Splits `key = rest` (or `-key = rest`) at the start of a line.
fn definition(line: &str) -> Option<(&str, &str)> {
    let name_start = usize::from(line.starts_with('-'));
    let name = &line[name_start..];
    if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
        return None;
    }
    let end = name
        .find(|c: char| !is_identifier_char(c))
        .unwrap_or(name.len());
    let rest = name[end..]
        .trim_start_matches([' ', '\t'])
        .strip_prefix('=')?;
    Some((&line[..name_start + end], rest))
}

/// A character allowed after the first one of a Fluent identifier.
fn is_identifier_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

/// Where the scanner is inside `{ ... }` placeables, carried across the
/// lines of one entry.
#[derive(Default)]
struct Placeables {
    depth: usize,
    in_string: bool,
}

impl Placeables {
    /// Reads one line (or the rest of the first line) of a message and
    /// adds the variables it uses to `variables`.
    fn read(&mut self, text: &str, variables: &mut Vec<String>) {
        let mut chars = text.char_indices();
        while let Some((at, c)) = chars.next() {
            if self.in_string {
                match c {
                    // An escaped character, such as `\"`, cannot end the
                    // string.
                    '\\' => {
                        chars.next();
                    }
                    '"' => self.in_string = false,
                    _ => {}
                }
                continue;
            }
            match c {
                '{' => self.depth += 1,
                '}' => self.depth = self.depth.saturating_sub(1),
                '"' if self.depth > 0 => self.in_string = true,
                // Outside a placeable, `$` is plain text ("Cost: $5").
                '$' if self.depth > 0 => {
                    let rest = &text[at + 1..];
                    let end = rest
                        .find(|c: char| !is_identifier_char(c))
                        .unwrap_or(rest.len());
                    let name = &rest[..end];
                    if name.starts_with(|c: char| c.is_ascii_alphabetic())
                        && !variables.iter().any(|known| known == name)
                    {
                        variables.push(name.to_owned());
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys_and_variables(source: &str) -> Vec<(String, usize, Vec<String>)> {
        scan(source)
            .into_iter()
            .map(|entry| (entry.key, entry.line, entry.variables))
            .collect()
    }

    fn owned(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn finds_messages_terms_and_variables_with_lines() {
        let source = "# A comment with { $ignored }\r\n\
            -brand = Example { $also-ignored }\r\n\
            hello = Hello!\r\n\
            rolled = { $user } rolled { $number }. Cost: $5\r\n\
            items =\r\n    { $count ->\r\n        [one] One item in { $place }\r\n\
            \x20      *[other] { $count } items { \"{ $not-a-variable }\" }\r\n    }\r\n\
            \r\n    .title = Items of { $owner-name }\r\n\
            hello = Hello again!\r\n";
        assert_eq!(
            keys_and_variables(source),
            [
                ("-brand".to_owned(), 2, owned(&[])),
                ("hello".to_owned(), 3, owned(&[])),
                ("rolled".to_owned(), 4, owned(&["user", "number"])),
                (
                    "items".to_owned(),
                    5,
                    owned(&["count", "place", "owner-name"])
                ),
                ("hello".to_owned(), 12, owned(&[])),
            ]
        );
        let entries = scan(source);
        assert!(entries[0].is_term());
        assert!(!entries[1].is_term());
        assert_eq!(&source[entries[1].offset..entries[1].offset + 5], "hello");
    }

    #[test]
    fn lines_that_are_not_definitions_end_the_entry() {
        let source = "greeting = Hi\n## Section\n    { $orphan }\nnot a definition\n";
        assert_eq!(
            keys_and_variables(source),
            [("greeting".to_owned(), 1, owned(&[]))]
        );
    }
}
