//! Drift: what Discord sent that this version of RDA does not know.
//!
//! RDA's model never fails on something new. An enum value it does not know
//! is kept as `Unknown(UnknownValue(..))`, a union shape it does not know as
//! an `Unknown { kind, raw }` variant, and, with the `retain-unknown` feature
//! of `rda-model`, every object key it has no field for lands in the
//! struct's `extra` field. The model has no visitor over these, so the
//! contract bot finds them in a value's `Debug` output, which every model
//! type has and which names each struct and field. [`scan`] walks that text
//! and reports each finding with the path of field names that leads to it.
//!
//! Limits: a missing optional field cannot be seen (it parses as `None`),
//! and without `retain-unknown` unknown keys are skipped by the parser, so
//! only unknown values and shapes are reported.

use std::collections::BTreeMap;
use std::fmt;

use serde::Serialize;

/// What kind of drift was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftKind {
    /// An object key the model has no field for (needs `retain-unknown`).
    UnknownField,
    /// An enum value the model does not know.
    UnknownValue,
    /// A union shape the model does not know (its `Unknown { .. }` variant).
    UnknownVariant,
    /// A gateway dispatch the model does not know.
    UnknownEvent,
    /// A gateway dispatch the model knows but could not parse.
    ParseFailure,
}

impl fmt::Display for DriftKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::UnknownField => "unknown field",
            Self::UnknownValue => "unknown value",
            Self::UnknownVariant => "unknown variant",
            Self::UnknownEvent => "unknown event",
            Self::ParseFailure => "parse failure",
        })
    }
}

/// One piece of drift.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Drift {
    /// What was found.
    pub kind: DriftKind,
    /// Where it was found: the value that was scanned, such as
    /// `GET /users/@me` or `MESSAGE_CREATE`.
    pub source: String,
    /// The innermost model type around it, such as `EmbedAuthor`; empty
    /// when the `Debug` output names none.
    pub type_name: String,
    /// The field names from the scanned value down to it, such as
    /// `embeds[].author`; empty at the top level.
    pub path: String,
    /// The unknown key, the field holding the unknown value, or the event
    /// name.
    pub name: String,
    /// For an unknown value, the value as Discord sent it; for an unknown
    /// field, the JSON kind of its value (`string`, `object`, ...).
    pub detail: String,
}

impl Drift {
    /// The identity used to count repeats: everything except the source.
    pub fn key(&self) -> (DriftKind, &str, &str, &str, &str) {
        (
            self.kind,
            &self.type_name,
            &self.path,
            &self.name,
            &self.detail,
        )
    }
}

/// Drift found across walks, counted by identity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DriftTally {
    seen: BTreeMap<Drift, u64>,
}

impl DriftTally {
    /// Counts `drift`. The source of the first sighting is kept.
    pub fn add(&mut self, drift: &Drift) {
        let existing = self
            .seen
            .keys()
            .find(|seen| seen.key() == drift.key())
            .cloned();
        *self
            .seen
            .entry(existing.unwrap_or_else(|| drift.clone()))
            .or_insert(0) += 1;
    }

    /// Each distinct drift with how often it was seen, in a stable order.
    pub fn entries(&self) -> impl Iterator<Item = (&Drift, u64)> {
        self.seen.iter().map(|(drift, count)| (drift, *count))
    }

    /// The number of distinct drifts.
    pub fn len(&self) -> usize {
        self.seen.len()
    }

    /// Whether nothing was counted.
    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

/// Scans a model value for drift; `source` names it in the findings.
pub fn scan<T: fmt::Debug + ?Sized>(source: &str, value: &T) -> Vec<Drift> {
    scan_debug(source, &format!("{value:?}"))
}

/// One open bracket in the `Debug` text.
#[derive(Debug)]
struct Frame {
    open: char,
    /// The identifier before the bracket: a struct or variant name.
    name: String,
    /// In a `{ .. }` frame, the field whose value is being read.
    field: Option<String>,
    /// A `[ .. ]` frame holding the entries of an `extra` field.
    extra: bool,
}

/// A token of `Debug` output.
#[derive(Clone, Debug, PartialEq)]
enum Token {
    Ident(String),
    Str(String),
    Open(char),
    Close,
    Colon,
    Other,
}

/// Scans `Debug` text (non-pretty `{:?}` output) for drift.
pub fn scan_debug(source: &str, text: &str) -> Vec<Drift> {
    let chars: Vec<char> = text.chars().collect();
    let mut found = Vec::new();
    let mut frames: Vec<Frame> = Vec::new();
    let mut previous = Token::Other;
    // The finding whose value kind the next identifier gives.
    let mut kind_for: Option<usize> = None;
    // Set after `(` opens an entry of an `extra` field: the key comes next.
    let mut expect_key = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let token = match c {
            c if c.is_whitespace() => {
                i += 1;
                continue;
            }
            '"' => {
                let (value, next) = read_string(&chars, i);
                i = next;
                Token::Str(value)
            }
            '\'' => {
                // A char literal; skip it.
                let (_, next) = read_quoted(&chars, i, '\'');
                i = next;
                Token::Other
            }
            c if c.is_alphanumeric() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                Token::Ident(chars[start..i].iter().collect())
            }
            '(' if previous == Token::Ident("UnknownValue".into()) => {
                let end = matching_close(&chars, i);
                let value: String = chars[i + 1..end.min(chars.len())].iter().collect();
                found.push(finding(
                    source,
                    &frames,
                    DriftKind::UnknownValue,
                    None,
                    value,
                ));
                i = end + 1;
                previous = Token::Close;
                continue;
            }
            '{' | '(' | '[' => {
                i += 1;
                Token::Open(c)
            }
            '}' | ')' | ']' => {
                i += 1;
                Token::Close
            }
            ':' if chars.get(i + 1) != Some(&':') => {
                i += 1;
                Token::Colon
            }
            _ => {
                i += 1;
                Token::Other
            }
        };

        let entry_key = std::mem::take(&mut expect_key);
        match &token {
            Token::Open(open) => {
                let name = match &previous {
                    Token::Ident(name) => name.clone(),
                    _ => String::new(),
                };
                if *open == '{' && name == "Unknown" {
                    found.push(finding(
                        source,
                        &frames,
                        DriftKind::UnknownVariant,
                        None,
                        String::new(),
                    ));
                }
                let extra = *open == '[' && opens_extra(&frames);
                expect_key = *open == '(' && frames.last().is_some_and(|frame| frame.extra);
                frames.push(Frame {
                    open: *open,
                    name,
                    field: None,
                    extra,
                });
            }
            Token::Close => {
                frames.pop();
            }
            Token::Colon => {
                if let (Token::Ident(field), Some(frame)) = (&previous, frames.last_mut())
                    && frame.open == '{'
                {
                    frame.field = Some(field.clone());
                }
            }
            Token::Str(key) if entry_key => {
                // `frames` ends with the entry `(`, the `[`, `RawObject(`
                // and `Some(`; the struct is below them.
                let depth = frames.len().saturating_sub(4);
                found.push(finding(
                    source,
                    &frames[..depth],
                    DriftKind::UnknownField,
                    Some(key.clone()),
                    String::new(),
                ));
                kind_for = Some(found.len() - 1);
            }
            Token::Ident(kind) if kind_for.is_some() => {
                if let Some(index) = kind_for.take() {
                    found[index].detail = json_kind(kind).to_owned();
                }
            }
            _ => {}
        }
        previous = token;
    }
    found
}

/// Whether a `[` opened now holds `extra` entries: the frames end with
/// `Some(` and `RawObject(` inside a struct whose current field is `extra`.
fn opens_extra(frames: &[Frame]) -> bool {
    match frames {
        [.., owner, some, raw] => {
            owner.open == '{'
                && owner.field.as_deref() == Some("extra")
                && some.name == "Some"
                && raw.name == "RawObject"
        }
        _ => false,
    }
}

/// A finding at the position `frames` describe.
fn finding(
    source: &str,
    frames: &[Frame],
    kind: DriftKind,
    key: Option<String>,
    detail: String,
) -> Drift {
    let structs: Vec<&Frame> = frames.iter().filter(|frame| frame.open == '{').collect();
    let type_name = structs
        .iter()
        .rev()
        .map(|frame| frame.name.as_str())
        .find(|name| !name.is_empty() && *name != "Unknown")
        .unwrap_or_default()
        .to_owned();
    let mut segments: Vec<String> = Vec::new();
    for frame in frames {
        match frame.open {
            '{' => {
                if let Some(field) = &frame.field
                    && field != "extra"
                {
                    segments.push(field.clone());
                }
            }
            '[' => {
                if let Some(last) = segments.last_mut()
                    && !last.ends_with("[]")
                {
                    last.push_str("[]");
                }
            }
            _ => {}
        }
    }
    let name = match key {
        Some(key) => key,
        None => structs
            .last()
            .and_then(|frame| frame.field.clone())
            .unwrap_or_default(),
    };
    Drift {
        kind,
        source: source.to_owned(),
        type_name,
        path: segments.join("."),
        name,
        detail,
    }
}

/// The JSON kind of a `RawValue` variant name.
fn json_kind(variant: &str) -> &'static str {
    match variant {
        "Null" => "null",
        "Bool" => "bool",
        "Int" | "UInt" | "Float" => "number",
        "String" => "string",
        "Array" => "array",
        "Object" => "object",
        _ => "unknown",
    }
}

/// Reads a `"..."` string starting at `start`; returns it unescaped (simple
/// escapes only) and the index after the closing quote.
fn read_string(chars: &[char], start: usize) -> (String, usize) {
    read_quoted(chars, start, '"')
}

fn read_quoted(chars: &[char], start: usize, quote: char) -> (String, usize) {
    let mut value = String::new();
    let mut i = start + 1;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                if let Some(&escaped) = chars.get(i + 1) {
                    value.push(escaped);
                }
                i += 2;
            }
            c if c == quote => return (value, i + 1),
            c => {
                value.push(c);
                i += 1;
            }
        }
    }
    (value, i)
}

/// The index of the `)` matching the `(` at `open`, skipping strings; the
/// text length if it is unbalanced.
fn matching_close(chars: &[char], open: usize) -> usize {
    let mut depth = 0usize;
    let mut i = open;
    while i < chars.len() {
        match chars[i] {
            '"' => {
                i = read_string(chars, i).1;
                continue;
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    chars.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_without_drift_has_no_findings() {
        let text =
            r#"User { id: Id<UserMarker>(1), username: "a: {b}", flags: Some(0), extra: None }"#;
        assert!(scan_debug("GET /users/@me", text).is_empty());
    }

    #[test]
    fn unknown_values_are_found_with_their_path() {
        let text = "Message { id: Id<MessageMarker>(5), kind: Unknown(UnknownValue(99)), \
            embeds: [Embed { kind: Some(Unknown(UnknownValue(\"poll_result\"))), extra: None }], \
            timestamp: Timestamp(2026-01-01T00:00:00+00:00), extra: None }";
        let found = scan_debug("POST message", text);
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].kind, DriftKind::UnknownValue);
        assert_eq!(found[0].type_name, "Message");
        assert_eq!(found[0].path, "kind");
        assert_eq!(found[0].name, "kind");
        assert_eq!(found[0].detail, "99");
        assert_eq!(found[1].type_name, "Embed");
        assert_eq!(found[1].path, "embeds[].kind");
        assert_eq!(found[1].detail, "\"poll_result\"");
        assert_eq!(found[1].source, "POST message");
    }

    #[test]
    fn unknown_fields_come_from_extra() {
        let text = r#"Message { author: User { id: Id<UserMarker>(1), extra: Some(RawObject([("brand_new", Object([("nested", Array([Int(1)]))])), ("flag", Bool(true))])) }, extra: Some(RawObject([("top", String("x"))])) }"#;
        let found = scan_debug("m", text);
        let summary: Vec<(&str, &str, &str, &str)> = found
            .iter()
            .map(|d| {
                (
                    d.type_name.as_str(),
                    d.path.as_str(),
                    d.name.as_str(),
                    d.detail.as_str(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("User", "author", "brand_new", "object"),
                ("User", "author", "flag", "bool"),
                ("Message", "", "top", "string"),
            ]
        );
        assert!(found.iter().all(|d| d.kind == DriftKind::UnknownField));
    }

    #[test]
    fn nested_raw_keys_are_not_reported_twice() {
        // `nested` is a key inside the unknown value, not a field of User.
        let text = r#"User { extra: Some(RawObject([("a", Object([("nested", Null)]))])) }"#;
        let found = scan_debug("u", text);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "a");
    }

    #[test]
    fn unknown_union_shapes_are_found() {
        let text = "[Guild(GuildChannel { id: Id<ChannelMarker>(1), extra: None }), \
            Unknown { kind: Unknown(UnknownValue(77)), raw: Object([]) }]";
        let found = scan_debug("channels", text);
        let kinds: Vec<DriftKind> = found.iter().map(|d| d.kind).collect();
        assert_eq!(kinds, [DriftKind::UnknownVariant, DriftKind::UnknownValue]);
        assert_eq!(found[1].detail, "77");
        assert_eq!(found[1].name, "kind");
    }

    #[test]
    fn strings_that_look_like_drift_are_ignored() {
        let text = r#"Message { content: "UnknownValue(1) extra: Some(RawObject([(\"x\", Null)]))", extra: None }"#;
        assert!(scan_debug("m", text).is_empty());
    }

    #[test]
    fn the_tally_counts_repeats_once_per_identity() {
        let text = "M { kind: Unknown(UnknownValue(9)) }";
        let mut tally = DriftTally::default();
        for source in ["first", "second"] {
            for drift in scan_debug(source, text) {
                tally.add(&drift);
            }
        }
        let entries: Vec<_> = tally.entries().collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].1, 2);
        assert_eq!(entries[0].0.source, "first");
    }

    #[cfg(feature = "retain-unknown")]
    #[test]
    fn real_model_values_report_unknown_keys() {
        use rda_model::json::FromJson;
        let mut json = br#"{"id": "1", "username": "a", "discriminator": "0", "avatar": null,
            "global_name": null, "brand_new_field": [1]}"#
            .to_vec();
        let user = rda_model::user::User::from_json(&mut json).unwrap();
        let found = scan("user", &user);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "brand_new_field");
        assert_eq!(found[0].detail, "array");
        assert_eq!(found[0].type_name, "User");
    }
}
